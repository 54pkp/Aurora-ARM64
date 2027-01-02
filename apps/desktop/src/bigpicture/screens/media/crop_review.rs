//! Input and presentation for the owned screenshot crop review.
//!
//! Source rectangles use raw decoded pixels, never the gallery thumbnail
//! dimensions. This module does not acquire source or publication authority.
use crate::builtin::screenshots::crop::CropRect;
use egui::{Pos2, Rect, pos2, vec2};
use crate::bigpicture::{focus::Dir, input::Press, paint};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

impl Edge {
    fn index(self) -> usize {
        match self { Self::Left => 0, Self::Top => 1, Self::Right => 2, Self::Bottom => 3 }
    }

    fn buttons(self) -> [&'static str; 2] {
        match self {
            Self::Left => ["left-", "left+"],
            Self::Top => ["top-", "top+"],
            Self::Right => ["right-", "right+"],
            Self::Bottom => ["bottom-", "bottom+"],
        }
    }

    fn horizontal(self) -> bool { matches!(self, Self::Left | Self::Right) }

    fn direction(self, dir: Dir) -> Option<i32> {
        match (self.horizontal(), dir) {
            (true, Dir::Left) | (false, Dir::Up) => Some(-1),
            (true, Dir::Right) | (false, Dir::Down) => Some(1),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DirectionSource { Pad(u32), Key(egui::Key) }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CropDirection { dir: Dir, source: DirectionSource, repeated: bool }

fn crop_direction_key(key: egui::Key) -> Option<Dir> {
    use egui::Key;
    match key {
        Key::ArrowLeft | Key::A => Some(Dir::Left),
        Key::ArrowRight | Key::D => Some(Dir::Right),
        Key::ArrowUp | Key::W => Some(Dir::Up),
        Key::ArrowDown | Key::S => Some(Dir::Down),
        _ => None,
    }
}

#[derive(Default)]
struct PadDirections {
    count: usize,
    pulse: Option<CropDirection>,
}

impl PadDirections {
    fn push(&mut self, pulse: CropDirection) {
        self.pulse = match self.pulse {
            _ if self.count == 0 => Some(pulse),
            Some(previous) if previous.dir == pulse.dir && previous.source == pulse.source => {
                // Coalesce a slow paint's duplicate ticks; an actual tap
                // sharing that paint still gets a single one-pixel step.
                Some(CropDirection { repeated: previous.repeated && pulse.repeated, ..pulse })
            }
            _ => None,
        };
        self.count += 1;
    }
}

fn crop_direction_batch(
    events: &[egui::Event], queued: &[Press], pad: PadDirections, pointer_hint: bool,
) -> Option<CropDirection> {
    if pointer_hint { return None; }
    let mut keys = events.iter().filter_map(|event| match *event {
        egui::Event::Key { key, pressed: true, repeat, modifiers, .. }
            if modifiers == egui::Modifiers::NONE => crop_direction_key(key)
                .map(|dir| CropDirection { dir, source: DirectionSource::Key(key), repeated: repeat }),
        _ => None,
    });
    let key = keys.next();
    if keys.next().is_some() { return None; }
    match (pad.pulse, key) {
        (Some(pulse), None) if pad.count == queued.len()
            && queued.iter().all(|press| matches!(press, Press::Move(dir) if *dir == pulse.dir)) => Some(pulse),
        (None, Some(key)) if pad.count == 0 && queued.is_empty() => Some(key),
        _ => None,
    }
}

#[derive(Default)]
struct EdgeKeys {
    armed: Option<(Edge, usize)>,
    hold: Option<(Dir, DirectionSource)>,
}

impl EdgeKeys {
    fn arm(&mut self, edge: Edge, button: usize) {
        self.armed = Some((edge, button));
        self.hold = None;
    }

    fn retire(&mut self) { *self = Self::default(); }

    /// Only a fresh direction in this exact edge visit may start a hold.
    /// Repeats from before selecting another edge (or an old pad) do nothing.
    fn step(&mut self, pulse: CropDirection, extent: (u32, u32)) -> Option<i32> {
        let (edge, _) = self.armed?;
        let sign = edge.direction(pulse.dir)?;
        let owner = (pulse.dir, pulse.source);
        let magnitude = if pulse.repeated {
            if self.hold != Some(owner) { return None; }
            let axis = if edge.horizontal() { extent.0 } else { extent.1 };
            (axis / 80).max(1) as i32
        } else {
            self.hold = Some(owner);
            1
        };
        Some(sign * magnitude)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Selection {
    size: (u32, u32),
    rect: CropRect,
}

impl Selection {
    fn whole(size: (u32, u32)) -> Option<Self> {
        let (width, height) = size;
        (width > 0 && height > 0).then_some(Self {
            size,
            rect: CropRect { x: 0, y: 0, width, height },
        })
    }

    fn restore(size: (u32, u32), rect: CropRect) -> Option<Self> {
        Self::whole(size)?;
        (rect.width > 0 && rect.height > 0
            && rect.x.checked_add(rect.width).is_some_and(|right| right <= size.0)
            && rect.y.checked_add(rect.height).is_some_and(|bottom| bottom <= size.1))
            .then_some(Self { size, rect })
    }

    // The drawn edge and hit-test use the same conversion. Equality with
    // the projected f32 edge (not a fixed source-pixel epsilon) recognizes
    // an exact boundary even at fractional scale and large screen offsets.
    fn screen_point(pixel: u32, min: f32, max: f32, count: u32) -> f32 {
        let min = f64::from(min);
        (min + (f64::from(max) - min) * f64::from(pixel) / f64::from(count)) as f32
    }

    fn axis_points(a: f32, b: f32, min: f32, max: f32, count: u32) -> (u32, u32) {
        let to_pixel = |point: f32| {
            let min64 = f64::from(min);
            let p = ((f64::from(point) - min64) / (f64::from(max) - min64)).clamp(0.0, 1.0)
                * f64::from(count);
            let nearest = p.round();
            if point == Self::screen_point(nearest as u32, min, max, count) { nearest } else { p }
        };
        let first = (to_pixel(a.min(b)).floor() as u32).min(count - 1);
        let last = to_pixel(a.max(b)).ceil() as u32;
        (first, last.clamp(first + 1, count))
    }

    fn boundary_after_drag(
        boundary: u32, start: f32, to: f32, min: f32, max: f32, count: u32,
    ) -> u32 {
        // The hit target is wider than the painted handle, and the guide can
        // be expanded for tiny selections. Move the original source edge by
        // the contact's delta instead of snapping it to the contact point.
        let delta = (f64::from(to) - f64::from(start))
            / (f64::from(max) - f64::from(min)) * f64::from(count);
        (f64::from(boundary) + delta).round().clamp(0.0, f64::from(count)) as u32
    }

    fn from_drag_in(self, canvas: Rect, hit: Rect, start: Pos2, end: Pos2) -> Option<CropRect> {
        if !canvas.is_finite() || !canvas.is_positive()
            || !hit.is_finite() || !hit.is_positive()
            || !start.x.is_finite() || !start.y.is_finite()
            || !end.x.is_finite() || !end.y.is_finite() || !hit.contains(start)
        {
            return None;
        }
        let (x, right) = Self::axis_points(start.x, end.x, canvas.left(), canvas.right(), self.size.0);
        let (y, bottom) = Self::axis_points(start.y, end.y, canvas.top(), canvas.bottom(), self.size.1);
        Some(CropRect { x, y, width: right - x, height: bottom - y })
    }

    fn from_drag(self, canvas: Rect, start: Pos2, end: Pos2) -> Option<CropRect> {
        self.from_drag_in(canvas, canvas, start, end)
    }

    fn from_handle_drag(
        self, canvas: Rect, before: CropRect, handle: Handle, start: Pos2, to: Pos2,
    ) -> Option<CropRect> {
        if !canvas.is_finite() || !canvas.is_positive() || !to.x.is_finite() || !to.y.is_finite() {
            return None;
        }
        let CropRect { x, y, width, height } = before;
        let (mut l, mut t, mut r, mut b) = (x, y, x + width, y + height);
        match handle {
            Handle::TopLeft | Handle::Left | Handle::BottomLeft => {
                l = Self::boundary_after_drag(x, start.x, to.x, canvas.left(), canvas.right(), self.size.0)
                    .min(r - 1);
            }
            Handle::TopRight | Handle::Right | Handle::BottomRight => {
                r = Self::boundary_after_drag(x + width, start.x, to.x, canvas.left(), canvas.right(), self.size.0)
                    .clamp(l + 1, self.size.0);
            }
            Handle::Top | Handle::Bottom => {}
        }
        match handle {
            Handle::TopLeft | Handle::Top | Handle::TopRight => {
                t = Self::boundary_after_drag(y, start.y, to.y, canvas.top(), canvas.bottom(), self.size.1)
                    .min(b - 1);
            }
            Handle::BottomLeft | Handle::Bottom | Handle::BottomRight => {
                b = Self::boundary_after_drag(y + height, start.y, to.y, canvas.top(), canvas.bottom(), self.size.1)
                    .clamp(t + 1, self.size.1);
            }
            Handle::Left | Handle::Right => {}
        }
        Some(CropRect { x: l, y: t, width: r - l, height: b - t })
    }

    fn reset(&mut self) {
        self.rect = CropRect { x: 0, y: 0, width: self.size.0, height: self.size.1 };
    }

    fn frame_rect(self, surface: EditSurface) -> Rect {
        min_visible_rect(self.screen_rect(surface.canvas), surface.guide_rect(), MIN_SELECTION_FRAME_PX)
    }

    fn nudge(&mut self, edge: Edge, step: i32) {
        let CropRect { x, y, width, height } = self.rect;
        let (mut l, mut t, mut r, mut b) = (x, y, x + width, y + height);
        match edge {
            Edge::Left => l = l.saturating_add_signed(step).min(r - 1),
            Edge::Top => t = t.saturating_add_signed(step).min(b - 1),
            Edge::Right => r = r.saturating_add_signed(step).clamp(l + 1, self.size.0),
            Edge::Bottom => b = b.saturating_add_signed(step).clamp(t + 1, self.size.1),
        }
        self.rect = CropRect { x: l, y: t, width: r - l, height: b - t };
    }

    fn screen_rect(self, canvas: Rect) -> Rect {
        let x = |p| Self::screen_point(p, canvas.left(), canvas.right(), self.size.0);
        let y = |p| Self::screen_point(p, canvas.top(), canvas.bottom(), self.size.1);
        let r = self.rect;
        Rect::from_min_max(pos2(x(r.x), y(r.y)), pos2(x(r.x + r.width), y(r.y + r.height)))
    }
}

fn fit_pixels(area: Rect, (w, h): (u32, u32)) -> Option<Rect> {
    if !area.is_finite() || !area.is_positive() || w == 0 || h == 0 {
        return None;
    }
    let size = vec2(w as f32, h as f32);
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let canvas = Rect::from_center_size(area.center(), size * scale).intersect(area);
    (canvas.is_finite() && canvas.is_positive()).then_some(canvas)
}

const MIN_GUIDE_PX: f32 = 8.0;
const MIN_SELECTION_FRAME_PX: f32 = 6.0;
const DRAG_THRESHOLD_PX: f32 = 4.0;

fn expand_axis(min: f32, max: f32, bound_min: f32, bound_max: f32, min_extent: f32) -> (f32, f32) {
    let span = max - min;
    let avail = (bound_max - bound_min).max(0.0);
    let target = span.max(min_extent.min(avail));
    if target <= span {
        return (min, max);
    }
    let center = (min + max) * 0.5;
    let half = target * 0.5;
    let mut lo = center - half;
    let mut hi = center + half;
    if lo < bound_min {
        lo = bound_min;
        hi = (lo + target).min(bound_max);
    } else if hi > bound_max {
        hi = bound_max;
        lo = (hi - target).max(bound_min);
    }
    (lo, hi)
}

fn min_visible_rect(rect: Rect, bounds: Rect, min_extent: f32) -> Rect {
    let (l, r) = expand_axis(rect.left(), rect.right(), bounds.left(), bounds.right(), min_extent);
    let (t, b) = expand_axis(rect.top(), rect.bottom(), bounds.top(), bounds.bottom(), min_extent);
    Rect::from_min_max(pos2(l, t), pos2(r, b))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl Handle {
    const ALL: [Self; 8] = [
        Self::TopLeft, Self::TopRight, Self::BottomLeft, Self::BottomRight,
        Self::Top, Self::Bottom, Self::Left, Self::Right,
    ];

    fn anchor(self, rect: Rect) -> Pos2 {
        match self {
            Self::TopLeft => rect.left_top(),
            Self::Top => pos2(rect.center().x, rect.top()),
            Self::TopRight => rect.right_top(),
            Self::Right => pos2(rect.right(), rect.center().y),
            Self::BottomRight => rect.right_bottom(),
            Self::Bottom => pos2(rect.center().x, rect.bottom()),
            Self::BottomLeft => rect.left_bottom(),
            Self::Left => pos2(rect.left(), rect.center().y),
        }
    }

    fn hit_rect(self, frame: Rect, bounds: Rect) -> Rect {
        let anchor = self.anchor(frame);
        min_visible_rect(Rect::from_min_max(anchor, anchor), bounds, paint::MIN_HIT_TARGET_PX)
    }

    fn visual_rect(self, frame: Rect, scale: f32) -> Rect {
        let corner = (8.0 * scale).max(6.0);
        let long = (16.0 * scale).max(12.0);
        let short = (5.0 * scale).max(4.0);
        let size = match self {
            Self::TopLeft | Self::TopRight | Self::BottomLeft | Self::BottomRight => vec2(corner, corner),
            Self::Top | Self::Bottom => vec2(long, short),
            Self::Left | Self::Right => vec2(short, long),
        };
        Rect::from_center_size(self.anchor(frame), size)
    }

    fn hit_test(frame: Rect, bounds: Rect, at: Pos2) -> Option<Self> {
        if !at.x.is_finite() || !at.y.is_finite() || !bounds.contains(at) {
            return None;
        }
        let mut best: Option<(Self, f32)> = None;
        for handle in Self::ALL {
            let rect = handle.hit_rect(frame, bounds);
            if rect.contains(at) {
                let dist = handle.anchor(frame).distance_sq(at);
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((handle, dist));
                }
            }
        }
        best.map(|(handle, _)| handle)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EditSurface {
    canvas: Rect,
    hit_bounds: Rect,
    pixels_per_point: f32,
}

impl EditSurface {
    fn new(canvas: Rect, pixels_per_point: f32) -> Option<Self> {
        Self::in_bounds(canvas, canvas, pixels_per_point)
    }

    fn in_bounds(canvas: Rect, bounds: Rect, pixels_per_point: f32) -> Option<Self> {
        let bounds = bounds.union(canvas);
        (canvas.is_finite() && canvas.is_positive()
            && bounds.is_finite() && bounds.is_positive()
            && pixels_per_point.is_finite() && pixels_per_point > 0.0)
            .then_some(Self { canvas, hit_bounds: bounds, pixels_per_point })
    }

    fn canvas_hit(self) -> Rect {
        min_visible_rect(self.canvas, self.hit_bounds, paint::MIN_HIT_TARGET_PX)
    }

    fn guide_rect(self) -> Rect {
        min_visible_rect(self.canvas, self.hit_bounds, MIN_GUIDE_PX)
    }
}

#[derive(Clone, Copy)]
struct Drag {
    surface: EditSurface,
    start: Pos2,
    before: CropRect,
    handle: Option<Handle>,
    activated: bool,
}

#[derive(Default)]
struct EditPointer {
    drag: Option<Drag>,
    // A resize, pointer loss or Cancel while held cannot yield a new action
    // when the release from that same interaction reaches the next frame.
    drained: bool,
}

impl EditPointer {
    fn start(&mut self, selection: Selection, surface: EditSurface, at: Pos2) -> bool {
        if self.drained || self.drag.is_some() || !at.x.is_finite() || !at.y.is_finite() {
            return false;
        }
        let frame = selection.frame_rect(surface);
        let handle = Handle::hit_test(frame, surface.hit_bounds, at);
        let hit = surface.canvas_hit();
        if handle.is_none() && selection.from_drag_in(surface.canvas, hit, at, at).is_none() {
            return false;
        }
        self.drag = Some(Drag { surface, start: at, before: selection.rect, handle, activated: false });
        true
    }

    fn update(&mut self, selection: &mut Selection, surface: EditSurface, at: Pos2) {
        if let Some(mut drag) = self.drag {
            if drag.surface != surface || !at.x.is_finite() || !at.y.is_finite() {
                self.cancel(selection);
                return;
            }
            if !drag.activated {
                if drag.start.distance(at) < DRAG_THRESHOLD_PX {
                    return;
                }
                drag.activated = true;
                self.drag = Some(drag);
            }
            let next = match drag.handle {
                Some(handle) => selection.from_handle_drag(surface.canvas, drag.before, handle, drag.start, at),
                None => selection.from_drag_in(surface.canvas, surface.canvas_hit(), drag.start, at),
            };
            if let Some(rect) = next {
                selection.rect = rect;
            } else {
                self.cancel(selection);
            }
        }
    }

    fn cancel(&mut self, selection: &mut Selection) {
        if let Some(drag) = self.drag.take() {
            selection.rect = drag.before;
            self.drained = true;
        }
    }

    fn release(&mut self) -> bool {
        let ended = self.drag.take().is_some();
        let drained = std::mem::take(&mut self.drained);
        ended || drained
    }

    fn blocked(&self) -> bool {
        self.drag.is_some() || self.drained
    }

    fn frame(&mut self, selection: &mut Selection, surface: Option<EditSurface>,
        events: &[egui::Event], primary_down: bool) -> bool {
        // The adapter can deliver a cancellation or pinch after the old
        // pointer-up in the same frame. Retire before interpreting that up.
        let invalidated = events.iter().any(|event| {
            matches!(event, egui::Event::Zoom(factor) if *factor != 1.0)
                || matches!(event, egui::Event::WindowFocused(false)
                    | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. })
        });
        let surface = surface.filter(|_| !invalidated);
        if self.drag.is_some_and(|drag| Some(drag.surface) != surface) {
            self.cancel(selection);
            // The entire transition batch is owned by the retiring gesture.
            // Its up must not let another down in that batch bind to the new
            // projection. If the batch ends held, drain its later up as well.
            if !primary_down {
                self.release();
            }
            return true;
        }
        let mut owned = invalidated || self.blocked();
        for event in events {
            match *event {
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                    if let Some(surface) = surface { owned |= self.start(*selection, surface, pos); }
                }
                egui::Event::PointerMoved(pos) => {
                    if let Some(surface) = surface { self.update(selection, surface, pos); }
                }
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                    if let Some(surface) = surface { self.update(selection, surface, pos); }
                    owned |= self.release();
                }
                egui::Event::PointerGone | egui::Event::WindowFocused(false)
                    | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => {
                    owned |= self.blocked();
                    self.cancel(selection);
                }
                _ => {}
            }
        }
        // Also run this while the canvas is clipped/unavailable: some
        // platforms report cancellation without a matching PointerButton up.
        if !primary_down && self.blocked() {
            self.cancel(selection);
            owned |= self.release();
        }
        owned
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;

    fn pad(dir: Dir, source: u32, repeated: bool) -> CropDirection {
        CropDirection { dir, source: DirectionSource::Pad(source), repeated }
    }

    #[test]
    fn w52_crop_edges_hold_is_bound_to_the_current_edge_sign_and_source() {
        let mut keys = EdgeKeys::default();
        keys.arm(Edge::Left, 1);
        let size = (3840, 523);
        assert_eq!(keys.step(pad(Dir::Right, 7, true), size), None);
        assert_eq!(keys.step(pad(Dir::Right, 7, false), size), Some(1));
        assert_eq!(keys.step(pad(Dir::Right, 7, true), size), Some(48));
        assert_eq!(keys.step(pad(Dir::Right, 8, true), size), None);
        assert_eq!(keys.step(pad(Dir::Left, 7, true), size), None);
        assert_eq!(keys.step(pad(Dir::Left, 7, false), size), Some(-1));
        assert_eq!(keys.step(pad(Dir::Left, 7, true), size), Some(-48));
        keys.arm(Edge::Right, 0);
        assert_eq!(keys.step(pad(Dir::Left, 7, true), size), None);
        keys.arm(Edge::Bottom, 0);
        assert_eq!(keys.step(pad(Dir::Left, 7, false), size), None);
        assert_eq!(keys.step(pad(Dir::Up, 7, false), size), Some(-1));
        assert_eq!(keys.step(pad(Dir::Up, 7, true), size), Some(-6));
        keys.retire();
        assert_eq!(keys.step(pad(Dir::Up, 7, true), size), None);
    }

    #[test]
    fn w52_crop_edges_saturate_and_reverse_on_wide_tall_and_single_axis() {
        for size in [(3840, 521), (301, 4096), (1, 20), (20, 1)] {
            for edge in [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom] {
                let mut selection = Selection::whole(size).unwrap();
                let mut keys = EdgeKeys::default();
                keys.arm(edge, 0);
                let (shrink, expand) = match edge {
                    Edge::Left => (Dir::Right, Dir::Left),
                    Edge::Top => (Dir::Down, Dir::Up),
                    Edge::Right => (Dir::Left, Dir::Right),
                    Edge::Bottom => (Dir::Up, Dir::Down),
                };
                selection.nudge(edge, keys.step(pad(shrink, 2, false), size).unwrap());
                for _ in 0..100 {
                    selection.nudge(edge, keys.step(pad(shrink, 2, true), size).unwrap());
                }
                let axis = |s: Selection| if edge.horizontal() { s.rect.width } else { s.rect.height };
                let full = axis(Selection::whole(size).unwrap());
                assert_eq!(axis(selection), 1);
                assert!(Selection::restore(size, selection.rect).is_some());
                selection.nudge(edge, keys.step(pad(expand, 2, false), size).unwrap());
                assert_eq!(axis(selection), 2.min(full));
                for _ in 0..100 {
                    selection.nudge(edge, keys.step(pad(expand, 2, true), size).unwrap());
                }
                assert_eq!(selection, Selection::whole(size).unwrap());
            }
        }
    }

    #[test]
    fn w52_crop_edges_real_egui_retains_freshness_and_rejects_competing_commands() {
        use egui::{Context, Event, Key, Modifiers, RawInput};
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let event = |key, pressed| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE,
        };
        let mut observed = Vec::new();
        for events in [
            vec![event(Key::ArrowRight, true)],
            vec![event(Key::ArrowRight, true)], // egui marks a second down repeat
            vec![event(Key::ArrowRight, false)],
            vec![event(Key::ArrowRight, true)],
        ] {
            let mut input = RawInput { events, ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
            let mut output = ctx.run_ui(input, |root| {
                assert_eq!(root.ctx().pixels_per_point(), 1.5);
                observed.push(ctx.input(|i| crop_direction_batch(&i.events, &[], PadDirections::default(), false)));
            });
            textures.finish(&mut output);
        }
        let key = DirectionSource::Key(Key::ArrowRight);
        assert_eq!(observed, [
            Some(CropDirection { dir: Dir::Right, source: key, repeated: false }),
            Some(CropDirection { dir: Dir::Right, source: key, repeated: true }),
            None,
            Some(CropDirection { dir: Dir::Right, source: key, repeated: false }),
        ]);
        let physical = pad(Dir::Right, 5, true);
        let one = || { let mut batch = PadDirections::default(); batch.push(physical); batch };
        let right = Press::Move(Dir::Right);
        assert_eq!(crop_direction_batch(&[], &[right], one(), false), Some(physical));
        assert!(crop_direction_batch(&[], &[Press::Move(Dir::Up)], one(), false).is_none());
        assert!(crop_direction_batch(&[], &[right, Press::B], one(), false).is_none());
        assert!(crop_direction_batch(&[], &[right], one(), true).is_none());
        assert!(crop_direction_batch(&[event(Key::ArrowRight, true)], &[right], one(), false).is_none());
        let mut two = one();
        two.push(pad(Dir::Right, 5, false));
        assert_eq!(crop_direction_batch(&[], &[right, right], two, false), Some(pad(Dir::Right, 5, false)));
        let mut two = one();
        two.push(pad(Dir::Right, 6, true));
        assert!(crop_direction_batch(&[], &[right, right], two, false).is_none());
    }

    #[test]
    fn w52_gallery_crop_letterboxed_drag_uses_raw_pixels_at_all_scales() {
        for scale in [1.0, 1.25, 1.42, 1.50] {
            let stage = Rect::from_min_size(pos2(20.0, 40.0), vec2(320.0, 240.0) * scale);
            let canvas = fit_pixels(stage, (3840, 1920)).unwrap();
            let s = Selection::whole((3840, 1920)).unwrap();
            assert!(canvas.top() > stage.top());
            assert!(s.from_drag(canvas, stage.left_top(), canvas.center()).is_none());
            let at = |x, y| canvas.min + vec2(canvas.width() * x, canvas.height() * y);
            let a = at(0.25, 0.25);
            let b = at(0.75, 0.75);
            let forward = s.from_drag(canvas, a, b).unwrap();
            assert_eq!(Some(forward), s.from_drag(canvas, b, a));
            // Fraction-to-pixel roundoff cannot lose a boundary pixel.
            assert!(forward.x.abs_diff(960) <= 1 && forward.y.abs_diff(480) <= 1);
            assert!(forward.width.abs_diff(1920) <= 2 && forward.height.abs_diff(960) <= 2);
            let cut = Selection { rect: forward, ..s }.screen_rect(canvas);
            assert!(canvas.contains_rect(cut));
            assert_eq!(s.from_drag(canvas, canvas.max, canvas.max),
                Some(CropRect { x: 3839, y: 1919, width: 1, height: 1 }));
        }
    }

    #[test]
    fn w52_gallery_crop_edges_never_cross_or_escape_the_source() {
        let mut s = Selection::whole((5, 3)).unwrap();
        s.nudge(Edge::Left, 100);
        s.nudge(Edge::Top, 100);
        s.nudge(Edge::Right, -100);
        s.nudge(Edge::Bottom, -100);
        assert_eq!(s.rect, CropRect { x: 4, y: 2, width: 1, height: 1 });
        s.nudge(Edge::Left, -100);
        s.nudge(Edge::Top, -100);
        s.nudge(Edge::Right, 100);
        s.nudge(Edge::Bottom, 100);
        assert_eq!(s, Selection::whole((5, 3)).unwrap());
    }

    #[test]
    fn w52_gallery_crop_touch_resize_or_cancel_retires_the_old_release() {
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0));
        let mut s = Selection::whole((200, 100)).unwrap();
        let surface = EditSurface::new(canvas, 1.0).unwrap();
        let mut p = EditPointer::default();
        assert!(p.start(s, surface, pos2(50.0, 48.0)));
        p.update(&mut s, surface, pos2(70.0, 65.0));
        assert_ne!(s, Selection::whole((200, 100)).unwrap());
        p.update(&mut s, EditSurface::new(canvas.translate(vec2(1.0, 0.0)), 1.0).unwrap(),
            pos2(80.0, 70.0));
        assert_eq!(s, Selection::whole((200, 100)).unwrap());
        assert!(p.blocked());
        assert!(!p.start(s, surface, pos2(50.0, 48.0)));
        assert!(p.release());
        assert!(!p.blocked());
        assert!(p.start(s, surface, pos2(50.0, 48.0)));
        p.update(&mut s, surface, pos2(90.0, 75.0));
        assert!(p.release());
        assert_eq!(s.rect, CropRect { x: 50, y: 48, width: 40, height: 27 });
    }

    fn pointer(pressed: bool, pos: Pos2) -> egui::Event {
        egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn w52_gallery_crop_drawn_edges_round_trip_exact_pixels_at_fractional_scale() {
        for size in [(3841, 1921), (1919, 3839)] {
            for scale in [1.0, 1.25, 1.42, 1.50] {
                let stage = Rect::from_min_size(pos2(417.73, 215.91), vec2(347.4, 261.3) * scale);
                let canvas = fit_pixels(stage, size).unwrap();
                let source = Selection::whole(size).unwrap();
                let rect = CropRect { x: 1, y: 319, width: size.0 - 3, height: size.1 - 320 };
                let shown = Selection::restore(size, rect).unwrap().screen_rect(canvas);
                assert_eq!(source.from_drag(canvas, shown.min, shown.max), Some(rect));
                assert_eq!(source.from_drag(canvas, shown.max, shown.min), Some(rect));
                let bottom_right = pos2(canvas.right() + 900.0, canvas.bottom() + 900.0);
                let at_edge = source.from_drag(canvas, shown.min, bottom_right).unwrap();
                assert_eq!((at_edge.x + at_edge.width, at_edge.y + at_edge.height), size);
                assert_eq!(source.from_drag(canvas, canvas.max, canvas.max),
                    Some(CropRect { x: size.0 - 1, y: size.1 - 1, width: 1, height: 1 }));
            }
        }
    }

    #[test]
    fn w52_gallery_crop_drains_old_release_through_clipping_scale_and_pinch() {
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0));
        let visible = EditSurface::new(canvas, 1.0);
        let scaled = EditSurface::new(canvas, 1.42);
        let before = Selection::restore((200, 100), CropRect { x: 3, y: 4, width: 5, height: 6 }).unwrap();
        for (surface, events) in [
            (None, vec![pointer(false, pos2(250.0, 160.0))]),
            (None, vec![egui::Event::PointerGone]),
            (scaled, vec![pointer(false, pos2(250.0, 160.0))]),
            (visible, vec![pointer(false, pos2(250.0, 160.0)), egui::Event::Zoom(1.2)]),
            (visible, vec![pointer(false, pos2(250.0, 160.0)), egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1),
                phase: egui::TouchPhase::Cancel, pos: pos2(250.0, 160.0), force: None,
            }]),
        ] {
            let mut edit = EditPointer::default();
            let mut selection = before;
            assert!(edit.frame(&mut selection, visible, &[pointer(true, pos2(11.0, 12.0)),
                egui::Event::PointerMoved(pos2(20.0, 30.0))], true));
            assert_ne!(selection, before);
            assert!(edit.frame(&mut selection, surface, &events, false));
            assert_eq!(selection, before);
            assert!(!edit.blocked()); // lost and cancelled releases are drained that frame
            assert!(edit.frame(&mut selection, visible, &[
                pointer(true, pos2(100.0, 50.0)), pointer(false, canvas.max)], false));
            assert_eq!(selection.rect, CropRect { x: 100, y: 50, width: 100, height: 50 });
        }
    }

    #[test]
    fn w52_gallery_crop_a_new_same_size_source_never_inherits_the_old_box() {
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0));
        let surface = EditSurface::new(canvas, 1.0);
        let mut previous = Selection::whole((200, 100)).unwrap();
        let mut old_input = EditPointer::default();
        assert!(old_input.frame(&mut previous, surface, &[
            pointer(true, pos2(20.0, 30.0)), egui::Event::PointerMoved(pos2(80.0, 80.0))], true));
        let mut next = Selection::whole((200, 100)).unwrap();
        let mut next_input = EditPointer::default();
        assert!(!next_input.frame(&mut next, surface, &[pointer(false, pos2(120.0, 90.0))], false));
        assert_ne!(next, previous);
        assert_eq!(next, Selection::whole((200, 100)).unwrap());
    }

    #[test]
    fn w53_crop_narrow_hit_maps_exact_source_pixels_and_handles_at_all_scales() {
        for scale in [1.0, 1.25, 1.42, 1.50] {
            let stage = Rect::from_min_size(pos2(20.0, 40.0), vec2(701.0, 230.0) * scale);
            for size in [(1, 8192), (8192, 1), (2, 4096), (3840, 2160)] {
                let canvas = fit_pixels(stage, size).unwrap();
                let surface = EditSurface::in_bounds(canvas, stage, scale).unwrap();
                let hit = surface.canvas_hit();
                assert!(stage.contains_rect(hit));
                assert!(hit.width() >= paint::MIN_HIT_TARGET_PX && hit.height() >= paint::MIN_HIT_TARGET_PX);
                let guide = surface.guide_rect();
                assert!(stage.contains_rect(guide));
                assert!(guide.width() >= MIN_GUIDE_PX && guide.height() >= MIN_GUIDE_PX);
                assert!(stage.contains_rect(canvas));
                let painted_guide = image_guide_rect(canvas, stage);
                assert_eq!(painted_guide.is_some(), size != (3840, 2160));
                if let Some(painted_guide) = painted_guide {
                    assert!(stage.contains_rect(painted_guide) && painted_guide.contains_rect(canvas));
                    assert!(painted_guide.width() >= MIN_GUIDE_PX && painted_guide.height() >= MIN_GUIDE_PX);
                }

                let mut selection = Selection::whole(size).unwrap();
                let frame = selection.frame_rect(surface);
                for handle in Handle::ALL {
                    let hrect = handle.hit_rect(frame, stage);
                    assert!(stage.contains_rect(hrect));
                    assert!(hrect.width() >= paint::MIN_HIT_TARGET_PX && hrect.height() >= paint::MIN_HIT_TARGET_PX);
                    assert!(handle.visual_rect(frame, scale).is_positive());
                }

                // Expanded hit drag off the sub-pixel strip maps back to exact source pixels.
                if size == (1, 8192) {
                    let start = pos2(canvas.center().x - 16.0, canvas.top() + canvas.height() * 0.25);
                    let end = pos2(canvas.center().x - 16.0, canvas.top() + canvas.height() * 0.75);
                    assert!(!canvas.contains(start) && hit.contains(start));
                    let mut p = EditPointer::default();
                    assert!(p.frame(&mut selection, Some(surface), &[
                        pointer(true, start), egui::Event::PointerMoved(end), pointer(false, end),
                    ], false));
                    assert_eq!((selection.rect.x, selection.rect.width), (0, 1));
                    assert!(selection.rect.y.abs_diff(2048) <= 1);
                    assert!(selection.rect.height.abs_diff(4096) <= 2);
                } else if size == (8192, 1) {
                    let start = pos2(canvas.left() + canvas.width() * 0.25, canvas.center().y - 16.0);
                    let end = pos2(canvas.left() + canvas.width() * 0.75, canvas.center().y - 16.0);
                    assert!(!canvas.contains(start) && hit.contains(start));
                    let mut p = EditPointer::default();
                    assert!(p.frame(&mut selection, Some(surface), &[
                        pointer(true, start), egui::Event::PointerMoved(end), pointer(false, end),
                    ], false));
                    assert_eq!((selection.rect.y, selection.rect.height), (0, 1));
                    assert!(selection.rect.x.abs_diff(2048) <= 1);
                    assert!(selection.rect.width.abs_diff(4096) <= 2);
                } else {
                    // Handle drag on Top edge updates only the top boundary accurately.
                    let top_anchor = Handle::Top.anchor(frame);
                    let to = pos2(top_anchor.x, canvas.top() + canvas.height() * 0.25);
                    let mut p = EditPointer::default();
                    assert!(p.frame(&mut selection, Some(surface), &[
                        pointer(true, top_anchor), egui::Event::PointerMoved(to), pointer(false, to),
                    ], false));
                    assert_eq!((selection.rect.x, selection.rect.width), (0, size.0));
                    assert!(selection.rect.y.abs_diff(size.1 / 4) <= 1);
                    assert_eq!(selection.rect.y + selection.rect.height, size.1);
                }
            }
        }
    }

    #[test]
    fn m43b_crop_retires_all_visible_handle_drags_across_dpr_and_ui_reflow() {
        use egui::{Event, RawInput, Shape, ViewportId};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let before = Selection::restore((160, 100), CropRect {
            x: 40, y: 25, width: 80, height: 50,
        }).unwrap();
        let mut pixels = vec![Color32::from_rgb(19, 74, 153); 160 * 100];
        pixels[159] = Color32::from_rgb(180, 45, 23);
        let texture = ctx.load_texture("synthetic crop reflow",
            egui::ColorImage::new([160, 100], pixels), egui::TextureOptions::NEAREST);
        let texture_id = texture.id();

        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1440.0, 960.0));
        let resized = Rect::from_min_size(pos2(19.0, 11.0), vec2(1280.0, 880.0));
        let portrait = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 1440.0));
        let mut frame = |edit: &mut EditPointer, selection: &mut Selection, screen: Rect,
                         scale: f32, dpr: f32, events: Vec<Event>| {
            let card = Rect::from_center_size(screen.center(), vec2(745.0, 450.0) * scale);
            let mut g = geometry(card, screen, scale, true);
            let reset_center = g.edit_reset(scale).center();
            let editor_bounds = Rect::from_min_max(
                g.clip.min, pos2(g.clip.right(), g.controls.top().min(g.cancel.top())),
            ).intersect(g.clip);
            let canvas = fit_pixels(g.image, selection.size).unwrap();
            let mut raw = RawInput { screen_rect: Some(screen), events, ..Default::default() };
            raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut actual = None;
            let mut out = ctx.run_ui(raw, |ui| {
                let ppp = ui.ctx().pixels_per_point();
                let visible = visible_image(ui.painter(), g.clip, &texture, canvas);
                let surface = EditSurface::in_bounds(canvas, editor_bounds, ppp).filter(|_| visible);
                let owned = ui.input(|i| edit.frame(selection, surface, &i.events,
                    i.pointer.primary_down()));
                actual = Some((surface, owned));
            });
            textures.with_frame(&mut out, |frame, output| {
                let uploaded = frame.image(texture_id).expect("real crop preview texture");
                assert_eq!(uploaded.size, [160, 100]);
                assert_eq!(uploaded.pixels[159], Color32::from_rgb(180, 45, 23));
                assert!(output.shapes.iter().any(|entry| matches!(&entry.shape,
                    Shape::Rect(rect) if entry.clip_rect == g.clip && rect.rect == canvas
                        && rect.brush.is_some() && entry.shape.texture_id() == texture_id
                )), "drawn crop canvas must equal the edit surface");
                let prims = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                let mut rasters = prims.iter().filter_map(|prim| match &prim.primitive {
                    egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == texture_id =>
                        Some((prim.clip_rect, mesh)),
                    _ => None,
                });
                let (clip, mesh) = rasters.next().expect("visible crop preview mesh");
                assert!(rasters.next().is_none());
                assert_eq!(clip, g.clip);
                assert!(!mesh.indices.is_empty());
                for vertex in &mesh.vertices {
                    let u = (vertex.pos.x - canvas.left()) / canvas.width();
                    let v = (vertex.pos.y - canvas.top()) / canvas.height();
                    assert!((vertex.uv.x - u).abs() < 0.001 && (vertex.uv.y - v).abs() < 0.001);
                }
            });
            let (surface, owned) = actual.unwrap();
            let surface = surface.unwrap();
            assert_eq!(surface.pixels_per_point, dpr);
            (surface, owned, reset_center)
        };

        for (screen, scale, dpr, coalesced) in [
            (wide, 1.0, 1.5, false), // DPR change alone, unchanged point geometry
            (wide, 1.5, 1.0, false), // UI scale alone
            (portrait, 1.0, 1.0, false), // landscape to portrait
            (resized, 1.5, 1.5, false), // both on the old release frame
            (wide, 1.0, 1.5, true), // up + stale down/move in one host input batch
        ] {
            for (handle, (x, y, right, bottom)) in Handle::ALL.into_iter().zip([
                (48, 30, 120, 75), (40, 30, 128, 75), (48, 25, 120, 80),
                (40, 25, 128, 80), (40, 30, 120, 75), (40, 25, 120, 80),
                (48, 25, 120, 75), (40, 25, 128, 75),
            ]) {
                let mut edit = EditPointer::default();
                let mut selection = before;
                let (old, owned, _) = frame(&mut edit, &mut selection, wide, 1.0, 1.0, vec![]);
                assert!(!owned);
                let center = handle.visual_rect(before.frame_rect(old), 1.0).center();
                let moved = center + vec2(old.canvas.width() * 0.05, old.canvas.height() * 0.05);
                assert_eq!(Handle::hit_test(before.frame_rect(old), old.hit_bounds, center), Some(handle));
                assert!(frame(&mut edit, &mut selection, wide, 1.0, 1.0,
                    vec![pointer(true, center), Event::PointerMoved(moved)]).1);
                let expected = CropRect { x, y, width: right - x, height: bottom - y };
                assert_eq!(selection.rect, expected);

                let mut batch = vec![Event::PointerMoved(moved), pointer(false, moved)];
                if coalesced {
                    // The DPR-only case preserves point geometry, so these
                    // coordinates are actionable in the new projection too.
                    batch.extend([pointer(true, center), Event::PointerMoved(moved)]);
                }
                let (new, owned, reset_center) = frame(&mut edit, &mut selection, screen, scale, dpr, batch);
                assert_ne!(old, new);
                assert!(owned, "old release cannot reach the preview/reset affordance");
                assert_eq!(selection, before, "reflow must restore the pre-contact raw pixels");
                if coalesced {
                    assert!(edit.blocked(), "the rest of the held batch is still quarantined");
                    assert!(frame(&mut edit, &mut selection, screen, scale, dpr,
                        vec![pointer(false, reset_center)]).1, "old up over Reset is still owned");
                    assert_eq!(selection, before, "late up cannot resize the source crop");
                }
                assert!(!edit.blocked());

                let center = handle.visual_rect(before.frame_rect(new), scale).center();
                let moved = center + vec2(new.canvas.width() * 0.05, new.canvas.height() * 0.05);
                assert_eq!(Handle::hit_test(before.frame_rect(new), new.hit_bounds, center), Some(handle));
                assert!(frame(&mut edit, &mut selection, screen, scale, dpr,
                    vec![pointer(true, center), Event::PointerMoved(moved), pointer(false, moved)]).1);
                assert_eq!(selection.rect, expected, "fresh input uses the new raw-pixel projection");
                assert!(!edit.blocked());
            }
        }
    }

    #[test]
    fn m42h_crop_offset_handle_drag_preserves_source_anchor_across_resize_and_reopen() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let canvas = Rect::from_min_size(pos2(100.0, 80.0), vec2(300.0, 200.0));
        let surface = EditSurface::new(canvas, 1.0).unwrap();
        let before = Selection::restore((1200, 800), CropRect {
            x: 250, y: 200, width: 600, height: 400,
        }).unwrap();
        let left = Handle::Left.anchor(before.frame_rect(surface));
        let down = left + vec2(12.0, 0.0);
        let moved = down - vec2(8.0, 0.0);
        assert_eq!(Handle::hit_test(before.frame_rect(surface), canvas, down), Some(Handle::Left));

        let mut feed = |edit: &mut EditPointer, selection: &mut Selection, surface: EditSurface,
                        events: Vec<egui::Event>| {
            let mut owned = false;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                owned = ui.input(|i| {
                    edit.frame(selection, Some(surface), &i.events, i.pointer.primary_down())
                });
            });
            textures.finish(&mut out);
            owned
        };
        let mut edit = EditPointer::default();
        let mut selection = before;
        assert!(feed(&mut edit, &mut selection, surface, vec![pointer(true, down)]));
        assert_eq!(selection, before);
        assert!(feed(&mut edit, &mut selection, surface, vec![egui::Event::PointerMoved(moved)]));
        // The contact still lies INSIDE the former left edge. Absolute mapping
        // would shrink the crop, even though the user pulled the handle out.
        assert!(moved.x > left.x);
        assert_eq!(selection.rect, CropRect { x: 218, y: 200, width: 632, height: 400 });
        let far = canvas.right_bottom();
        assert!(feed(&mut edit, &mut selection, surface, vec![egui::Event::PointerMoved(far)]));
        assert_eq!(selection.rect, CropRect { x: 849, y: 200, width: 1, height: 400 });
        assert!(feed(&mut edit, &mut selection, surface, vec![egui::Event::PointerMoved(down)]));
        assert_eq!(selection, before); // reversal after clamp keeps the original anchor
        assert!(feed(&mut edit, &mut selection, surface, vec![egui::Event::PointerMoved(moved)]));

        let resized_canvas = canvas.translate(vec2(30.0, 12.0));
        let resized = EditSurface::new(resized_canvas, 1.42).unwrap();
        assert!(feed(&mut edit, &mut selection, resized, vec![pointer(false, moved)]));
        assert_eq!(selection, before);
        assert!(!edit.blocked());

        // Closing/reloading constructs a new Selection and EditPointer just
        // like Stage::Reading -> Edit. A same-aspect replacement reuses the
        // canvas geometry but not the old source size or pointer ownership.
        assert!(feed(&mut edit, &mut selection, surface, vec![pointer(true, down),
            egui::Event::PointerMoved(moved)]));
        let mut replacement = Selection::whole((2400, 1600)).unwrap();
        let mut new_edit = EditPointer::default();
        assert!(!feed(&mut new_edit, &mut replacement, surface, vec![pointer(false, moved)]));
        assert_eq!(replacement, Selection::whole((2400, 1600)).unwrap());
        let new_down = Handle::Left.anchor(replacement.frame_rect(surface)) + vec2(12.0, 0.0);
        let new_up = new_down + vec2(8.0, 0.0);
        assert!(feed(&mut new_edit, &mut replacement, surface, vec![
            pointer(true, new_down), egui::Event::PointerMoved(new_up), pointer(false, new_up),
        ]));
        assert_eq!(replacement.rect, CropRect { x: 64, y: 0, width: 2336, height: 1600 });
    }

    #[test]
    fn m54j_crop_zoom_cancel_next_portrait_release_uses_only_the_new_pixels() {
        use egui::{Event, RawInput, Shape, ViewportId};

        // Distinct photos, dimensions and asymmetric markers make stale
        // texture, transposed coordinates and an omitted release all visible.
        fn photo(w: u32, h: u32, tag: u8) -> image::RgbaImage {
            image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([
                tag + x as u8, 7 + 13 * y as u8, 3 + 5 * x as u8 + 3 * y as u8, 255,
            ]))
        }

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(17.25, 9.5), vec2(1240., 850.));
        let card = Rect::from_center_size(screen.center(), vec2(745., 450.) * 1.25);
        let g = geometry(card, screen, 1.25, true);
        let bounds = Rect::from_min_max(
            g.clip.min, pos2(g.clip.right(), g.controls.top().min(g.cancel.top())),
        ).intersect(g.clip);
        let landscape = photo(15, 9, 13);
        let old = texture(&ctx, 41, "source", landscape.clone());
        let old_id = old.id();
        let mut before = Selection::whole(landscape.dimensions()).unwrap();
        let mut old_pointer = EditPointer::default();
        let mut after = Selection::whole((9, 15)).unwrap();
        let mut next_pointer = EditPointer::default();

        let frame = |selection: &mut Selection, edit: &mut EditPointer,
                     source: &egui::TextureHandle, dpr: f32, events: Vec<Event>| {
            let canvas = fit_pixels(g.image, selection.size).unwrap();
            let mut raw = RawInput { screen_rect: Some(screen), events, ..Default::default() };
            raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut owned = false;
            let mut out = ctx.run_ui(raw, |ui| {
                assert!(visible_image(ui.painter(), g.clip, source, canvas));
                let surface = EditSurface::in_bounds(canvas, bounds, ui.ctx().pixels_per_point());
                owned = ui.input(|i| {
                    let zoomed = i.zoom_delta() != 1.0;
                    edit.frame(selection, surface.filter(|_| !zoomed), &i.events,
                        i.pointer.primary_down()) || zoomed
                });
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(out.shapes.iter().filter(|entry| entry.shape.texture_id() == source.id()
                && entry.clip_rect == g.clip && matches!(&entry.shape,
                    Shape::Rect(rect) if rect.rect == canvas && rect.brush.is_some())).count(), 1);
            assert!(g.clip.contains_rect(selection.screen_rect(canvas)));
            owned
        };
        let old_canvas = fit_pixels(g.image, before.size).unwrap();
        let start = old_canvas.center() - vec2(47., 32.);
        let move_to = old_canvas.center() + vec2(45., 28.);
        assert!(frame(&mut before, &mut old_pointer, &old, 1.,
            vec![pointer(true, start), Event::PointerMoved(move_to)]));
        assert_ne!(before, Selection::whole((15, 9)).unwrap());
        assert!(frame(&mut before, &mut old_pointer, &old, 1.,
            vec![Event::Zoom(1.25)]));
        assert_eq!(before, Selection::whole((15, 9)).unwrap());
        assert!(old_pointer.blocked());

        // Cancel dismisses the first editor with the contact still held.
        // The next editor owns a fresh pointer; the old up must not crop it.
        drop(old);
        let portrait = photo(9, 15, 153);
        let next = texture(&ctx, 42, "source", portrait.clone());
        let canvas = fit_pixels(g.image, after.size).unwrap();
        assert!(canvas.height() > canvas.width());
        assert!(!frame(&mut after, &mut next_pointer, &next, 1.42,
            vec![pointer(false, canvas.center())]));
        assert_eq!(after, Selection::whole((9, 15)).unwrap());
        assert!(crate::test_textures::context_resident_image(&ctx, old_id).is_none());
        let source = crate::test_textures::context_resident_image(&ctx, next.id()).unwrap();
        assert_eq!(source.size, [9, 15]);
        assert_eq!(source.pixels[14 * 9 + 8], Color32::from_rgb(161, 189, 85));

        let expected = CropRect { x: 2, y: 3, width: 7, height: 12 };
        let at = |x, y| pos2(
            Selection::screen_point(x, canvas.left(), canvas.right(), 9),
            Selection::screen_point(y, canvas.top(), canvas.bottom(), 15),
        );
        // The last motion does not reach the edge. Only the actual Up sample
        // is across it; no intervening Motion event can satisfy this crop.
        assert!(frame(&mut after, &mut next_pointer, &next, 1.42,
            vec![pointer(true, at(2, 3)), Event::PointerMoved(at(6, 10))]));
        assert_eq!(after.rect, CropRect { width: 4, height: 7, ..expected });
        assert!(frame(&mut after, &mut next_pointer, &next, 1.42,
            vec![pointer(false, canvas.max + vec2(6., 8.))]));
        assert_eq!(after.rect, expected);
        assert!(!next_pointer.blocked());
        let drawn = after.screen_rect(canvas);
        assert_eq!(drawn.min, at(2, 3));
        assert_eq!(drawn.max, canvas.max);

        let CropRect { x, y, width, height } = after.rect;
        let result = image::imageops::crop_imm(&portrait, x, y, width, height).to_image();
        let preview = texture(&ctx, 42, "preview", result);
        let review = geometry(card, screen, 1.25, false);
        let fitted = fit_pixels(review.image, (width, height)).unwrap();
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(visible_image(ui.painter(), review.clip, &preview, fitted));
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
        assert!(output.shapes.iter().any(|entry| entry.shape.texture_id() == preview.id()
            && entry.clip_rect == review.clip && matches!(&entry.shape,
                Shape::Rect(rect) if rect.rect == fitted && rect.brush.is_some())));
        assert!(!output.shapes.iter().any(|entry| entry.shape.texture_id() == next.id()));
        let cropped = crate::test_textures::context_resident_image(&ctx, preview.id()).unwrap();
        assert_eq!(cropped.size, [7, 12]);
        assert_eq!(cropped.pixels[0], Color32::from_rgb(155, 46, 22));
        assert_eq!(cropped.pixels[11 * 7 + 6], Color32::from_rgb(161, 189, 85));
        assert!(!review.cancel.intersects(fitted) && !review.yes.intersects(fitted));
    }



    #[test]
    fn w53_crop_zero_displacement_click_preserves_selection_and_reset_restores_whole() {
        let stage = Rect::from_min_size(pos2(20.0, 40.0), vec2(701.0, 230.0));
        for (size, sub) in [
            ((1, 8192), CropRect { x: 0, y: 1024, width: 1, height: 4096 }),
            ((8192, 1), CropRect { x: 1024, y: 0, width: 4096, height: 1 }),
            ((2, 4096), CropRect { x: 0, y: 512, width: 2, height: 2048 }),
            ((3840, 2160), CropRect { x: 480, y: 270, width: 1920, height: 1080 }),
        ] {
            let canvas = fit_pixels(stage, size).unwrap();
            let surface = EditSurface::in_bounds(canvas, stage, 1.0).unwrap();
            let mut selection = Selection::restore(size, sub).unwrap();
            let frame = selection.frame_rect(surface);
            let mut p = EditPointer::default();
            for click_at in [frame.center(), Handle::TopLeft.anchor(frame)] {
                // Zero-displacement click preserves selection.
                assert!(p.frame(&mut selection, Some(surface), &[
                    pointer(true, click_at), pointer(false, click_at),
                ], false));
                assert_eq!(selection.rect, sub);
                // Sub-threshold jitter click also preserves selection.
                let jitter = click_at + vec2(1.5, 1.5);
                assert!(p.frame(&mut selection, Some(surface), &[
                    pointer(true, click_at), egui::Event::PointerMoved(jitter), pointer(false, jitter),
                ], false));
                assert_eq!(selection.rect, sub);
            }
            selection.reset();
            assert_eq!(selection, Selection::whole(size).unwrap());
        }
    }
}

use super::*;
use crate::builtin::screenshots::crop::{
    CropCopy, CropError, GalleryCropDraft, GalleryCropPermit, GalleryCropReview, GalleryCropSource,
};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CurrentShot {
    owner: u64,
    login: u64,
    visit: u64,
    page: AppId,
    app: AppId,
    root: PathBuf,
    path: PathBuf,
    stamp: FileStamp,
    tab: MediaTab,
}

impl CurrentShot {
    /// Admission is a projection of actual Gallery state. Do not read a
    /// source, match by name, select a replacement, or use a grid thumbnail.
    fn inspect(
        g: &Gallery, app: &SteamApp, page: AppId, visit: u64,
    ) -> Option<(Self, Arc<File>)> {
        if !g.same_scope(app, page) || g.shared || !g.tab.kind_filter().is_none_or(|kind| kind == MediaKind::Screenshot)
            || g.pending.is_some() || g.texture.is_none() || g.fullscreen
            || g.cloud_fullscreen.is_some() || app.state.account == "demo"
            || client::store::preview_root().is_some() || visit == 0 || app.state.launch_epoch == 0
        {
            return None;
        }
        let a = g.album.as_ref()?;
        let source = a.sources.get(a.at)?;
        if matches!(source, EntrySource::Recordings) || a.current_kind() != Some(MediaKind::Screenshot) {
            return None;
        }
        let stamp = a.inspected?;
        if stamp.1 == 0 || stamp.2 == 0 || stamp.2 > (40 << 20)
            || a.selected_id != Some(FileIdentity(stamp.0, stamp.1))
            || a.thumb_stamps.get(a.at).copied().flatten() != Some(stamp)
        {
            return None;
        }
        let (directory, parent) = a.entry_dir_handle(a.at)?;
        let owner = app.state.steam_id;
        let account = model::account_id(owner);
        if owner == 0 || account == 0 || !app.local.steam_root.is_absolute() { return None; }
        let root = app.local.steam_root.clone();
        let remote = root.join("userdata").join(account.to_string()).join("760").join("remote");
        let game = parent.parent()?.file_name()?.to_str()?.parse::<AppId>().ok()?;
        if game == 0 || (page != 0 && game != page)
            || parent != remote.join(game.to_string()).join("screenshots").as_path()
        {
            return None;
        }
        let path = a.entry_path(a.at)?;
        let name = path.file_name()?;
        if name.as_encoded_bytes().starts_with(b".")
            || !path.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|ext|
                ["png", "jpg", "jpeg"].iter().any(|format| ext.eq_ignore_ascii_case(format)))
        {
            return None;
        }
        Some((Self {
            owner, login: app.state.launch_epoch, visit, page, app: game, root, path,
            stamp, tab: g.tab,
        }, Arc::clone(directory)))
    }

    fn into_worker(self, directory: Arc<File>, instance: u64) -> GalleryCropSource {
        let FileStamp(dev, ino, len, secs, nanos, changed) = self.stamp;
        GalleryCropSource {
            owner: self.owner, root: self.root, app: self.app, path: self.path, directory,
            version: (dev, ino, len, secs, nanos, changed),
            login: self.login, visit: self.visit, instance,
        }
    }
}

pub(super) fn offer(g: &Gallery, app: &SteamApp, page: AppId, visit: u64) -> bool {
    CurrentShot::inspect(g, app, page, visit).is_some()
}

type Job<T> = oneshot::Receiver<Result<T, CropError>>;
type Decoded = (GalleryCropDraft, image::RgbaImage);
type Reviewed = (GalleryCropReview, image::RgbaImage);
type Adjusted = (GalleryCropDraft, image::RgbaImage, CropRect);

// At most one crop worker across cancelled/reopened galleries. The slot is
// held until actual decoding/freezing/encoding exits, not until a UI is closed.
struct WorkerSlot;
static CROP_WORKER: AtomicBool = AtomicBool::new(false);

impl WorkerSlot {
    fn take() -> Option<Self> {
        CROP_WORKER.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some(Self)
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) { CROP_WORKER.store(false, Ordering::Release); }
}

fn work<T: Send + 'static>(
    app: &SteamApp, ctx: &egui::Context,
    task: impl FnOnce() -> Result<T, CropError> + Send + 'static,
) -> Result<Job<T>, CropError> {
    let slot = WorkerSlot::take().ok_or(CropError::Unavailable)?;
    let (tx, rx) = oneshot::channel();
    let wake = ctx.clone();
    app._rt.spawn_blocking(move || {
        let result = task();
        drop(slot);
        if tx.send(result).is_ok() { wake.request_repaint(); }
    });
    Ok(rx)
}

fn result<T>(job: &mut Job<T>) -> Option<Result<T, CropError>> {
    match job.try_recv() {
        Ok(result) => Some(result),
        Err(oneshot::error::TryRecvError::Empty) => None,
        Err(oneshot::error::TryRecvError::Closed) => Some(Err(CropError::ReadFailed)),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SaveTerminal {
    Saved,
    Cancelled,
    Failed(CropError),
}

// The sole worker receipt stays owned by this current visible modal even
// after a cancel request. Revocation is not itself a worker outcome.
struct SaveJob {
    job: Job<CropCopy>,
    expected: (u32, u32),
    cancel_requested: bool,
}

impl SaveJob {
    fn request_cancel(&mut self, permit: &GalleryCropPermit) -> bool {
        if self.cancel_requested { return false; }
        self.cancel_requested = true;
        permit.revoke();
        true
    }

    fn poll(&mut self, original: &Path) -> Option<SaveTerminal> {
        let found = match self.job.try_recv() {
            Ok(found) => found,
            Err(oneshot::error::TryRecvError::Empty) => return None,
            // The worker may already have linked a copy. A closed channel
            // cannot prove cancellation, failure to read, or success.
            Err(oneshot::error::TryRecvError::Closed) => Err(CropError::PublicationUnconfirmed),
        };
        Some(match found {
            Ok(receipt) if receipt.dimensions == self.expected && receipt.bytes > 0
                && receipt.path.parent() == original.parent()
                && receipt.path.as_path() != original
                && receipt.path.file_name().and_then(std::ffi::OsStr::to_str)
                    .is_some_and(|name| name.starts_with("aurora-crop-") && name.ends_with(".png")) =>
                    SaveTerminal::Saved,
            Ok(_) => SaveTerminal::Failed(CropError::PublicationUnconfirmed),
            Err(CropError::Cancelled) => SaveTerminal::Cancelled,
            Err(error) => SaveTerminal::Failed(error),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Poll {
    Changed,
    Saved,
    SavedAfterCancel,
}

enum Stage {
    Reading(Job<Decoded>),
    Edit {
        draft: GalleryCropDraft,
        image: egui::TextureHandle,
        selection: Selection,
        pointer: EditPointer,
    },
    Previewing(Job<Reviewed>),
    Adjusting(Job<Adjusted>),
    Review { review: GalleryCropReview, image: egui::TextureHandle },
    Saving(SaveJob),
    SaveResult(SaveTerminal),
    Error(CropError),
}

impl Stage {
    fn card_key(&self) -> u8 {
        match self {
            Self::Reading(_) => 1,
            Self::Edit { .. } => 2,
            Self::Previewing(_) => 3,
            Self::Review { .. } => 4,
            Self::Saving(save) if save.cancel_requested => 7,
            Self::Saving(_) => 5,
            Self::Error(_) => 6,
            Self::SaveResult(_) => 8,
            Self::Adjusting(_) => 9,
        }
    }
}

pub(super) struct Modal {
    key: CurrentShot,
    instance: u64,
    pub(super) return_focus: Id,
    stage: Stage,
    permit: Arc<GalleryCropPermit>,
    fence: MediaD01KeyFence,
    shown_as: Option<Id>,
    seen_review: Option<u64>,
    review_contact: ReviewContact,
    edge_keys: EdgeKeys,
    pad_directions: PadDirections,
    direction: Option<(u64, CropDirection)>,
}

impl Drop for Modal {
    fn drop(&mut self) { self.permit.revoke(); }
}

impl Modal {
    pub(super) fn note_pad_direction(&mut self, dir: Dir, source: u32, repeated: bool) {
        if !matches!(self.stage, Stage::Edit { .. }) { return; }
        self.pad_directions.push(CropDirection { dir, source: DirectionSource::Pad(source), repeated });
    }

    pub(super) fn capture_direction(&mut self, ctx: &egui::Context, queued: &[Press], pointer_hint: bool) {
        let pad = std::mem::take(&mut self.pad_directions);
        self.direction = if matches!(self.stage, Stage::Edit { .. })
            && ctx.viewport_id() == egui::ViewportId::ROOT && ctx.current_pass_index() == 0
        {
            let pulse = ctx.input(|i| crop_direction_batch(&i.events, queued, pad, pointer_hint));
            pulse.map(|pulse| (ctx.cumulative_frame_nr(), pulse))
        } else { None };
    }

    fn current(&self, g: &Gallery, app: &SteamApp, page: AppId, visit: u64) -> bool {
        CurrentShot::inspect(g, app, page, visit).is_some_and(|(key, _)| key == self.key)
    }

    fn action(&self, name: &'static str) -> Id {
        button_id(self.instance, self.stage.card_key(), name)
    }

    fn poll(&mut self, ctx: &egui::Context) -> Option<Poll> {
        let stage = match &mut self.stage {
            Stage::Reading(job) => result(job).map(|found| found.and_then(|(draft, image)| {
                let selection = Selection::whole(draft.dimensions()).ok_or(CropError::InvalidSelection)?;
                let image = texture(ctx, self.instance, "source", image);
                Ok(Stage::Edit { draft, image, selection, pointer: EditPointer::default() })
            })),
            Stage::Previewing(job) => result(job).map(|found| found.map(|(review, image)| {
                let image = texture(ctx, self.instance, "preview", image);
                Stage::Review { review, image }
            })),
            Stage::Adjusting(job) => result(job).map(|found| found.and_then(|(draft, image, rect)| {
                let selection = Selection::restore(draft.dimensions(), rect).ok_or(CropError::InvalidSelection)?;
                let image = texture(ctx, self.instance, "source", image);
                Ok(Stage::Edit { draft, image, selection, pointer: EditPointer::default() })
            })),
            Stage::Saving(save) => {
                let terminal = save.poll(&self.key.path)?;
                if terminal == SaveTerminal::Saved && !save.cancel_requested {
                    return Some(Poll::Saved);
                }
                // A late cancellation may lose to the original link claim.
                // Keep the terminal card until acknowledged; never call it
                // cancelled unless the original worker actually said so.
                self.stage = Stage::SaveResult(terminal);
                self.seen_review = None;
                return Some(if terminal == SaveTerminal::Saved { Poll::SavedAfterCancel } else { Poll::Changed });
            }
            _ => None,
        };
        if let Some(stage) = stage {
            self.stage = stage.unwrap_or_else(Stage::Error);
            self.seen_review = None;
            return Some(Poll::Changed);
        }
        None
    }
}

fn texture(
    ctx: &egui::Context, instance: u64, stage: &str, rgba: image::RgbaImage,
) -> egui::TextureHandle {
    let size = [rgba.width() as usize, rgba.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
    ctx.load_texture(format!("gallery-crop-{stage}-{instance}"), image, egui::TextureOptions::LINEAR)
}

fn button_id(instance: u64, phase: u8, name: &'static str) -> Id {
    Id::new(("gallery-crop", instance, phase, name))
}

pub(super) fn begin(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, page: AppId, origin: Id,
) -> bool {
    if !window_live(ui) { return false; }
    let Some((key, dir)) = CurrentShot::inspect(&bp.media, f.app, page, bp.page_focus_epoch) else {
        return false;
    };
    let instance = next_media_d01_instance();
    if instance == 0 { return false; }
    let source = key.clone().into_worker(dir, instance);
    let permit = Arc::new(GalleryCropPermit::new());
    permit.pulse_current_owner();
    let worker_permit = Arc::clone(&permit);
    let stage = work(f.app, ui.ctx(), move || source.read(worker_permit))
        .map_or_else(Stage::Error, Stage::Reading);
    bp.media.remember_asset_return(key.login, key.visit);
    let state = Modal {
        key, instance, return_focus: origin, stage, permit,
        fence: MediaD01KeyFence::default(), shown_as: None, seen_review: None,
        review_contact: ReviewContact::default(),
        edge_keys: EdgeKeys::default(), pad_directions: PadDirections::default(), direction: None,
    };
    restore_focus(&mut bp.focus, state.action("cancel"));
    bp.focus.take_press();
    bp.media.pending_focus = None;
    bp.media.crop = Some(state);
    ui.ctx().request_repaint();
    true
}

fn copy_error(error: CropError) -> &'static str {
    match error {
        CropError::Unavailable => t!("Crop copy is temporarily unavailable."),
        CropError::Stale => t!("The selected screenshot changed. Reopen it to crop."),
        CropError::InvalidSelection => t!("Select at least one pixel."),
        CropError::TooLarge => t!("This screenshot is too large to crop."),
        CropError::Cancelled => t!("Crop copy cancelled."),
        CropError::ReadFailed | CropError::DecodeFailed => t!("This screenshot file is missing or unreadable."),
        CropError::PermissionDenied => t!("Permission denied"),
        CropError::StorageFull => t!("Not enough disk space"),
        CropError::EncodeFailed | CropError::WriteFailed | CropError::NameCollision =>
            t!("Couldn't save a cropped copy."),
        CropError::PublicationUnconfirmed =>
            t!("A copy may exist. Check the gallery before trying again."),
    }
}

#[derive(Clone, Copy)]
struct Geometry {
    clip: Rect,
    image: Rect,
    status_y: f32,
    controls: Rect,
    cancel: Rect,
    yes: Rect,
}

fn geometry(card: Rect, clip: Rect, scale: f32, edit: bool) -> Geometry {
    let inset = card.shrink2(vec2(22.0 * scale, 14.0 * scale));
    let footer_h = paint::row_height(42.0, scale);
    let label_h = 22.0 * scale;
    let nudge_h = paint::row_height(41.0, scale);
    let controls_h = if edit { label_h + nudge_h } else { 0.0 };
    let footer_top = inset.bottom() - footer_h;
    let mid = inset.center().x;
    let gap = 8.0 * scale;
    let cancel = Rect::from_min_max(pos2(inset.left(), footer_top), pos2(mid - gap, inset.bottom()));
    let yes = Rect::from_min_max(pos2(mid + gap, footer_top), inset.right_bottom());
    let controls = Rect::from_min_max(
        pos2(inset.left(), footer_top - controls_h - 9.0 * scale),
        pos2(inset.right(), footer_top - 9.0 * scale),
    );
    let status_y = controls.top() - 20.0 * scale;
    let image = Rect::from_min_max(pos2(inset.left(), inset.top() + 42.0 * scale),
        pos2(inset.right(), status_y - 11.0 * scale));
    Geometry { clip: clip.intersect(card), image, status_y, controls, cancel, yes }
}

impl Geometry {
    fn nudge_button(&self, scale: f32, edge: Edge, button: usize) -> Rect {
        let gap = 7.0 * scale;
        let width = (self.controls.width() - gap * 3.0) / 4.0;
        let x = self.controls.left() + edge.index() as f32 * (width + gap);
        let height = paint::row_height(41.0, scale);
        let top = self.controls.bottom() - height;
        let part = (width - gap) * 0.5;
        Rect::from_min_size(pos2(x + button as f32 * (part + gap), top), vec2(part, height))
    }

    fn footer_three(&mut self, scale: f32) -> Rect {
        let row = self.cancel.union(self.yes);
        let gap = 8.0 * scale;
        let width = (row.width() - 2.0 * gap) / 3.0;
        self.cancel = Rect::from_min_size(row.min, vec2(width, row.height()));
        let middle = self.cancel.translate(vec2(width + gap, 0.0));
        self.yes = Rect::from_min_max(pos2(middle.right() + gap, row.top()), row.max);
        middle
    }

    fn edit_reset(&mut self, scale: f32) -> Rect {
        self.footer_three(scale)
    }

    // Only the actual confirmation card gains Adjust. Keep the separate
    // Cancel and Save controls and the original two-button layout elsewhere.
    fn review_adjust(&mut self, scale: f32) -> Rect {
        self.footer_three(scale)
    }
}

fn image_guide_rect(canvas: Rect, clip: Rect) -> Option<Rect> {
    (canvas.width() < MIN_GUIDE_PX || canvas.height() < MIN_GUIDE_PX)
        .then(|| min_visible_rect(canvas, clip, MIN_GUIDE_PX))
}

fn visible_image(p: &egui::Painter, clip: Rect, texture: &egui::TextureHandle, canvas: Rect) -> bool {
    if !canvas.is_positive() || !clip.contains_rect(canvas) { return false; }
    let clipped = p.with_clip_rect(clip);
    if let Some(guide) = image_guide_rect(canvas, clip) {
        clipped.rect_filled(guide, egui::CornerRadius::ZERO, Color32::from_black_alpha(96));
        clipped.rect_stroke(guide, egui::CornerRadius::ZERO,
            egui::Stroke::new(1.5, Color32::from_white_alpha(128)), egui::StrokeKind::Middle);
    }
    // The guide alone may grow. Pixel snapping can collapse a subpixel rect;
    // rect feathering can invert its interior. Use an exact, unfeathered quad
    // for thin textures; a missing raster sample is represented by the guide.
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    if canvas.size().min_elem() * clipped.ctx().pixels_per_point() <= 2.0 {
        let mut quad = egui::Mesh::with_texture(texture.id());
        quad.add_rect_with_uv(canvas, uv, Color32::WHITE);
        clipped.add(egui::Shape::mesh(quad));
    } else {
        clipped.add(egui::epaint::RectShape::filled(canvas, egui::CornerRadius::ZERO, Color32::WHITE)
            .with_round_to_pixels(false).with_texture(texture.id(), uv));
    }
    true
}

fn window_live(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.input(|i| i.raw.focused
        && i.viewport().focused != Some(false) && i.viewport().minimized != Some(true)
        && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
}

fn crop_presentation_identity(instance: u64, phase: u8, card: Rect, clip: Rect,
    scale: f32, pixels_per_point: f32) -> Id {
    // A DPI/scale transition can preserve every logical rectangle. The
    // physical reviewed presentation and its held contact still changed.
    media_d01_identity(instance, Id::new(phase), card, clip)
        .with((scale.to_bits(), pixels_per_point.to_bits()))
}

fn fresh_preview(prior: Option<u64>, frame: u64, pass: usize, discard: bool, visible: bool) -> bool {
    visible && pass == 0 && !discard
        && prior.is_some_and(|seen| seen.checked_add(1) == Some(frame))
}

fn observe_review_frame(prior: &mut Option<u64>, frame: u64, pass: usize,
    discard: bool, visible: bool) -> bool {
    let fresh = fresh_preview(*prior, frame, pass, discard, visible);
    if !visible || discard {
        *prior = None;
    } else if pass == 0 {
        // Refresh the witness on every accepted visible frame. A skipped
        // frame or a discarded/covered pass cannot donate confirmation.
        *prior = Some(frame);
    }
    fresh
}

#[derive(Default)]
struct ReviewContact {
    wait_release: bool,
    blocked_frame: Option<u64>,
}

impl ReviewContact {
    fn permits(&mut self, frame: u64, fresh: bool, down: bool, primary_event: bool) -> bool {
        if !fresh && (down || primary_event) {
            self.wait_release |= down;
            self.blocked_frame = Some(frame);
        }
        if self.wait_release {
            self.blocked_frame = Some(frame);
            if !down { self.wait_release = false; }
        }
        fresh && self.blocked_frame != Some(frame)
    }
}

fn terminal_close_allowed(ready: bool, pass: usize, discard: bool, just_arrived: bool) -> bool {
    ready && pass == 0 && !discard && !just_arrived
}

// Preserve the opened asset and its scroll position, not just its old button.
pub(super) fn restore_opener(g: &mut Gallery, origin: Option<Id>) -> Id {
    g.trim_child_return_edge = true;
    g.step = 0;
    g.page_step = 0;
    g.select_index = None;
    let target = match origin {
        Some(original) if !g.schedule_player_asset_return() => original,
        Some(_) => shot_focus_id(), // neutral until the anchored scan resolves
        None => {
            g.asset_return = None;
            g.asset_return_pending = false;
            g.steam_shelf_return = None;
            shot_focus_id()
        }
    };
    g.pending_focus = Some(target);
    target
}

fn close(bp: &mut BigPicture, ui: &Ui, origin: Option<Id>) {
    let target = restore_opener(&mut bp.media, origin);
    restore_focus(&mut bp.focus, target);
    bp.focus.take_press();
    ui.ctx().request_repaint();
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, page: AppId, area: Rect) -> bool {
    let Some(mut modal) = bp.media.crop.take() else { return false; };
    // No positive action, repaint liveness or feedback for a vanished owner,
    // changed root/tab/source, another visit, or a non-input-owned frame.
    if !modal.current(&bp.media, f.app, page, bp.page_focus_epoch) || !window_live(ui) {
        close(bp, ui, None);
        return true;
    }
    // The in-memory row can outlive the file. Never retain the old editable
    // pixels; an already-issued save still owns its real terminal receipt.
    if matches!(&modal.stage, Stage::Reading(_) | Stage::Edit { .. } | Stage::Previewing(_)
        | Stage::Review { .. } | Stage::Adjusting(_))
        && !bp.media.album.as_ref().is_some_and(Album::current_screenshot_preview)
    {
        modal.permit.revoke();
        modal.stage = Stage::Error(CropError::Stale);
        modal.seen_review = None;
        modal.shown_as = None;
        restore_focus(&mut bp.focus, modal.action("cancel"));
        bp.focus.take_press();
    }
    if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && !matches!(&modal.stage, Stage::Saving(save) if save.cancel_requested)
        && !matches!(&modal.stage, Stage::SaveResult(_)) {
        modal.permit.pulse_current_owner();
    }
    bp.media.step = 0;
    bp.media.page_step = 0;
    bp.media.select_index = None;
    let mut terminal_just_arrived = false;
    match modal.poll(ui.ctx()) {
        Some(Poll::Saved) => {
            bp.media.refresh = true;
            f.app.toast(f.now, t!("Cropped copy saved"), "");
            close(bp, ui, Some(modal.return_focus));
            return true;
        }
        Some(Poll::Changed | Poll::SavedAfterCancel) => {
            terminal_just_arrived = matches!(&modal.stage, Stage::SaveResult(_));
            if matches!(&modal.stage, Stage::SaveResult(SaveTerminal::Saved |
                SaveTerminal::Failed(CropError::PublicationUnconfirmed))) {
                // An unconfirmed publication may exist; refresh the current
                // gallery without inferring success or attempting another save.
                bp.media.refresh = true;
            }
            restore_focus(&mut bp.focus, modal.action("cancel"));
            bp.focus.take_press();
            ui.ctx().request_repaint();
        }
        None => {}
    }

    let scale = super::super::steam_views_scale(bp, ui, f)
        .min(area.width() / 765.0).min(area.height() / 470.0);
    if !area.is_positive() || !scale.is_finite() || scale <= 0.0 {
        close(bp, ui, Some(modal.return_focus));
        return true;
    }
    let target = Rect::from_center_size(area.center(), vec2(745.0, 450.0) * scale);
    let shown_as = crop_presentation_identity(modal.instance, modal.stage.card_key(), target,
        area.intersect(ui.clip_rect()), scale, ui.ctx().pixels_per_point());
    if modal.shown_as != Some(shown_as) {
        modal.seen_review = None;
        modal.edge_keys.retire();
        modal.shown_as = Some(shown_as);
    }
    let cancel_id = modal.action("cancel");
    let yes_id = modal.action("positive");
    let phase = modal.stage.card_key();
    let edit = matches!(&modal.stage, Stage::Edit { .. });
    let (card, chrome, entrance) = zoo::paint_d01_entrance_gated(
        ui, area, target, scale, ui.is_enabled(), shown_as, true, 1.0,
    );
    let mut g = geometry(card, area.intersect(ui.clip_rect()), scale, edit);
    let reset_rect = edit.then(|| g.edit_reset(scale));
    let adjust_rect = matches!(&modal.stage, Stage::Review { .. }).then(|| g.review_adjust(scale));
    let editor_bounds = Rect::from_min_max(
        pos2(g.clip.left(), g.clip.top()),
        pos2(g.clip.right(), g.controls.top().min(g.cancel.top())),
    ).intersect(g.clip);
    let ready = modal.fence.ready(ui, shown_as, entrance.confirmation_allowed());
    let pass = ui.ctx().current_pass_index() as usize;
    let discard = ui.ctx().will_discard();
    let input_pass = pass == 0 && !discard;
    let p = ui.painter().with_clip_rect(g.clip);
    paint::line(&p, pos2(card.center().x, card.top() + 27.0 * scale), Align2::CENTER_CENTER,
        t!("Crop screenshot"), w::font_bold(23.0 * scale), SpPalette::HIGH_EMPHASIS, card.width() - 32.0 * scale);

    let mut selected_dims = None;
    let mut more = None;
    let mut save_note = None;
    let mut full_preview = false;
    let mut full_editor = false;
    let mut consumed_pointer = false;
    match &mut modal.stage {
        Stage::Reading(_) | Stage::Previewing(_) | Stage::Adjusting(_) => {
            more = Some(t!("Loading…"));
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        Stage::Saving(save) => {
            more = Some(if save.cancel_requested { t!("Waiting for cancellation confirmation…") } else { t!("Saving") });
            save_note = Some(t!("Cancellation may be too late. A saved copy stays in the gallery; leaving this view hides the result."));
            // A revoked permit is never pulsed into a new save. Keep polling
            // the same receipt while this exact current modal is visible.
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        Stage::SaveResult(terminal) => more = Some(match terminal {
            SaveTerminal::Saved => t!("Cropped copy saved"),
            SaveTerminal::Cancelled => copy_error(CropError::Cancelled),
            SaveTerminal::Failed(error) => copy_error(*error),
        }),
        Stage::Error(error) => more = Some(copy_error(*error)),
        Stage::Edit { image, selection, pointer, .. } => {
            let canvas = fit_pixels(g.image, selection.size)
                .filter(|at| visible_image(&p, g.clip, image, *at));
            full_editor = canvas.is_some();
            if input_pass {
                let surface = canvas.filter(|_| ready)
                    .and_then(|at| EditSurface::in_bounds(at, editor_bounds, ui.ctx().pixels_per_point()));
                consumed_pointer = ui.input(|i| {
                    let zoomed = i.zoom_delta() != 1.0;
                    pointer.frame(selection, surface.filter(|_| !zoomed),
                        &i.events, i.pointer.primary_down()) || zoomed
                });
                    let pulse = modal.direction.take().filter(|(frame, _)| *frame == ui.ctx().cumulative_frame_nr());
                    if let Some((edge, button)) = modal.edge_keys.armed {
                        let id = button_id(modal.instance, phase, edge.buttons()[button]);
                        let rect = g.nudge_button(scale, edge, button);
                        let nav = bp.focus.last_dir;
                        let from = bp.focus.direction_source_id();
                        if surface.is_none() || consumed_pointer || pointer.blocked() || bp.focus.by_pointer
                            || !media_d01_visible(ui, rect, g.clip)
                        {
                            modal.edge_keys.retire();
                        } else if let Some(dir) = nav {
                            if from == Some(id) && edge.direction(dir).is_some() {
                                // Do not let the generic geometry move change owner.
                                // Mixed or stale input may never resize or confirm.
                                bp.focus.redirect_direction(id);
                                bp.focus.take_press();
                                consumed_pointer = true;
                                if let Some((_, pulse)) = pulse.filter(|(_, p)| p.dir == dir)
                                    && let Some(step) = modal.edge_keys.step(pulse, selection.size)
                                {
                                    selection.nudge(edge, step);
                                    ui.ctx().request_repaint();
                                } else {
                                    modal.edge_keys.hold = None;
                                }
                            } else {
                                // Moving perpendicular leaves this edge and uses
                                // ordinary navigation; select the next edge with A.
                                modal.edge_keys.retire();
                            }
                        } else if bp.focus.current != Some(id) {
                            modal.edge_keys.retire();
                        }
                    }
            }
            let gap = 7.0 * scale;
            let width = (g.controls.width() - gap * 3.0) / 4.0;
            let coarse = f.lt || f.rt;
            for (edge, label) in [
                (Edge::Left, t!("Left")),
                (Edge::Top, t!("Top")),
                (Edge::Right, t!("Right")),
                (Edge::Bottom, t!("Bottom")),
            ] {
                let x = g.controls.left() + edge.index() as f32 * (width + gap);
                let armed = modal.edge_keys.armed.is_some_and(|(e, _)| e == edge);
                let cue = armed.then(|| if edge.horizontal() { "\u{2194}" } else { "\u{2195}" });
                let adornment = cue.map(|cue| format!("{label}  {cue}"));
                paint::line(&p, pos2(x + width * 0.5, g.controls.top() + 8.0 * scale),
                    Align2::CENTER_CENTER, adornment.as_deref().unwrap_or(label), w::font(15.0 * scale),
                    if armed { SpPalette::HIGH_EMPHASIS } else { steam_skin_views::STEAM_TEXT_SECONDARY }, width);
                let magnitude = if coarse {
                    let axis = if edge.horizontal() { selection.size.0 } else { selection.size.1 };
                    (axis / 80).max(1) as i32
                } else { 1 };
                for (j, name) in edge.buttons().into_iter().enumerate() {
                    let rect = g.nudge_button(scale, edge, j);
                    let id = button_id(modal.instance, phase, name);
                    let controller = bp.focus.controller_press_on(id);
                    let help = if j == 0 { "\u{2212}" } else { "+" };
                    let hit = sp_button(ui, &mut bp.focus, id, rect, g.clip, None,
                        help, SpButtonKind::Neutral, None, scale);
                    if full_editor && !consumed_pointer && !pointer.blocked()
                        && media_d01_affirmative(ui, ready && input_pass, rect, g.clip, hit.activated, bp.focus.moved) {
                        selection.nudge(edge, if j == 0 { -magnitude } else { magnitude });
                        if controller { modal.edge_keys.arm(edge, j); }
                        else { modal.edge_keys.retire(); }
                        // A new preview still needs an independent confirmation.
                        consumed_pointer = true;
                        ui.ctx().request_repaint();
                    }
                }
            }
            // Paint and label the post-nudge source rectangle in the same
            // accepted frame, using the exact same bounds as the hit-test.
            selected_dims = Some((selection.rect.width, selection.rect.height));
            if let Some(canvas) = canvas {
                let inside = selection.screen_rect(canvas);
                let shade = Color32::from_black_alpha(154);
                for outside in [
                    Rect::from_min_max(canvas.min, pos2(canvas.right(), inside.top())),
                    Rect::from_min_max(pos2(canvas.left(), inside.bottom()), canvas.max),
                    Rect::from_min_max(pos2(canvas.left(), inside.top()), pos2(inside.left(), inside.bottom())),
                    Rect::from_min_max(pos2(inside.right(), inside.top()), pos2(canvas.right(), inside.bottom())),
                ] {
                    if outside.is_positive() { p.rect_filled(outside, egui::CornerRadius::ZERO, shade); }
                }
                let guide = min_visible_rect(canvas, editor_bounds, MIN_GUIDE_PX);
                let frame = min_visible_rect(inside, guide, MIN_SELECTION_FRAME_PX);
                let stroke_w = (2.0 * scale).min(frame.width().min(frame.height()) * 0.4).max(1.0);
                p.rect_stroke(frame, egui::CornerRadius::ZERO,
                    egui::Stroke::new(stroke_w, SpPalette::HIGH_EMPHASIS), egui::StrokeKind::Inside);
                let handle_outline = egui::Stroke::new(1.0, Color32::from_black_alpha(200));
                for handle in Handle::ALL {
                    let rect = handle.visual_rect(frame, scale);
                    p.rect_filled(rect, egui::CornerRadius::same(1), SpPalette::HIGH_EMPHASIS);
                    p.rect_stroke(rect, egui::CornerRadius::same(1), handle_outline, egui::StrokeKind::Outside);
                }
            }
        }
        Stage::Review { review, image } => {
            let size = review.dimensions();
            selected_dims = Some(size);
            full_preview = fit_pixels(g.image, size)
                .is_some_and(|canvas| visible_image(&p, g.clip, image, canvas));
        }
    }
    if let Some((w, h)) = selected_dims {
        let dims = format!("{w} × {h} px");
        paint::line(&p, pos2(card.center().x, g.status_y), Align2::CENTER_CENTER, &dims,
            w::font(16.0 * scale), steam_skin_views::STEAM_TEXT_SECONDARY, g.image.width());
    }
    if let Some(status) = more {
        if g.image.is_positive() {
            if let Some(note) = save_note {
                let text_p = p.with_clip_rect(g.image.intersect(p.clip_rect()));
                let heading = paint::wrapped(&text_p, pos2(g.image.left(), g.image.top()+16.0*scale), status,
                    w::font(18.0 * scale), steam_skin_views::STEAM_TEXT_SECONDARY,g.image.width(),4);
                paint::wrapped(&text_p,pos2(g.image.left(),heading.bottom()+12.0*scale),note,
                    w::font(16.0*scale),steam_skin_views::STEAM_TEXT_SECONDARY,g.image.width(),8);
            } else {
                paint::wrapped(&p, pos2(g.image.left(), g.image.center().y - 24.0 * scale), status,
                    w::font(18.0 * scale), steam_skin_views::STEAM_TEXT_SECONDARY, g.image.width(), 4);
            }
        }
    }
    let cancelling = matches!(&modal.stage, Stage::Saving(save) if save.cancel_requested);
    bp.preferred = (!cancelling).then_some(cancel_id);
    let cancel_text = match &modal.stage {
        Stage::Saving(save) if save.cancel_requested => t!("Cancelling…"),
        Stage::Saving(_) => t!("Cancel save"),
        Stage::SaveResult(_) => t!("Close"),
        _ => t!("Cancel"),
    };
    let cancelled_button = if cancelling {
        let disabled = ui.new_child(egui::UiBuilder::new().max_rect(g.cancel).disabled());
        let _ = sp_button(&disabled,&mut bp.focus,cancel_id,g.cancel,g.clip,None,
            cancel_text,SpButtonKind::Neutral,None,scale);
        false
    } else {
        sp_button(ui, &mut bp.focus, cancel_id, g.cancel, g.clip, None,
            cancel_text, SpButtonKind::Neutral, None, scale).activated
    };
    let frame = ui.ctx().cumulative_frame_nr();
    let reviewed = ready && full_preview && media_d01_visible(ui, g.yes, g.clip);
    let fresh = observe_review_frame(&mut modal.seen_review, frame, pass, discard, reviewed);
    if reviewed && pass == 0 && !discard && !fresh { ui.ctx().request_repaint(); }
    let can_save = pass == 0 && matches!(&modal.stage, Stage::Review { .. })
        && ui.input(|i| {
            let primary_event = i.raw.events.iter().any(|event| matches!(event,
                egui::Event::PointerButton { button: egui::PointerButton::Primary, .. }));
            modal.review_contact.permits(frame, fresh, i.pointer.primary_down(), primary_event)
        });
    let positive_label = match &modal.stage {
        Stage::Edit { .. } => Some(t!("Preview")),
        Stage::Review { .. } => Some(t!("Save cropped copy")),
        _ => None,
    };
    if let Some(rect) = reset_rect {
        let hit = sp_button(ui, &mut bp.focus, modal.action("reset"), rect, g.clip, None,
            t!("Reset"), SpButtonKind::Neutral, None, scale);
        if let Stage::Edit { selection, pointer, .. } = &mut modal.stage
            && full_editor && !consumed_pointer && !pointer.blocked()
            && media_d01_affirmative(ui, ready && input_pass, rect, g.clip, hit.activated, bp.focus.moved)
        {
            selection.reset();
            modal.edge_keys.retire();
            consumed_pointer = true;
            ui.ctx().request_repaint();
        }
    }
    let mut adjust = false;
    if let Some(rect) = adjust_rect {
        let hit = sp_button(ui,&mut bp.focus,modal.action("adjust"),rect,g.clip,None,
            t!("Adjust"),SpButtonKind::Neutral,None,scale);
        adjust = media_d01_affirmative(ui,can_save,rect,g.clip,hit.activated,bp.focus.moved);
    }
    let mut positive = false;
    if let Some(label) = positive_label {
        let hit = sp_button(ui, &mut bp.focus, yes_id, g.yes, g.clip, None,
            label, SpButtonKind::InstallBlue, None, scale);
        let may = if edit {
            ready && full_editor && pass == 0 && !discard && !consumed_pointer
                && matches!(&modal.stage, Stage::Edit { pointer, .. } if !pointer.blocked())
        } else { can_save };
        positive = media_d01_affirmative(ui, may, g.yes, g.clip, hit.activated, bp.focus.moved);
    }
    drop(entrance);
    let back = ui.input_mut(|i| {
        let escape = i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::B | egui::Key::Escape, pressed: true, repeat: false, modifiers, ..
        } if *modifiers == egui::Modifiers::NONE));
        let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::B);
        let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        escape
    });
    if back || ((!edit || input_pass) && !consumed_pointer
        && (chrome.dismissed_outside || (cancelled_button && !bp.focus.moved))) {
        if let Stage::Saving(save) = &mut modal.stage {
            // Local explicit cancel/back requests stop-before-publication
            // rather than discarding the only receipt. The outer global Back,
            // owner loss and privacy destruction still drop/revoke as before.
            let accepted = pass == 0 && !discard && (back || (ready
                && (chrome.dismissed_outside || media_d01_visible(ui,g.cancel,g.clip))));
            if accepted && save.request_cancel(&modal.permit) {
                modal.seen_review=None;
                modal.shown_as=None;
            }
            bp.focus.take_press();
            bp.media.crop = Some(modal);
            ui.ctx().request_repaint();
            return true;
        }
        if matches!(&modal.stage, Stage::SaveResult(_))
            && !terminal_close_allowed(ready,pass,discard,terminal_just_arrived) {
            // The release which belonged to Cancel save (or the old card)
            // must not acknowledge a newly arriving outcome on the same
            // frame. Outer global Back still drops the modal as before.
            bp.focus.take_press();
            bp.media.crop=Some(modal);
            ui.ctx().request_repaint();
            return true;
        }
        close(bp, ui, Some(modal.return_focus));
        return true;
    }
    if adjust || positive {
        bp.focus.take_press();
        if !modal.current(&bp.media, f.app, page, bp.page_focus_epoch) {
            close(bp, ui, None);
            return true;
        }
        let old = std::mem::replace(&mut modal.stage, Stage::Error(CropError::Cancelled));
        modal.stage = match old {
            Stage::Edit { draft, selection, .. } => {
                let rect = selection.rect;
                work(f.app, ui.ctx(), move || draft.review(rect))
                    .map_or_else(Stage::Error, Stage::Previewing)
            }
            Stage::Review { review, .. } if adjust && can_save => {
                work(f.app,ui.ctx(),move || review.adjust())
                    .map_or_else(Stage::Error,Stage::Adjusting)
            }
            Stage::Review { review, .. } if positive && can_save && modal.permit.arm() => {
                let expected = review.dimensions();
                match work(f.app, ui.ctx(), move || review.publish()) {
                    Ok(job) => Stage::Saving(SaveJob { job, expected, cancel_requested:false }),
                    Err(error) => { modal.permit.revoke(); Stage::Error(error) }
                }
            }
            other => other,
        };
        modal.seen_review = None;
        modal.edge_keys.retire();
        modal.direction = None;
        restore_focus(&mut bp.focus, modal.action("cancel"));
        ui.ctx().request_repaint();
    } else if !ready || consumed_pointer {
        bp.focus.take_press();
    }
    bp.media.crop = Some(modal);
    true
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn w52_crop_edge_buttons_at_150_percent_do_not_overlap_image_or_footer() {
        let scale = 1.5;
        let card = Rect::from_center_size(pos2(800.0,540.0),vec2(745.0,450.0)*scale);
        let g = geometry(card, card, scale, true);
        let buttons: Vec<_> = [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom]
            .into_iter().flat_map(|edge| [g.nudge_button(scale, edge, 0), g.nudge_button(scale, edge, 1)])
            .collect();
        for (idx, rect) in buttons.iter().enumerate() {
            assert!(rect.is_positive() && g.clip.contains_rect(*rect));
            assert!(!rect.intersects(g.image) && !rect.intersects(g.yes) && !rect.intersects(g.cancel));
            assert!(!buttons[..idx].iter().any(|other| rect.intersects(*other)));
        }
    }

    fn fake_save() -> (oneshot::Sender<Result<CropCopy,CropError>>, SaveJob) {
        let (tx, job)=oneshot::channel();
        (tx,SaveJob{job,expected:(4,3),cancel_requested:false})
    }

    #[test]
    fn w52_gallery_crop_explicit_cancel_waits_original_terminal_and_never_duplicates() {
        let original=PathBuf::from("synthetic/fixture.png");
        assert!(!terminal_close_allowed(true,0,false,true));
        assert!(!terminal_close_allowed(false,0,false,false));
        assert!(!terminal_close_allowed(true,1,false,false));
        assert!(!terminal_close_allowed(true,0,true,false));
        assert!(terminal_close_allowed(true,0,false,false));
        for terminal in [SaveTerminal::Cancelled,SaveTerminal::Saved,SaveTerminal::Failed(CropError::StorageFull)] {
            let (tx,mut save)=fake_save();
            let permit=GalleryCropPermit::new();
            permit.pulse_current_owner();
            assert!(permit.arm());
            assert!(save.request_cancel(&permit));
            assert!(!save.request_cancel(&permit));
            assert!(save.poll(&original).is_none()); // same receiver retained
            assert!(!permit.arm());
            let receipt=match terminal {
                SaveTerminal::Cancelled=>Err(CropError::Cancelled),
                SaveTerminal::Saved=>Ok(CropCopy{path:original.with_file_name("aurora-crop-synthetic.png"),dimensions:(4,3),bytes:12,sha256:[0;32]}),
                SaveTerminal::Failed(error)=>Err(error),
            };
            tx.send(receipt).unwrap();
            assert_eq!(save.poll(&original),Some(terminal));
        }
    }

    #[test]
    fn w52_gallery_crop_closed_receiver_and_wrong_receipt_are_not_cancelled_or_saved() {
        let original=PathBuf::from("synthetic/fixture.png");
        let (tx,mut save)=fake_save();
        drop(tx);
        assert_eq!(save.poll(&original),Some(SaveTerminal::Failed(CropError::PublicationUnconfirmed)));
        for path in [original.clone(),PathBuf::from("other/aurora-crop-synthetic.png")] {
            let (tx,mut save)=fake_save();
            tx.send(Ok(CropCopy{path,dimensions:(4,3),bytes:12,sha256:[0;32]})).unwrap();
            assert_eq!(save.poll(&original),Some(SaveTerminal::Failed(CropError::PublicationUnconfirmed)));
        }
    }

    #[test]
    fn w52_gallery_crop_adjust_preserves_rect_and_disjoint_review_buttons() {
        let rect=CropRect{x:1,y:2,width:4,height:3};
        assert_eq!(Selection::restore((8,6),rect).unwrap().rect,rect);
        assert!(Selection::restore((4,6),rect).is_none());
        assert!(Selection::restore((8,6),CropRect{width:0,..rect}).is_none());
        assert_ne!(button_id(7,4,"adjust"),button_id(7,4,"cancel"));
        assert_ne!(button_id(7,4,"adjust"),button_id(7,4,"positive"));
        for scale in [1.0,1.25,1.42,1.5] {
            let card=Rect::from_center_size(pos2(800.0,540.0),vec2(745.0,450.0)*scale);
            let mut g=geometry(card,card,scale,false);
            let adjust=g.review_adjust(scale);
            assert!(g.clip.contains_rect(adjust)&&adjust.is_positive());
            assert!(!g.cancel.intersects(adjust)&&!g.yes.intersects(adjust)&&!g.cancel.intersects(g.yes));
            assert!(g.image.bottom()<adjust.top());
        }
        let shot=CurrentShot{owner:7,login:11,visit:3,page:42,app:42,
            root:PathBuf::from("synthetic"),path:PathBuf::from("synthetic/fixture.png"),
            stamp:FileStamp(1,2,12,3,4,(5,6)),tab:MediaTab::Screenshots};
        for changed in [CurrentShot{owner:8,..shot.clone()},CurrentShot{login:12,..shot.clone()},
            CurrentShot{visit:4,..shot.clone()},CurrentShot{stamp:FileStamp(1,3,12,3,4,(5,6)),..shot.clone()}] {
            assert_ne!(shot,changed);
        }
    }

    #[test]
    fn w52_gallery_crop_save_requires_visible_prior_frame_and_accepted_first_pass() {
        assert!(!fresh_preview(None, 2, 0, false, true));
        assert!(!fresh_preview(Some(2), 2, 0, false, true));
        assert!(!fresh_preview(Some(2), 3, 0, false, false));
        assert!(!fresh_preview(Some(2), 3, 0, true, true));
        assert!(!fresh_preview(Some(2), 3, 1, false, true));
        assert!(fresh_preview(Some(2), 3, 0, false, true));
    }


    #[test]
    fn w53_m52d_review_requires_adjacent_visible_committed_frame() {
        let mut seen = None;
        assert!(!observe_review_frame(&mut seen, 10, 0, false, true));
        assert!(observe_review_frame(&mut seen, 11, 0, false, true));
        assert_eq!(seen, Some(11));
        // Layout visits may be folded away without running the modal at all.
        assert!(!observe_review_frame(&mut seen, 13, 0, false, true));
        assert!(observe_review_frame(&mut seen, 14, 0, false, true));
        assert!(!observe_review_frame(&mut seen, 15, 0, true, true));
        assert_eq!(seen, None);
        assert!(!observe_review_frame(&mut seen, 16, 1, false, true));
        assert!(!observe_review_frame(&mut seen, 17, 0, false, true));
        assert!(observe_review_frame(&mut seen, 18, 0, false, true));
        assert!(!observe_review_frame(&mut seen, 18, 1, false, true));
        assert!(!observe_review_frame(&mut seen, 19, 0, false, false));
        assert!(!observe_review_frame(&mut seen, 20, 0, false, true));
        assert!(observe_review_frame(&mut seen, 21, 0, false, true));
        assert!(!fresh_preview(Some(u64::MAX), 0, 0, false, true));
    }

    #[test]
    fn w53_m52d_same_logical_rect_dpi_and_scale_reflow_retire_the_held_review_contact() {
        let card = Rect::from_min_size(Pos2::ZERO, vec2(745.,450.));
        let old = crop_presentation_identity(7, 4, card, card, 1.0, 1.0);
        assert_ne!(old, crop_presentation_identity(7, 4, card, card, 1.0, 1.42));
        assert_ne!(old, crop_presentation_identity(7, 4, card, card, 1.42, 1.0));
        assert_ne!(old, crop_presentation_identity(8, 4, card, card, 1.0, 1.0));
        let mut seen = None;
        let mut contact = ReviewContact::default();
        let first = observe_review_frame(&mut seen, 1, 0, false, true);
        assert!(!contact.permits(1, first, false, false));
        let held = observe_review_frame(&mut seen, 2, 0, false, true);
        assert!(contact.permits(2, held, true, true));
        // The reflow keeps the same logical card and button: first visible
        // frame has no authority and must retire this earlier press.
        seen = None;
        let reflow = observe_review_frame(&mut seen, 3, 0, false, true);
        assert!(!contact.permits(3, reflow, true, false));
        let next = observe_review_frame(&mut seen, 4, 0, false, true);
        assert!(!contact.permits(4, next, false, true));
        assert!(!contact.permits(4, next, false, false)); // same-frame repaint
        let fresh = observe_review_frame(&mut seen, 5, 0, false, true);
        assert!(contact.permits(5, fresh, true, true));
    }

    #[test]
    fn w52_gallery_crop_preview_and_confirmation_are_disjoint_and_clipped() {
        assert_ne!(button_id(7, 2, "positive"), button_id(7, 4, "positive"));
        assert_ne!(button_id(7, 4, "positive"), button_id(8, 4, "positive"));
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let card = Rect::from_center_size(pos2(800.0, 540.0), vec2(745.0, 450.0) * scale);
            for edit in [false, true] {
                let g = geometry(card, card, scale, edit);
                let img = fit_pixels(g.image, (1, 4)).unwrap();
                assert!(g.clip.contains_rect(img));
                assert!(g.clip.contains_rect(g.cancel) && g.clip.contains_rect(g.yes));
                assert!(!g.cancel.intersects(g.yes));
                assert!(!img.intersects(g.cancel) && !img.intersects(g.yes));
                if edit { assert!(g.controls.is_positive() && g.controls.bottom() < g.cancel.top()); }
            }
        }
    }

    #[test]
    fn w53_m30h_crop_review_keeps_texture_aspect_and_source_pixels() {
        use egui::epaint::Primitive;
        use egui::{Event, RawInput, Shape, TextureId, ViewportId};

        fn walk<'a>(shape: &'a Shape, out: &mut Vec<&'a Shape>) {
            if let Shape::Vec(shapes) = shape {
                for shape in shapes { walk(shape, out); }
            } else {
                out.push(shape);
            }
        }

        // Both stages call visible_image with their own production geometry.
        // Keep the same renderer across Edit/Review and all uploads at each DPR.
        for (locale, dpr) in [(i18n::Lang::SimplifiedChinese, 1.42), (i18n::Lang::English, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1240.0, 850.0));
            // The 4096-pixel source must fit before load_texture runs. The
            // offscreen context starts with egui's conservative 2048 limit.
            let mut warmup = ctx.run_ui(RawInput {
                screen_rect: Some(screen), max_texture_side: Some(4096), ..Default::default()
            }, |_| {});
            textures.finish(&mut warmup);
            assert_eq!(ctx.input(|input| input.max_texture_side), 4096);
            let card = Rect::from_center_size(screen.center(), vec2(765.0, 530.0));
            let clip = card.shrink(5.0);
            let sample = |x: usize, y: usize| {
                Color32::from_rgb((x.wrapping_mul(37) % 251) as u8,
                    (y.wrapping_mul(61) % 251) as u8, ((x+3*y+31) % 253) as u8)
            };
            // Already transposed after orientation decoding, mirroring the
            // dimensions delivered by the crop service for an EXIF 90-deg source.
            let rotated = image::imageops::rotate90(&image::RgbImage::new(360, 640)).dimensions();
            for (w, h) in [(1,1080), (1080,1), (2,4096), (640,360), rotated] {
                let (wu, hu) = (w as usize, h as usize);
                let mut pixels = Vec::with_capacity(wu*hu);
                for y in 0..hu { for x in 0..wu { pixels.push(sample(x,y)); } }
                let texture = ctx.load_texture("synthetic crop aspect",
                    egui::ColorImage::new([wu,hu], pixels), egui::TextureOptions::LINEAR);
                let id = texture.id();
                for edit in [true, false] {
                    let g = geometry(card, clip, 1.0, edit);
                    let canvas = fit_pixels(g.image, (w,h)).unwrap();
                    let guide = image_guide_rect(canvas, g.clip);
                    let thin = canvas.size().min_elem() * dpr <= 2.0;
                    let mut input = RawInput { screen_rect: Some(screen), events: Vec::<Event>::new(),
                        ..Default::default() };
                    input.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                    let mut output = ctx.run_ui(input, |ui| {
                        let label = if edit { "Crop screenshot" } else { "Save cropped copy" };
                        ui.label(i18n::tr_for_language(locale, label));
                        assert!(visible_image(ui.painter(), g.clip, &texture, canvas));
                    });
                    textures.with_frame(&mut output, |frame, output| {
                        let uploaded = frame.image(id).expect("crop texture uploaded via actual egui delta");
                        assert_eq!(uploaded.size, [wu,hu]);
                        for (x,y) in [(0,0), (wu-1,0), (0,hu-1), (wu-1,hu-1), (wu/3,hu/3)] {
                            assert_eq!(uploaded.pixels[y*wu+x], sample(x,y));
                        }
                        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0,1.0));
                        let mut raster_count = 0;
                        let mut guide_found = false;
                        for entry in &output.shapes {
                            let mut shapes = Vec::new();
                            walk(&entry.shape, &mut shapes);
                            for shape in shapes {
                                if shape.texture_id() == id {
                                    raster_count += 1;
                                    assert_eq!(entry.clip_rect, g.clip);
                                    match shape {
                                        Shape::Rect(rect) if !thin => {
                                            assert_eq!(rect.rect, canvas);
                                            assert_eq!(rect.brush.as_ref().unwrap().uv, uv);
                                            assert_eq!(rect.round_to_pixels, Some(false));
                                        }
                                        Shape::Mesh(mesh) if thin => {
                                            assert_eq!(mesh.vertices.len(), 4);
                                            assert_eq!(mesh.calc_bounds(), canvas);
                                        }
                                        _ => panic!("expected an unsnapped brush or a thin exact quad"),
                                    }
                                } else if let Shape::Rect(rect) = shape
                                    && shape.texture_id() == TextureId::default()
                                    && Some(rect.rect) == guide
                                    && entry.clip_rect == g.clip
                                {
                                    guide_found = true;
                                }
                            }
                        }
                        assert_eq!(raster_count, 1);
                        assert_eq!(guide_found, guide.is_some());
                        // Derive both extents from the available image area. Reversing
                        // the scale from a rounded subpixel height magnifies its
                        // coordinate error by 1080 for a 1080 x 1 source.
                        let design_scale = (f64::from(g.image.width()) / f64::from(w))
                            .min(f64::from(g.image.height()) / f64::from(h));
                        let width = design_scale * f64::from(w);
                        let height = design_scale * f64::from(h);
                        assert!((f64::from(canvas.width()) - width).abs() < 0.002);
                        assert!((f64::from(canvas.height()) - height).abs() < 0.002);
                        if thin {
                            let center = g.image.center();
                            let edge = |c: f32, offset: f64| (f64::from(c) + offset) as f32;
                            assert_eq!(canvas.min, pos2(edge(center.x, -width / 2.0), edge(center.y, -height / 2.0)));
                            assert_eq!(canvas.max, pos2(edge(center.x, width / 2.0), edge(center.y, height / 2.0)));
                        }
                        // Every resulting vertex (including a rectangle's AA
                        // fringe) lies on the same inverse position→UV map.
                        let prims = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                        let mut rasters = prims.iter().filter_map(|prim| match &prim.primitive {
                            Primitive::Mesh(mesh) if mesh.texture_id == id => Some((prim.clip_rect,mesh)),
                            _ => None,
                        });
                        let (actual_clip, mesh) = rasters.next().expect("textured primitive survives tessellation");
                        assert!(rasters.next().is_none());
                        assert_eq!(actual_clip, g.clip);
                        assert!(!mesh.indices.is_empty());
                        for v in &mesh.vertices {
                            let tx = (v.pos.x-canvas.left()) / canvas.width();
                            let ty = (v.pos.y-canvas.top()) / canvas.height();
                            assert!((v.uv.x-tx).abs()<0.001 && (v.uv.y-ty).abs()<0.001);
                            if thin {
                                assert!([0.0,1.0].contains(&v.uv.x) && [0.0,1.0].contains(&v.uv.y));
                                assert!(canvas.contains(v.pos));
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn w53_crop_hit_targets_meet_44pt_without_overlap_across_scales_and_small_viewports() {
        assert_ne!(button_id(7, 2, "reset"), button_id(7, 2, "cancel"));
        assert_ne!(button_id(7, 2, "reset"), button_id(7, 2, "positive"));
        assert_ne!(button_id(7, 2, "reset"), button_id(7, 4, "adjust"));
        let scales = [1.0_f32, 1.25, 1.42, 1.50, 450.0 / 470.0, (640.0_f32 / 765.0).min(400.0 / 470.0)];
        for scale in scales {
            let card = Rect::from_center_size(pos2(800.0, 540.0), vec2(745.0, 450.0) * scale);
            let mut g_edit = geometry(card, card, scale, true);
            let reset = g_edit.edit_reset(scale);
            let footer_edit = [g_edit.cancel, reset, g_edit.yes];
            for (idx, rect) in footer_edit.iter().enumerate() {
                assert!(g_edit.clip.contains_rect(*rect));
                assert!(rect.width() >= paint::MIN_HIT_TARGET_PX && rect.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(!rect.intersects(g_edit.image) && !rect.intersects(g_edit.controls));
                assert!(!footer_edit[..idx].iter().any(|other| rect.intersects(*other)));
            }
            let nudges: Vec<_> = [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom]
                .into_iter().flat_map(|edge| [g_edit.nudge_button(scale, edge, 0), g_edit.nudge_button(scale, edge, 1)])
                .collect();
            for (idx, rect) in nudges.iter().enumerate() {
                assert!(g_edit.clip.contains_rect(*rect));
                assert!(rect.width() >= paint::MIN_HIT_TARGET_PX && rect.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(!rect.intersects(g_edit.image));
                assert!(!footer_edit.iter().any(|f| rect.intersects(*f)));
                assert!(!nudges[..idx].iter().any(|other| rect.intersects(*other)));
            }

            let mut g_review = geometry(card, card, scale, false);
            let adjust = g_review.review_adjust(scale);
            let footer_review = [g_review.cancel, adjust, g_review.yes];
            for (idx, rect) in footer_review.iter().enumerate() {
                assert!(g_review.clip.contains_rect(*rect));
                assert!(rect.width() >= paint::MIN_HIT_TARGET_PX && rect.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(!rect.intersects(g_review.image));
                assert!(!footer_review[..idx].iter().any(|other| rect.intersects(*other)));
            }

            for size in [(1, 8192), (8192, 1), (2, 4096), (3840, 2160), (1, 1080)] {
                let img = fit_pixels(g_edit.image, size).unwrap();
                assert!(g_edit.clip.contains_rect(img));
                if let Some(guide) = image_guide_rect(img, g_edit.clip) {
                    assert!(g_edit.clip.contains_rect(guide) && guide.contains_rect(img));
                    assert!(guide.width() >= MIN_GUIDE_PX && guide.height() >= MIN_GUIDE_PX);
                    assert!(footer_edit.iter().all(|button| !guide.intersects(*button)));
                }
            }
        }
    }
}
