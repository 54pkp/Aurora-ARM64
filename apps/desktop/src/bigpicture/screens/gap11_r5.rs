//! Reference layout for the per-game R5 key family and timing editor.
//! All geometry is procedural. Keyboard keycaps are preview-only; the SDL R5 writer accepts pad outputs.
use super::{R5Button, R5Edit, R5Page, R5Press, R5Program, r5_press_label};
use crate::bigpicture::{
    focus::{Focus, Place},
    paint,
};
use i18n::t;
use egui::{Align2, Color32, Id, Painter, Rect, Sense, Stroke, Ui, pos2, vec2};
use ui::widgets as w;

#[path = "gap11_timing.rs"]
mod model;
use model::{Gate, KEY_ROWS, Span};

const CARD: Color32 = Color32::from_rgb(35, 38, 46);
const CAP: Color32 = Color32::from_rgb(58, 65, 77);
const DIM: Color32 = Color32::from_rgb(178, 184, 193);
const BLUE: Color32 = Color32::from_rgb(151, 212, 255);
const VIOLET: Color32 = Color32::from_rgb(204, 179, 251);

#[derive(Clone, Copy)]
pub(super) struct Demo {
    pub keys: bool,
    pub selected: Option<(usize, usize)>,
    pub hold: u16,
}
impl Default for Demo {
    fn default() -> Self {
        Self {
            keys: false,
            selected: None,
            hold: 200,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Back,
    Key(usize, usize),
    Hold(u16),
    Edit(R5Edit),
    Open(R5Page),
}
pub(super) struct Sheet {
    pub bottom: f32,
    pub action: Option<Action>,
}

// One result belongs to this sheet pass. Returning (including Escape) wins
// over a coincident pointer release or focus activation; later painted rows
// cannot replace an already selected action with another edit.
fn record_action(action: &mut Option<Action>, next: Action) {
    let priority = |action: Action| match action {
        Action::Back => 3,
        Action::Open(_) => 2,
        Action::Hold(_) | Action::Key(..) => 1,
        Action::Edit(_) => 0,
    };
    if action.is_none_or(|current| priority(next) > priority(current)) {
        *action = Some(next);
    }
}

fn initial_action(ui: &Ui) -> Option<Action> {
    ui.input(|i| i.key_pressed(egui::Key::Escape)).then_some(Action::Back)
}

#[derive(Clone, Copy, PartialEq)]
struct TimingWitness {
    program: R5Program,
    hold: u16,
    area: Rect,
    hit: Rect,
    track: Rect,
    value: u16,
}

#[derive(Clone, Copy)]
struct PendingGesture {
    witness: TimingWitness,
    last_frame: u64,
    start_x: f32,
}

#[derive(Clone, Copy, Default)]
struct GestureLedger {
    pending: Option<PendingGesture>,
    last_press: Option<u64>,
    last_finish: Option<u64>,
}

impl GestureLedger {
    fn observe(&mut self, witness: TimingWitness, frame: u64, fresh: bool, active: bool,
        finished: bool, valid: bool, start_x: f32) -> Option<f32> {
        let new_press = fresh && self.last_press != Some(frame);
        if fresh { self.last_press = Some(frame); }
        if !valid || self.pending.is_some_and(|p| p.witness != witness
            || !frame.checked_sub(p.last_frame).is_some_and(|gap| gap <= 1)) {
            self.pending = None;
        }
        if !valid { return None; }
        if new_press && (active || finished) && start_x.is_finite() {
            self.pending = Some(PendingGesture { witness, last_frame: frame, start_x });
        }
        if finished {
            let origin = self.pending.take().filter(|_| self.last_finish != Some(frame)).map(|p| p.start_x);
            self.last_finish = Some(frame);
            return origin;
        }
        if active {
            if let Some(p) = &mut self.pending { p.last_frame = frame; }
        } else {
            self.pending = None;
        }
        None
    }
}

// The parent ID already contains owner, app, visit and view epoch. Bind
// the local pointer sequence additionally to the exact reviewed program,
// simulated hold and painted/hit geometry. No drag imports a replacement
// layout's timing; leaving a rail, cancellation or a missed frame retires it.
fn gesture_finished(ui: &Ui, id: Id, resp: &egui::Response, witness: TimingWitness,
    pointer_inside: bool, first: bool) -> Option<f32> {
    let ctx = ui.ctx();
    let frame = ctx.cumulative_frame_nr();
    let (fresh, released, cancelled, start_x) = ui.input(|i| (
        i.pointer.button_pressed(egui::PointerButton::Primary),
        i.pointer.button_released(egui::PointerButton::Primary),
        i.key_pressed(egui::Key::Escape) || i.events.iter().any(|e| matches!(e,
            egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }
            | egui::Event::WindowFocused(false))),
        i.pointer.press_origin().or_else(|| i.pointer.interact_pos()).map_or(f32::NAN, |p| p.x),
    ));
    let active = resp.is_pointer_button_down_on() || resp.dragged();
    // PointerGone may follow a legitimate touch-up in the same frame;
    // require the real release edge, not a response stopped by cancellation.
    let finished = released && (resp.clicked() || resp.drag_stopped());
    let valid = ui.is_enabled() && !first && !cancelled && pointer_inside;
    ctx.data_mut(|d| {
        let key = id.with("timing-gesture-receipt");
        let mut ledger = d.get_temp::<GestureLedger>(key).unwrap_or_default();
        let accepted = ledger.observe(witness, frame, fresh, active, finished, valid, start_x);
        d.insert_temp(key, ledger);
        accepted
    })
}

fn line(p: &Painter, r: Rect, txt: &str, size: f32, ink: Color32) {
    paint::line(
        p,
        r.left_center(),
        Align2::LEFT_CENTER,
        txt,
        w::font(size),
        ink,
        r.width().max(1.),
    );
}
fn part(area: Rect, y: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), h))
}
fn button(ui: &Ui, focus: &mut Focus, id: Id, r: Rect, text: &str, u: f32, chosen: bool) -> bool {
    let hit = focus.item(ui, id, r, ui.clip_rect(), Place::Page);
    let p = ui.painter_at(r);
    let (bg, fg) = if hit.focused {
        (Color32::WHITE, Color32::from_rgb(16, 22, 28))
    } else if chosen {
        (Color32::from_rgb(57, 83, 106), Color32::WHITE)
    } else {
        (CAP, Color32::WHITE)
    };
    p.rect_filled(r, paint::radius(4. * u), bg);
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        text,
        w::font_medium(25. * u),
        fg,
    );
    if hit.focused {
        focus.hide_ring();
    }
    hit.activated
}

pub(super) fn keyboard(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    area: Rect,
    u: f32,
    demo: Demo,
    first: bool,
) -> Sheet {
    let center = area.center().x;
    let mut y = area.top();
    let mut action = initial_action(ui);
    let tab = Rect::from_min_size(pos2(center - 202. * u, y), vec2(180. * u, 62. * u));
    if button(
        ui,
        focus,
        id.with("pad"),
        tab,
        t!("Gamepad"),
        u,
        false,
    ) {
        record_action(&mut action, Action::Back);
    }
    let right = tab.translate(vec2(195. * u, 0.));
    ui.painter()
        .rect_filled(right, paint::radius(30. * u), CARD);
    ui.painter().text(
        right.center(),
        Align2::CENTER_CENTER,
        t!("Keyboard preview"),
        w::font_medium(24. * u),
        Color32::WHITE,
    );
    y += 88. * u;
    ui.painter().text(
        pos2(center, y),
        Align2::CENTER_CENTER,
        t!("Preview a keyboard command for R5"),
        w::font_medium(32. * u),
        Color32::WHITE,
    );
    y += 50. * u;
    let width = area.width().min(1500. * u);
    let left = center - width / 2.;
    let initial = demo.selected.unwrap_or((0, 0));
    if first {
        focus.current = Some(id.with(initial));
    }
    for (row, keys) in KEY_ROWS.iter().enumerate() {
        for (col, key) in keys.iter().enumerate() {
            let (x0, x1) = model::key_space(row, col).expect("listed row and column");
            let r = Rect::from_min_max(
                pos2(left + width * x0 + 3. * u, y + 3. * u),
                pos2(left + width * x1 - 3. * u, y + 96. * u),
            );
            let name = if *key == "Space" {
                t!("Space")
            } else {
                key
            };
            if button(
                ui,
                focus,
                id.with((row, col)),
                r,
                name,
                u,
                demo.selected == Some((row, col)),
            ) {
                record_action(&mut action, Action::Key(row, col));
            }
        }
        y += 99. * u;
    }
    let selected = demo
        .selected
        .and_then(|(r, c)| KEY_ROWS.get(r)?.get(c))
        .map(|s| s.replace('\n', " / "));
    let info = match selected {
        Some(k) => format!(
            "{}: {k} · {}",
            t!("Preview"),
            t!("Not bound or sent")
        ),
        None => t!("Preview only. R5 currently sends gamepad commands, not keyboard output.")
        .to_owned(),
    };
    line(
        ui.painter(),
        part(area, y + 8. * u, 52. * u),
        &info,
        24. * u,
        DIM,
    );
    if matches!(action, Some(Action::Back)) { ui.ctx().stop_dragging(); }
    Sheet {
        bottom: y + 72. * u,
        action,
    }
}

/// The rail accepts a click or a finished drag; pad/keyboard use the two focusable step buttons.
/// Dragging past the row cancels. Moving focus or merely painting never requests a write.
#[allow(clippy::too_many_arguments)]
fn slider(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    r: Rect,
    label: &str,
    value: u16,
    min: u16,
    max: u16,
    u: f32,
    program: R5Program,
    hold: u16,
    first: bool,
) -> Option<u16> {
    let p = ui.painter_at(r);
    p.rect_filled(r, paint::radius(4. * u), CARD);
    let inner = r.shrink(7. * u);
    let bw = 50. * u;
    let right = Rect::from_min_size(
        pos2(inner.right() - bw, inner.top()),
        vec2(bw, inner.height()),
    );
    let left = Rect::from_min_size(
        pos2(inner.left() + inner.width() * 0.43, inner.top()),
        vec2(bw, inner.height()),
    );
    let rail = Rect::from_min_max(
        pos2(left.right() + 7. * u, inner.top()),
        pos2(right.left() - 7. * u, inner.bottom()),
    );
    let track = rail.shrink2(vec2(12. * u, 0.));
    let y = track.center().y;
    let bounds = ui.clip_rect().intersect(rail);
    let resp = bounds
        .is_positive()
        .then(|| ui.interact(bounds, id.with("rail"), Sense::click_and_drag()));
    let ptr = resp
        .as_ref()
        .and_then(|r| r.interact_pointer_pos())
        .filter(|p| bounds.contains(*p));
    let candidate =
        ptr.map(|pt| model::pick_ms((pt.x - track.left()) / track.width().max(1.), min, max));
    let finished = resp.as_ref().is_some_and(|resp| gesture_finished(
        ui, id.with("rail"), resp,
        TimingWitness { program, hold, area: r, hit: bounds, track, value },
        ptr.is_some(), first,
    ).is_some());
    let dragging = resp.as_ref().is_some_and(|r| r.dragged());
    let shown = if dragging {
        candidate.unwrap_or(value)
    } else {
        value
    };
    let x = egui::lerp(
        track.left()..=track.right(),
        f32::from(shown.saturating_sub(min)) / f32::from(max - min),
    );
    p.line_segment(
        [pos2(track.left(), y), pos2(track.right(), y)],
        Stroke::new(8. * u, CAP),
    );
    p.line_segment(
        [pos2(track.left(), y), pos2(x, y)],
        Stroke::new(8. * u, BLUE),
    );
    p.circle_filled(pos2(x, y), 11. * u, Color32::WHITE);
    let text = Rect::from_min_max(
        inner.min + vec2(10. * u, 0.),
        pos2(left.left() - 6. * u, inner.bottom()),
    );
    line(
        &p,
        text,
        &format!("{label}  {shown} ms"),
        23. * u,
        Color32::WHITE,
    );
    let minus = button(ui, focus, id.with("minus"), left, "−", u, false);
    let plus = button(ui, focus, id.with("plus"), right, "+", u, false);
    let picked = if minus {
        Some(value.saturating_sub(50).max(min))
    } else if plus {
        Some(value.saturating_add(50).min(max))
    } else if finished {
        candidate
    } else {
        None
    };
    picked.filter(|v| *v != value)
}

fn chart(ui: &Ui, id: Id, area: Rect, u: f32, p: R5Program, hold: u16, first: bool) -> Option<R5Edit> {
    let mut edit = None;
    let painter = ui.painter_at(area);
    let names = [p.main, p.sub];
    let gate = match p.press {
        R5Press::Start => Gate::Start,
        R5Press::Release => Gate::Release,
        R5Press::Long => Gate::Long,
        _ => Gate::Held,
    };
    let (spans, end) = model::preview(
        gate,
        hold,
        [
            (
                p.main != R5Button::Unbound,
                p.main_delay_ms,
                p.main_duration_ms,
            ),
            (p.sub != R5Button::Unbound, p.delay_ms, p.duration_ms),
        ],
    );
    let left = area.left() + 218. * u;
    let right = area.right() - 8. * u;
    let x = |t: u16| egui::lerp(left..=right, f32::from(t) / f32::from(end));
    let top = area.top() + 48. * u;
    let bounds = Rect::from_min_max(pos2(left, top), pos2(right, area.bottom() - 8. * u));
    painter.rect_filled(
        Rect::from_min_max(bounds.min, pos2(x(hold), bounds.bottom())),
        0,
        Color32::from_rgb(25, 30, 37),
    );
    painter.text(
        pos2(left, top - 5. * u),
        Align2::LEFT_BOTTOM,
        t!("Down"),
        w::font(21. * u),
        DIM,
    );
    let up_align = if x(hold) > right - 120. * u {
        Align2::RIGHT_BOTTOM
    } else {
        Align2::LEFT_BOTTOM
    };
    painter.text(
        pos2(x(hold), top - 5. * u),
        up_align,
        t!("Release"),
        w::font(21. * u),
        DIM,
    );
    painter.text(
        pos2(right, area.top()),
        Align2::RIGHT_TOP,
        format!("{end} ms"),
        w::font(19. * u),
        DIM,
    );
    for (i, name) in names.iter().enumerate() {
        let y = top + (36. + 65. * i as f32) * u;
        let tag = if i == 0 {
            t!("Main")
        } else {
            t!("Sub")
        };
        let caption = if *name == R5Button::Unbound {
            t!("Unbound")
        } else {
            name.label()
        };
        line(
            &painter,
            Rect::from_min_max(
                pos2(area.left(), y - 22. * u),
                pos2(left - 8. * u, y + 22. * u),
            ),
            &format!("{tag} · {caption}"),
            22. * u,
            DIM,
        );
        painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(17. * u, CARD));
        let ink = if i == 0 { BLUE } else { VIOLET };
        match spans[i] {
            Some(Span::Bar(a, b)) => {
                painter.rect_filled(
                    Rect::from_min_max(pos2(x(a), y - 9. * u), pos2(x(b), y + 9. * u)),
                    1,
                    ink,
                );
            }
            Some(Span::Pulse(a)) => {
                painter.circle_filled(pos2(x(a), y), 9. * u, ink);
            }
            None => {}
        }
        // Vertically split hit boxes keep coincident head/tail handles independent.
        if let Some(span) = spans[i] {
            let (start, tail) = match span {
                Span::Bar(a, b) => (a, Some(b)),
                Span::Pulse(a) => (a, None),
            };
            for (is_tail, t) in [(false, Some(start)), (true, tail)] {
                let Some(t) = t else { continue };
                let cy = y + if is_tail { 12. * u } else { -12. * u };
                let point = pos2(x(t), cy);
                painter.circle_stroke(point, 6. * u, Stroke::new(2. * u, ink));
                let hit =
                    Rect::from_center_size(point, vec2(33. * u, 22. * u)).intersect(ui.clip_rect());
                if !hit.is_positive() {
                    continue;
                }
                let handle_id = id.with((i, is_tail));
                let resp = ui.interact(hit, handle_id, Sense::drag());
                let pointer = resp.interact_pointer_pos()
                    .filter(|pos| area.intersect(ui.clip_rect()).contains(*pos));
                let finished_origin = gesture_finished(ui, handle_id, &resp,
                    TimingWitness { program: p, hold, area, hit, track: bounds, value: t },
                    pointer.is_some(), first);
                let Some(pointer) = pointer else { continue; };
                let start_x = finished_origin.or_else(|| ui.input(|i| i.pointer.press_origin()).map(|p| p.x))
                    .unwrap_or(pointer.x);
                // Drag relative to the actual contact, not the center of the
                // wider handle hit box. A vertical off-center drag is inert.
                let absolute = model::drag_absolute(t, pointer.x - start_x, right - left, end);
                let delay = if i == 0 { p.main_delay_ms } else { p.delay_ms };
                let value = model::handle_ms(gate, hold, delay, absolute, is_tail, i == 1);
                if resp.dragged() {
                    painter.circle_filled(pos2(x(absolute), cy), 7. * u, Color32::WHITE);
                    painter.text(
                        pos2(x(absolute), cy - 9. * u),
                        Align2::CENTER_BOTTOM,
                        format!("{value} ms"),
                        w::font(19. * u),
                        Color32::WHITE,
                    );
                }
                if finished_origin.is_some() && resp.drag_stopped() && edit.is_none() {
                    let old = if !is_tail {
                        delay
                    } else if i == 0 {
                        p.main_duration_ms
                    } else {
                        p.duration_ms
                    };
                    if let Some(changed) = model::moved_handle_ms(
                        gate, hold, delay, old, t, absolute, is_tail, i == 1,
                    ) {
                        let d = i32::from(changed) - i32::from(old);
                        edit = Some(match (i, is_tail) {
                            (0, false) => R5Edit::MainDelay(d),
                            (0, true) => R5Edit::MainDuration(d),
                            (_, false) => R5Edit::Delay(d),
                            (_, true) => R5Edit::Duration(d),
                        });
                    }
                }
            }
        }
    }
    for t in [0, hold] {
        painter.line_segment(
            [pos2(x(t), top), pos2(x(t), bounds.bottom())],
            Stroke::new(2. * u, DIM),
        );
    }
    edit
}

pub(super) fn timeline(
    ui: &Ui,
    focus: &mut Focus,
    id: Id,
    area: Rect,
    u: f32,
    demo: Demo,
    p: R5Program,
    failed: bool,
    first: bool,
) -> Sheet {
    let p = p.bounded();
    let mut y = area.top();
    let mut action = initial_action(ui);
    let back = Rect::from_min_size(pos2(area.right() - 150. * u, y), vec2(150. * u, 65. * u));
    if first {
        focus.current = Some(id.with("back"));
    }
    if button(
        ui,
        focus,
        id.with("back"),
        back,
        t!("Back"),
        u,
        false,
    ) {
        record_action(&mut action, Action::Back);
    }
    line(
        ui.painter(),
        part(area, y, 70. * u),
        t!("Multi-binding timing"),
        41. * u,
        Color32::WHITE,
    );
    y += 85. * u;
    let count = [p.main, p.sub]
        .into_iter()
        .filter(|b| *b != R5Button::Unbound)
        .count();
    let description = match count {
        0 => t!("No bound commands. Select a primary or subcommand below."),
        1 => t!("One command is bound. Its delay and duration are shown below."),
        _ => t!("Two commands share the same press. Each lane uses its own timing."),
    };
    line(
        ui.painter(),
        part(area, y, 47. * u),
        description,
        25. * u,
        Color32::WHITE,
    );
    y += 76. * u;
    line(
        ui.painter(),
        part(area, y, 48. * u),
        t!("Timeline"),
        31. * u,
        Color32::WHITE,
    );
    y += 52. * u;
    let hint = match p.press {
        R5Press::Double => t!("Preview starts at the second press of a valid double press."),
        R5Press::ChordLb => t!("Preview assumes LB is already held."),
        R5Press::Long => t!("Long press activates after 500 ms. Releasing first cancels it."),
        R5Press::Release => t!("Release commands start at release, not at initial press."),
        _ => t!("Each lane shows the actual command window in milliseconds."),
    };
    let hint = if p.press == R5Press::Double {
        format!("{hint} · ≤ {} ms", model::DOUBLE_WINDOW_MS)
    } else { hint.to_owned() };
    line(ui.painter(), part(area, y, 40. * u), &hint, 23. * u, DIM);
    y += 44. * u;
    if let Some(edit) = chart(
        ui,
        id.with("chart"),
        part(area, y, 193. * u),
        u,
        p,
        demo.hold,
        first,
    ) {
        record_action(&mut action, Action::Edit(edit));
    }
    y += 202. * u;
    if let Some(v) = slider(
        ui,
        focus,
        id.with("hold"),
        part(area, y, 76. * u),
        t!("Simulated hold"),
        demo.hold,
        50,
        2000,
        u,
        p,
        demo.hold,
        first,
    ) {
        record_action(&mut action, Action::Hold(v));
    }
    y += 91. * u;
    let open = Rect::from_min_size(pos2(area.right() - 370. * u, y), vec2(370. * u, 60. * u));
    if button(
        ui,
        focus,
        id.with("press"),
        open,
        r5_press_label(p.press),
        u,
        false,
    ) {
        record_action(&mut action, Action::Open(R5Page::Trigger));
    }
    line(
        ui.painter(),
        part(area, y, 60. * u),
        t!("Commands"),
        30. * u,
        Color32::WHITE,
    );
    y += 70. * u;
    for (i, (name, start, duration)) in [
        (p.main, p.main_delay_ms, p.main_duration_ms),
        (p.sub, p.delay_ms, p.duration_ms),
    ]
    .into_iter()
    .enumerate()
    {
        let row = part(area, y, 85. * u);
        let gap = 9. * u;
        let label =
            Rect::from_min_max(row.min, pos2(row.left() + row.width() * 0.18, row.bottom()));
        let kind = if i == 0 {
            t!("Main")
        } else {
            t!("Sub")
        };
        let name = if name == R5Button::Unbound {
            t!("Unbound")
        } else {
            name.label()
        };
        if button(
            ui,
            focus,
            id.with(("command", i)),
            label,
            &format!("{kind}: {name}"),
            u,
            false,
        ) {
            record_action(&mut action, Action::Open(if i == 0 {
                R5Page::Main
            } else {
                R5Page::Sub
            }));
        }
        let middle = (label.right() + row.right()) * 0.5;
        let a = Rect::from_min_max(
            pos2(label.right() + gap, y),
            pos2(middle - gap / 2., row.bottom()),
        );
        let b = Rect::from_min_max(pos2(middle + gap / 2., y), row.max);
        if let Some(n) = slider(
            ui,
            focus,
            id.with(("start", i)),
            a,
            t!("Delay"),
            start,
            0,
            R5Program::MAX_MS,
            u,
            p,
            demo.hold,
            first,
        ) {
            let d = i32::from(n) - i32::from(start);
            record_action(&mut action, Action::Edit(if i == 0 {
                R5Edit::MainDelay(d)
            } else {
                R5Edit::Delay(d)
            }));
        }
        if let Some(n) = slider(
            ui,
            focus,
            id.with(("length", i)),
            b,
            t!("Duration"),
            duration,
            if i == 0 { 0 } else { 50 },
            R5Program::MAX_MS,
            u,
            p,
            demo.hold,
            first,
        ) {
            let d = i32::from(n) - i32::from(duration);
            record_action(&mut action, Action::Edit(if i == 0 {
                R5Edit::MainDuration(d)
            } else {
                R5Edit::Duration(d)
            }));
        }
        y += 97. * u;
    }
    let footer = if failed {
        t!("Not saved; reopen to review the current binding.")
    } else {
        t!("Primary duration 0 follows the activator. Simulated hold never changes a binding.")
    };
    line(
        ui.painter(),
        part(area, y, 48. * u),
        footer,
        23. * u,
        if failed { Color32::LIGHT_RED } else { DIM },
    );
    if matches!(action, Some(Action::Back)) { ui.ctx().stop_dragging(); }
    Sheet {
        bottom: y + 62. * u,
        action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_gap11_one_action_back_wins_over_same_pass_timing_and_navigation() {
        let mut action = None;
        record_action(&mut action, Action::Edit(R5Edit::MainDelay(50)));
        record_action(&mut action, Action::Hold(350));
        assert!(matches!(action, Some(Action::Hold(350))), "local preview beats simultaneous write");
        record_action(&mut action, Action::Open(R5Page::Trigger));
        assert!(matches!(action, Some(Action::Open(R5Page::Trigger))));
        record_action(&mut action, Action::Back);
        record_action(&mut action, Action::Open(R5Page::Sub));
        record_action(&mut action, Action::Edit(R5Edit::Duration(50)));
        assert!(matches!(action, Some(Action::Back)));
    }

    #[test]
    fn w52_gap11_gesture_retires_changed_program_geometry_cancel_and_duplicate_finish() {
        let rect = Rect::from_min_size(pos2(20., 30.), vec2(200., 50.));
        let p = R5Program { main: R5Button::A, sub: R5Button::B, ..Default::default() };
        let witness = TimingWitness { program: p, hold: 200, area: rect, hit: rect, track: rect, value: 0 };
        let changed = TimingWitness { program: R5Program { sub: R5Button::X, ..p }, ..witness };
        let shifted = TimingWitness { hit: rect.translate(vec2(1., 0.)), ..witness };
        let mut receipt = GestureLedger::default();
        assert!(receipt.observe(witness, 1, true, true, false, true, 42.).is_none());
        assert!(receipt.observe(changed, 2, false, true, false, true, 42.).is_none());
        assert!(receipt.observe(witness, 3, false, false, true, true, 42.).is_none(), "old program cannot revive");
        assert!(receipt.observe(witness, 4, true, true, false, true, 42.).is_none());
        assert!(receipt.observe(shifted, 5, false, false, true, true, 42.).is_none());
        assert!(receipt.observe(witness, 6, true, true, false, true, 42.).is_none());
        assert!(receipt.observe(witness, 7, false, true, false, false, 42.).is_none(), "cancel or leave");
        assert!(receipt.observe(witness, 8, false, false, true, true, 42.).is_none());
        assert!(receipt.observe(witness, 9, true, true, false, true, 42.).is_none());
        assert!(receipt.observe(witness, 11, false, false, true, true, 42.).is_none(), "not painted in intervening frame");
        assert!(receipt.observe(witness, 12, true, true, false, true, 42.).is_none());
        assert_eq!(receipt.observe(witness, 13, false, false, true, true, 42.), Some(42.));
        assert!(receipt.observe(witness, 13, false, false, true, true, 42.).is_none());
        assert_eq!(receipt.observe(witness, 14, true, false, true, true, 42.), Some(42.), "fresh same-frame tap");
        assert!(receipt.observe(witness, 14, true, false, true, true, 42.).is_none(), "discarded pass");
    }

    #[test]
    fn w52_gap11_escape_beats_existing_focus_activation_in_actual_timeline() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let id = Id::unique("w52-gap11-cancel-sheet");
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.,1080.));
        let program = R5Program { main: R5Button::A, sub: R5Button::B, ..Default::default() };
        let raw = egui::RawInput { screen_rect: Some(screen), events: vec![egui::Event::Key {
            key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
        }], ..Default::default() };
        let mut out = ctx.run_ui(raw, |ui| {
            focus.begin(ui, None, true);
            focus.current = Some(id.with(("start", 1usize)).with("plus"));
            assert!(matches!(timeline(ui, &mut focus, id, screen, 1., Demo::default(),
                program, false, false).action, Some(Action::Back)));
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_gap11_rail_release_requires_current_layout_and_fresh_press() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let id = Id::unique("w52-gap11-rail");
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1100., 240.));
        let row = Rect::from_min_size(pos2(20., 30.), vec2(900.,76.));
        let point = pos2(665., row.center().y);
        let program = R5Program { main: R5Button::A, sub: R5Button::B, ..Default::default() };
        let replacement = R5Program { sub: R5Button::Y, ..program };
        let edge = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let mut frame = |events: Vec<Event>, p, first| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    result = slider(ui, &mut focus, id, row, "Delay", 0, 0, 2000, 1.,
                        p, 200, first);
                });
            textures.finish(&mut out);
            result
        };
        assert_eq!(frame(vec![], program, false), None);
        assert_eq!(frame(vec![Event::PointerMoved(point), edge(true)], program, false), None);
        assert_eq!(frame(vec![edge(false)], replacement, false), None);
        assert_eq!(frame(vec![], replacement, false), None);
        assert_eq!(frame(vec![edge(true)], replacement, false), None);
        assert!(frame(vec![edge(false)], replacement, false).is_some_and(|ms| ms > 0 && ms < 2000));
    }

    #[test]
    fn w196_gap11_preview_slider_and_persistent_track_emit_distinct_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut focus = Focus::default();
        let id = Id::unique("gap11-timing-fixture");
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920., 1080.));
        let program = R5Program {
            main: R5Button::A,
            sub: R5Button::B,
            ..Default::default()
        };
        let mut run = |target: Id| {
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, true);
                    focus.current = Some(target);
                    action = timeline(
                        ui,
                        &mut focus,
                        id,
                        screen,
                        1.,
                        Demo::default(),
                        program,
                        false,
                        false,
                    )
                    .action;
                },
            );
            textures.finish(&mut out);
            action
        };
        assert!(matches!(
            run(id.with("hold").with("plus")),
            Some(Action::Hold(250))
        ));
        assert!(matches!(
            run(id.with(("start", 1usize)).with("plus")),
            Some(Action::Edit(R5Edit::Delay(50)))
        ));
        assert!(matches!(
            run(id.with(("length", 0usize)).with("plus")),
            Some(Action::Edit(R5Edit::MainDuration(50)))
        ));
        assert!(matches!(run(id.with("back")), Some(Action::Back)));
    }
    #[test]
    fn w196_gap11_keyboard_focus_and_selection_use_the_same_keycap() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920., 1080.));
        let mut focus = Focus::default();
        let id = Id::unique("gap11-fixture");
        let mut picked = None;
        for (first, go, key) in [(true, false, (0usize, 0usize)), (false, true, (5, 1))] {
            let mut frame_out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, go);
                    if !first {
                        focus.current = Some(id.with(key));
                    }
                    let out = keyboard(ui, &mut focus, id, screen, 1., Demo::default(), first);
                    if let Some(Action::Key(r, c)) = out.action {
                        picked = Some((r, c));
                    }
                },
            );
            textures.finish(&mut frame_out);
            assert_eq!(focus.current, Some(id.with(key)));
        }
        assert_eq!(picked, Some((5, 1)));
        assert_eq!(KEY_ROWS[5][1], "Win");
    }
}
