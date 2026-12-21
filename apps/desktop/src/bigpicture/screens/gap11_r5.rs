//! Reference layout for the per-game R5 key family and timing editor.
//! All geometry is procedural. Keyboard keycaps are preview-only; the SDL R5 writer accepts pad outputs.
use super::{R5Button, R5Edit, R5Page, R5Press, R5Program, r5_press_label, zh};
use crate::bigpicture::{
    focus::{Focus, Place},
    paint,
};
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
    let mut action = None;
    let tab = Rect::from_min_size(pos2(center - 202. * u, y), vec2(180. * u, 62. * u));
    if button(
        ui,
        focus,
        id.with("pad"),
        tab,
        zh("Gamepad", "手柄"),
        u,
        false,
    ) {
        action = Some(Action::Back);
    }
    let right = tab.translate(vec2(195. * u, 0.));
    ui.painter()
        .rect_filled(right, paint::radius(30. * u), CARD);
    ui.painter().text(
        right.center(),
        Align2::CENTER_CENTER,
        zh("Keyboard preview", "键盘预览"),
        w::font_medium(24. * u),
        Color32::WHITE,
    );
    y += 88. * u;
    ui.painter().text(
        pos2(center, y),
        Align2::CENTER_CENTER,
        zh("Preview a keyboard command for R5", "为 R5 预览键盘指令"),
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
                zh("Space", "空格键")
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
                action = Some(Action::Key(row, col));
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
            zh("Preview", "预览"),
            zh("Not bound or sent", "未绑定，也不发送按键")
        ),
        None => zh(
            "Preview only. R5 currently sends gamepad commands, not keyboard output.",
            "仅预览。R5 当前仅支持手柄指令，不会绑定或发送键盘按键。",
        )
        .to_owned(),
    };
    line(
        ui.painter(),
        part(area, y + 8. * u, 52. * u),
        &info,
        24. * u,
        DIM,
    );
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
    } else if resp
        .as_ref()
        .is_some_and(|r| r.clicked() || r.drag_stopped())
    {
        candidate
    } else {
        None
    };
    picked.filter(|v| *v != value)
}

fn chart(ui: &Ui, id: Id, area: Rect, u: f32, p: R5Program, hold: u16) -> Option<R5Edit> {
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
        zh("Down", "按下"),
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
        zh("Release", "松开"),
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
            zh("Main", "主")
        } else {
            zh("Sub", "子")
        };
        let caption = if *name == R5Button::Unbound {
            zh("Unbound", "未绑定")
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
                let resp = ui.interact(hit, id.with((i, is_tail)), Sense::drag());
                let Some(pointer) = resp
                    .interact_pointer_pos()
                    .filter(|pos| area.intersect(ui.clip_rect()).contains(*pos))
                else {
                    continue;
                };
                let absolute = (((pointer.x - left) / (right - left)).clamp(0., 1.)
                    * f32::from(end))
                .round() as u16;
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
                if resp.drag_stopped() {
                    let old = if !is_tail {
                        delay
                    } else if i == 0 {
                        p.main_duration_ms
                    } else {
                        p.duration_ms
                    };
                    let d = i32::from(value) - i32::from(old);
                    if d != 0 {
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
    let mut action = None;
    let back = Rect::from_min_size(pos2(area.right() - 150. * u, y), vec2(150. * u, 65. * u));
    if first {
        focus.current = Some(id.with("back"));
    }
    if button(
        ui,
        focus,
        id.with("back"),
        back,
        zh("Back", "返回"),
        u,
        false,
    ) {
        action = Some(Action::Back);
    }
    line(
        ui.painter(),
        part(area, y, 70. * u),
        zh("Multi-binding timing", "多重绑定时机"),
        41. * u,
        Color32::WHITE,
    );
    y += 85. * u;
    let count = [p.main, p.sub]
        .into_iter()
        .filter(|b| *b != R5Button::Unbound)
        .count();
    let description = match count {
        0 => zh(
            "No bound commands. Select a primary or subcommand below.",
            "尚未绑定指令。可在下方选择主指令或子指令。",
        ),
        1 => zh(
            "One command is bound. Its delay and duration are shown below.",
            "当前只绑定了一条指令。下方显示其延迟和持续时间。",
        ),
        _ => zh(
            "Two commands share the same press. Each lane uses its own timing.",
            "两条指令共享同一次按压，各自的时间在下方分轨显示。",
        ),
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
        zh("Timeline", "时间轴"),
        31. * u,
        Color32::WHITE,
    );
    y += 52. * u;
    let hint = match p.press {
        R5Press::Double => zh(
            "Preview starts at the second press of a valid double press.",
            "预览从有效双击的第二次按下开始。",
        ),
        R5Press::ChordLb => zh(
            "Preview assumes LB is already held.",
            "组合键预览假定 LB 已按住。",
        ),
        R5Press::Long => zh(
            "Long press activates after 500 ms. Releasing first cancels it.",
            "长按在 500 毫秒后触发；提前松开不触发。",
        ),
        R5Press::Release => zh(
            "Release commands start at release, not at initial press.",
            "释放指令从松开时起算，而非初次按下。",
        ),
        _ => zh(
            "Each lane shows the actual command window in milliseconds.",
            "每条横条显示对应指令的有效时间（毫秒）。",
        ),
    };
    line(ui.painter(), part(area, y, 40. * u), hint, 23. * u, DIM);
    y += 44. * u;
    if let Some(edit) = chart(
        ui,
        id.with("chart"),
        part(area, y, 193. * u),
        u,
        p,
        demo.hold,
    ) {
        action = Some(Action::Edit(edit));
    }
    y += 202. * u;
    if let Some(v) = slider(
        ui,
        focus,
        id.with("hold"),
        part(area, y, 76. * u),
        zh("Simulated hold", "模拟按压时长"),
        demo.hold,
        50,
        2000,
        u,
    ) {
        action = Some(Action::Hold(v));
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
        action = Some(Action::Open(R5Page::Trigger));
    }
    line(
        ui.painter(),
        part(area, y, 60. * u),
        zh("Commands", "指令"),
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
            zh("Main", "主指令")
        } else {
            zh("Sub", "子指令")
        };
        let name = if name == R5Button::Unbound {
            zh("Unbound", "未绑定")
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
            action = Some(Action::Open(if i == 0 {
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
            zh("Delay", "触发延迟"),
            start,
            0,
            R5Program::MAX_MS,
            u,
        ) {
            let d = i32::from(n) - i32::from(start);
            action = Some(Action::Edit(if i == 0 {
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
            zh("Duration", "持续时长"),
            duration,
            if i == 0 { 0 } else { 50 },
            R5Program::MAX_MS,
            u,
        ) {
            let d = i32::from(n) - i32::from(duration);
            action = Some(Action::Edit(if i == 0 {
                R5Edit::MainDuration(d)
            } else {
                R5Edit::Duration(d)
            }));
        }
        y += 97. * u;
    }
    let footer = if failed {
        zh(
            "Not saved; reopen to review the current binding.",
            "未保存。请重新查看当前绑定。",
        )
    } else {
        zh(
            "Primary duration 0 follows the activator. Simulated hold never changes a binding.",
            "主指令持续 0 表示沿用按压方式。模拟时长不会修改绑定。",
        )
    };
    line(
        ui.painter(),
        part(area, y, 48. * u),
        footer,
        23. * u,
        if failed { Color32::LIGHT_RED } else { DIM },
    );
    Sheet {
        bottom: y + 62. * u,
        action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap11_preview_slider_and_persistent_track_emit_distinct_actions() {
        let ctx = egui::Context::default();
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
            let _ = ctx.run_ui(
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
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920., 1080.));
        let mut focus = Focus::default();
        let id = Id::unique("gap11-fixture");
        let mut picked = None;
        for (first, go, key) in [(true, false, (0usize, 0usize)), (false, true, (5, 1))] {
            let _ = ctx.run_ui(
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
            assert_eq!(focus.current, Some(id.with(key)));
        }
        assert_eq!(picked, Some((5, 1)));
        assert_eq!(KEY_ROWS[5][1], "Win");
    }
}
