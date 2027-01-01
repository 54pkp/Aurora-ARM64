//! W196B gap9: a live per-game R5 command menu. W196 gap10 owns the press flyout;
//! no duplicate Trigger route, key injection, background capture, or shadow command store.
use super::{R5Button, R5Edit, R5Page, R5Program, RearKey, r5_press_label};
use crate::bigpicture::{
    focus::{Focus, Place},
    paint,
};
use egui::{Align2, Color32, Id, Rect, Sense, Ui, pos2, vec2};
use i18n::t;
use ui::widgets as w;

#[path = "controller_gap9_rules.rs"]
mod rules;
pub(super) use rules::sheet;
use rules::{Command, MENU, Sheet};

#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Idle,
    Back,
    Edit(usize, R5Edit),
}

/// A focused confirmation and a touch click can reach different rows in one
/// draw. Never let the last rendered command overwrite the first intent.
pub(super) enum FrameChoice<T> {
    Empty,
    One(T),
    Ambiguous,
}

impl<T> FrameChoice<T> {
    pub(super) fn offer(&mut self, choice: T) {
        *self = match self {
            Self::Empty => Self::One(choice),
            _ => Self::Ambiguous,
        };
    }

    pub(super) fn unique(self) -> Option<T> {
        match self {
            Self::One(choice) => Some(choice),
            _ => None,
        }
    }
}
fn action(i: usize, c: Command) -> Outcome {
    let edit = match c {
        Command::Press => R5Edit::Open(R5Page::Trigger),
        Command::Main => R5Edit::Open(R5Page::Main),
        Command::Sub => R5Edit::Open(R5Page::Sub),
        Command::Timing => R5Edit::Open(R5Page::Timing),
        Command::ClearMain => R5Edit::Main(R5Button::Unbound),
        Command::RestoreSimple => R5Edit::Restore,
        Command::Cancel => return Outcome::Back,
        Command::RenameUnavailable => return Outcome::Idle,
    };
    Outcome::Edit(i, edit)
}

fn copy(c: Command, p: R5Program) -> (&'static str, &'static str) {
    match c {
        Command::Press => (r5_press_label(p.press), "›"),
        Command::Main => (
            t!("Change command"),
            super::preset_action_label(p.main.label()),
        ),
        Command::RenameUnavailable => (
            t!("Rename command"),
            match t!("Unavailable|R5 command") {
                // Until the scoped entry lands, keep the previously displayed
                // global translation rather than regress this one row to English.
                "Unavailable" => t!("Unavailable"),
                localized => localized,
            },
        ),
        Command::ClearMain => (t!("Remove primary command"), ""),
        Command::RestoreSimple => (t!("Restore simple R5 mapping"), ""),
        Command::Sub => (
            t!("Add / edit subcommand"),
            super::preset_action_label(p.sub.label()),
        ),
        Command::Timing => (t!("Edit multi-binding timing"), "›"),
        Command::Cancel => (t!("Cancel"), ""),
    }
}

fn rect(s: Sheet, view: Rect) -> Rect {
    Rect::from_min_size(view.min + vec2(s.x, s.y), vec2(s.w, s.h))
}


/// Keep keyboard focus IDs stable when the menu repaints, but only apply a
/// mutating pointer release to the exact command state that owned its down.
#[derive(Clone, Copy, PartialEq)]
struct EditTarget {
    row: Rect,
    ppp: u32,
    rear: RearKey,
    program: R5Program,
    has_override: bool,
}

#[derive(Clone, Copy)]
struct EditContact {
    frame: u64,
    target: Option<EditTarget>,
    armed: bool,
    released: bool,
}

fn observed_edit_release(ui: &Ui, id: Id, target: Option<EditTarget>) -> Option<Rect> {
    use egui::{Event, PointerButton};

    let ctx = ui.ctx();
    let key = id.with(("r5-edit-contact", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let prior = ctx.data(|data| data.get_temp::<EditContact>(key));
    let mut next = EditContact { frame, target, armed: false, released: false };
    if let (Some(target), Some(prior)) = (target, prior)
        && prior.target == Some(target)
    {
        if prior.frame == frame {
            return prior.released.then_some(target.row);
        }
        if prior.frame.checked_add(1) == Some(frame) {
            let inside = |pos: egui::Pos2| target.row.contains(pos) && pos.y < target.row.bottom();
            next.armed = prior.armed;
            ui.input(|i| {
                for event in &i.raw.events {
                    match *event {
                        Event::PointerMoved(pos) if !inside(pos) => next.armed = false,
                        Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                            next.armed = inside(pos);
                            next.released = false;
                        }
                        Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                            next.released = next.armed && inside(pos);
                            next.armed = false;
                        }
                        // Focus owns projected cancellation and terminal-up validation.
                        _ => {}
                    }
                }
            });
        }
    }
    ctx.data_mut(|data| data.insert_temp(key, next));
    target.filter(|_| next.released).map(|target| target.row)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &Ui,
    focus: &mut Focus,
    view: Rect,
    sheet: Sheet,
    u: f32,
    key: Id,
    rear: RearKey,
    program: R5Program,
    effective_main: &str,
    has_override: bool,
    opener: usize,
    ready: bool,
    save_failed: bool,
) -> Outcome {
    let clip = ui.clip_rect().intersect(view);
    let card = rect(sheet, view);
    let p = ui.painter().with_clip_rect(clip);
    p.rect_filled(view, 0, Color32::from_black_alpha(225));
    p.rect_filled(card, 0, Color32::from_rgb(31, 33, 40));
    let available = |c: Command| c.enabled(program.main != R5Button::Unbound, has_override);
    let row_id = |i: usize| key.with(("r5-cmd", i));
    let previous_row = MENU
        .iter()
        .enumerate()
        .find(|(i, _)| focus.current == Some(row_id(*i)));
    if !previous_row.is_some_and(|(_, &c)| available(c)) {
        // The old row owned the confirmation in the preceding paint. Repair
        // focus without borrowing that confirmation for a different command.
        if previous_row.is_some() {
            focus.take_press();
        }
        let idx = MENU
            .get(opener)
            .filter(|&&c| available(c))
            .map_or(0, |_| opener);
        focus.current = Some(row_id(idx));
        focus.by_pointer = false;
    }

    let mut result = FrameChoice::Empty;
    let mut cancelled = false;
    for (i, c) in MENU.into_iter().enumerate() {
        let r = rect(sheet.row(i, u), view);
        let enabled = available(c);
        let id = row_id(i);
        let hit_clip = clip.intersect(card);
        let mutates = matches!(c, Command::ClearMain | Command::RestoreSimple);
        if mutates {
            let target = (enabled && ready && ui.is_enabled() && ui.is_visible()
                && r.is_positive() && hit_clip.contains_rect(r))
                .then_some(EditTarget {
                    row: r, ppp: ui.ctx().pixels_per_point().to_bits(), rear, program, has_override,
                });
            let released = observed_edit_release(ui, id, target);
            if enabled {
                focus.witness_next_pointer_click(id, released);
            }
        }
        let focused = if enabled {
            let hit = if mutates {
                focus.item_with_terminal_up(ui, id, r, hit_clip, Place::Page)
            } else {
                focus.item(ui, id, r, hit_clip, Place::Page)
            };
            if ready && hit.activated {
                match action(i, c) {
                    Outcome::Back => cancelled = true,
                    Outcome::Idle => {}
                    edit => result.offer(edit),
                }
            }
            if hit.focused {
                focus.hide_ring();
            }
            hit.focused
        } else {
            false
        }; // no fake keyboard / pointer / controller target
        let (label, value) = copy(c, program);
        let label = rear.localized(label);
        let value = match c { Command::Main => effective_main, _ => value };
        let bg = if focused {
            Color32::WHITE
        } else {
            Color32::from_rgb(35, 38, 46)
        };
        let ink = if focused {
            Color32::from_rgb(14, 20, 27)
        } else if enabled {
            Color32::from_rgb(226, 228, 232)
        } else {
            Color32::from_rgb(153, 158, 169)
        };
        let pr = p.with_clip_rect(r.intersect(clip));
        pr.rect_filled(r, 0, bg);
        let pad = 28.0 * u;
        let detail = if value.is_empty() {
            0.0
        } else {
            (paint::text_width(&pr, value, w::font(24.0 * u)) + 14.0 * u).min(r.width() * 0.35)
        };
        paint::line(
            &pr,
            pos2(r.left() + pad, r.center().y),
            Align2::LEFT_CENTER,
            label.as_ref(),
            w::font_medium(30.0 * u),
            ink,
            (r.width() - 2.0 * pad - detail).max(1.0),
        );
        if !value.is_empty() {
            paint::line(
                &pr,
                pos2(r.right() - pad, r.center().y),
                Align2::RIGHT_CENTER,
                value,
                w::font(24.0 * u),
                ink,
                detail,
            );
        }
    }
    if save_failed {
        paint::line(
            &p,
            pos2(card.center().x, card.top() - 4.0 * u),
            Align2::CENTER_BOTTOM,
            t!("Could not save; previous binding unchanged."),
            w::font(23.0 * u),
            Color32::WHITE,
            (view.width() - 24.0 * u).max(1.0),
        );
    }
    // Only the four strips are clickable: an inactive menu row or divider must not dismiss.
    let outside = [
        Rect::from_min_max(view.min, pos2(view.right(), card.top())),
        Rect::from_min_max(pos2(view.left(), card.bottom()), view.max),
        Rect::from_min_max(pos2(view.left(), card.top()), card.left_bottom()),
        Rect::from_min_max(card.right_top(), pos2(view.right(), card.bottom())),
    ];
    let mut dismissed = false;
    for (i, r) in outside.into_iter().enumerate() {
        let r = r.intersect(clip);
        if r.is_positive()
            && ui
                .interact(r, key.with(("r5-outside", i)), Sense::click())
                .clicked()
        {
            dismissed = true;
        }
    }
    if ready && (cancelled || dismissed || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
        Outcome::Back
    } else {
        result.unique().unwrap_or(Outcome::Idle)
    }
}

// Both layouts dispatch the same R5Edit and publish only after a successful write.
pub(super) fn apply(
    picker: &mut super::Picker,
    page: R5Page,
    program: R5Program,
    edit: R5Edit,
    write: impl FnOnce(Option<R5Program>) -> bool,
) {
    picker.r5_save_failed = false;
    if let R5Edit::Open(next) = edit {
        picker.switch(super::View::R5(next));
        return;
    }
    let restore = matches!(edit, R5Edit::Restore);
    let ok = if restore {
        write(None)
    } else {
        let mut next = program;
        edit.apply(&mut next);
        let next = next.bounded();
        // Selecting an existing value is navigation, not an override. Writing
        // Some(effective) for a legacy binding changes its persistence owner.
        next == program || write(Some(next))
    };
    picker.r5_save_failed = !ok;
    if ok && page != R5Page::Timing {
        // A direct Buttons binding never visits the gear menu. Nested picks
        // retain its own menu; a successful root action restores its opener.
        if (page == R5Page::Main || restore) && picker.finish_r5_editor_root(page) {
            return;
        }
        if picker.overview_r5 && (page == R5Page::Main || restore) && picker.overview_rear_root() == page {
            picker.back();
            return;
        }
        picker.switch(if restore {
            super::View::Browse
        } else {
            super::View::R5(R5Page::Menu)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::focus::Dir;

    #[test]
    fn m49x_covered_rear_menu_reopens_with_only_the_current_subcommand() {
        use egui::{Event, Modifiers, PointerButton};
        crate::builtin::with_language(i18n::Lang::French, || {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            let u = 1.42;
            let view = Rect::from_min_size(pos2(8., 80.), vec2(568. * u, 790. * u));
            let grid = sheet(view.width(), view.height(), u).unwrap();
            let key = Id::unique("m49x-rear-return");
            let clear_row = rect(grid.row(3, u), view);
            let sub_row = rect(grid.row(5, u), view);
            let point = clear_row.center();
            let button = |pressed| Event::PointerButton {
                pos: point, pressed, modifiers: Modifiers::NONE, button: PointerButton::Primary,
            };
            let before = R5Program {
                main: R5Button::B,
                sub: R5Button::X,
                press: super::super::R5Press::Long,
                ..Default::default()
            };
            let mut frame = |rear, program: R5Program, shown, ready, opener, confirm, events| {
                let mut outcome = Outcome::Idle;
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(view), events, ..Default::default() },
                    |ui| {
                        focus.begin(ui, None, confirm);
                        if shown {
                            outcome = show(
                                ui, &mut focus, view, grid, u, key, rear, program,
                                super::super::preset_action_label("Quick Access"),
                                true, opener, ready, false,
                            );
                        }
                    },
                );
                textures.finish(&mut output);
                (outcome, focus.current, output.shapes)
            };
            let row_id = |i: usize| Some(key.with(("r5-cmd", i)));
            assert_eq!(frame(RearKey::R5, before, true, true, 3, false, vec![]).1, row_id(3));
            assert!(matches!(frame(RearKey::R5, before, true, true, 3, false,
                vec![Event::PointerMoved(point), button(true)]).0, Outcome::Idle));
            // The controller overview covers the gear editor. Reopening the same
            // onscreen row cannot inherit a down from a different rear button.
            assert!(matches!(frame(RearKey::R5, before, false, false, 3, true, vec![]).0,
                Outcome::Idle));
            let (out, resumed, _) = frame(RearKey::L5, before, true, false, 3, true,
                vec![button(false)]);
            assert!(matches!(out, Outcome::Idle));
            assert_eq!(resumed, row_id(3));

            // Even a continuously painted, ready rebinding cannot transfer the
            // previous rear button's contact when logical geometry is unchanged.
            assert!(matches!(frame(RearKey::L5, before, true, true, 3, false, vec![]).0,
                Outcome::Idle));
            assert!(matches!(frame(RearKey::L5, before, true, true, 3, false, vec![button(true)]).0,
                Outcome::Idle));
            assert!(matches!(frame(RearKey::R5, before, true, true, 3, false, vec![button(false)]).0,
                Outcome::Idle), "a held L5 contact must not clear the R5 mapping");
            assert!(matches!(frame(RearKey::R5, before, true, true, 3, false, vec![button(true)]).0,
                Outcome::Idle));
            assert!(matches!(frame(RearKey::R5, before, true, true, 3, false, vec![button(false)]).0,
                Outcome::Edit(3, R5Edit::Main(R5Button::Unbound))), "a fresh R5 contact remains actionable");

            let esc = Event::Key { key: egui::Key::Escape, physical_key: None,
                pressed: true, repeat: false, modifiers: Modifiers::NONE };
            assert!(matches!(frame(RearKey::R5, before, true, true, 3, true, vec![esc]).0,
                Outcome::Back), "cancel beats the same-frame controller confirmation");

            let mut picker = super::super::Picker::default();
            picker.switch(super::super::View::R5(R5Page::Sub));
            let mut committed = before;
            apply(&mut picker, R5Page::Sub, committed, R5Edit::Sub(R5Button::Y), |candidate| {
                assert_eq!(candidate, Some(R5Program { sub: R5Button::Y, ..before }));
                false
            });
            assert!(picker.r5_save_failed);
            assert!(picker.view == super::super::View::R5(R5Page::Sub));
            apply(&mut picker, R5Page::Sub, committed, R5Edit::Sub(R5Button::Y), |candidate| {
                committed = candidate.unwrap();
                true
            });
            assert!(!picker.r5_save_failed);
            assert!(picker.view == super::super::View::R5(R5Page::Menu));
            assert_eq!(committed, R5Program { sub: R5Button::Y, ..before });

            let mut assert_copy = |program, expected: &'static str| {
                let (out, _, shapes) = frame(RearKey::R5, program, true, true, 5, false, vec![]);
                assert!(matches!(out, Outcome::Idle));
                let mut pair = shapes.iter().filter_map(|item| match &item.shape {
                    egui::Shape::Text(t) if item.clip_rect == sub_row => {
                        Some((&t.galley.job.text, t.galley.mesh_bounds.translate(t.pos.to_vec2())))
                    }
                    _ => None,
                });
                let (_, a) = pair.next().expect("localized subcommand label");
                let (text, b) = pair.next().expect("effective subcommand value");
                assert_eq!(text, expected);
                assert!(a.is_positive() && b.is_positive());
                assert!(sub_row.contains_rect(a) && sub_row.contains_rect(b));
                assert!(a.right() < b.left(), "subcommand label must not obscure its value");
            };
            assert_copy(before, super::super::preset_action_label(R5Button::X.label()));
            assert_copy(committed, super::super::preset_action_label(R5Button::Y.label()));
        });
    }



    #[test]
    fn m49g_rebuilt_clear_cannot_spend_a_held_contact() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut tex = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let view = Rect::from_min_size(pos2(0., 80.), vec2(1920., 920.));
        let grid = sheet(view.width(), view.height(), 1.).unwrap();
        let root = Id::unique("m49g-rebuild");
        let base = R5Program { main: R5Button::A, ..R5Program::default() };
        let replaced = R5Program { main: R5Button::B, ..base };
        let empty = R5Program { main: R5Button::Unbound, ..base };
        let mut frame = |program: R5Program, opener, dir, confirm, events| {
            let mut out = Outcome::Idle;
            let mut paint = ctx.run_ui(egui::RawInput {
                screen_rect: Some(view), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, confirm);
                out = show(ui, &mut focus, view, grid, 1., root, RearKey::R5, program,
                    program.main.label(), false, opener, true, false);
            });
            tex.finish(&mut paint);
            (out, focus.current)
        };
        let row = |i| Some(root.with(("r5-cmd", i)));
        let button = |pos, pressed| Event::PointerButton {
            pos, pressed, modifiers: Modifiers::NONE, button: PointerButton::Primary,
        };
        let pos = rect(grid.row(3, 1.), view).center();
        assert_eq!(frame(base, 3, None, false, vec![]).1, row(3usize));
        assert!(matches!(frame(base, 3, None, false,
            vec![Event::PointerMoved(pos), button(pos, true)]).0, Outcome::Idle));
        // Why the identity matters: the per-game binding can be refreshed while this same
        // sheet (and the stable keyboard-row ID) stays open and the pointer is still down.
        let (out, selected) = frame(replaced, 3, None, false, vec![button(pos, false)]);
        assert!(matches!(out, Outcome::Idle), "an old clear must not apply to the refreshed binding");
        assert_eq!(selected, row(3usize));
        assert!(matches!(frame(replaced, 3, None, false, vec![button(pos, true)]).0, Outcome::Idle));
        assert!(matches!(frame(replaced, 3, None, false, vec![button(pos, false)]).0,
            Outcome::Edit(3, R5Edit::Main(R5Button::Unbound))));
        // Disabled clearing repairs focus to a valid opener; Back dominates an edit intent.
        let (out, selected) = frame(empty, 5, None, true, vec![]);
        assert!(matches!(out, Outcome::Idle));
        assert_eq!(selected, row(5usize));
        let esc = Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert!(matches!(frame(empty, 5, None, true, vec![esc]).0, Outcome::Back));
    }



    #[test]
    fn m49g_command_copy_stays_in_separate_columns_across_locale_and_scale() {
        for locale in [i18n::Lang::Spanish, i18n::Lang::French, i18n::Lang::Russian] {
            crate::builtin::with_language(locale, || {
                for unit in [1.0, 1.42, 1.5] {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    let mut tex = crate::test_textures::FrameTextures::default();
                    let view = Rect::from_min_size(pos2(8., 40.), vec2(568. * unit, 790. * unit));
                    let grid = sheet(view.width(), view.height(), unit).unwrap();
                    let root = Id::unique("m49g-localized-columns");
                    let program = R5Program { press: super::super::R5Press::Long,
                        main: R5Button::Right, ..R5Program::default() };
                    let displayed = super::super::preset_action_label("Quick Access");
                    let mut focus = Focus::default();
                    let mut result = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), ..Default::default()
                    }, |ui| {
                        focus.begin(ui, None, false);
                        assert!(matches!(show(ui, &mut focus, view, grid, unit, root,
                            RearKey::R5, program, displayed, true, 1, true, false),
                            Outcome::Idle));
                    });
                    tex.finish(&mut result);
                    assert_eq!(focus.current, Some(root.with(("r5-cmd", 1usize))));
                    for i in [0, 1, 2, 5] {
                        let row = rect(grid.row(i, unit), view);
                        let mut pair = result.shapes.iter().filter_map(|item| match &item.shape {
                            egui::Shape::Text(t) if item.clip_rect == row => {
                                Some(t.galley.mesh_bounds.translate(t.pos.to_vec2()))
                            }
                            _ => None,
                        });
                        let a = pair.next().expect("painted command label");
                        let b = pair.next().expect("painted status or command");
                        assert_eq!(pair.count(), 0);
                        assert!(a.is_positive() && b.is_positive());
                        assert!(row.contains_rect(a) && row.contains_rect(b));
                        assert!(a.right() < b.left(), "localized row {i} at {unit}: {a:?} {b:?}");
                    }
                }
            });
        }
    }


    #[test]
    fn command_menu_copy_uses_the_selected_catalog_without_changing_routes() {
        use i18n::Lang::*;
        for (lang, main, rename, global_status, scoped_status, cancel) in [
            (English, "Change command", "Rename command", "Unavailable", "Unavailable", "Cancel"),
            (SimplifiedChinese, "设置主指令", "重命名指令", "不可用", "不支持", "取消"),
            (Spanish, "Cambiar comando", "Cambiar el nombre del comando", "No disponible", "No se admite", "Cancelar"),
            (French, "Changer de commande", "Renommer la commande", "Indisponible", "Non pris en charge", "Annuler"),
            (Russian, "Изменить команду", "Переименовать команду", "Недоступно", "Не поддерживается", "Отмена"),
        ] {
            crate::builtin::with_language(lang, || {
                let p = R5Program::default();
                assert_eq!(copy(Command::Main, p).0, main);
                let status = if i18n::tr("Unavailable|R5 command") == "Unavailable" {
                    global_status
                } else {
                    scoped_status
                };
                assert_eq!(copy(Command::RenameUnavailable, p), (rename, status));
                assert_eq!(copy(Command::Cancel, p), (cancel, ""));
                assert!(matches!(action(2, Command::RenameUnavailable), Outcome::Idle));
            });
        }
    }

    #[test]
    fn w196_gap9_routes_the_existing_pages_and_only_clears_the_primary_mapping() {
        for (i, page) in [
            (0, R5Page::Trigger),
            (1, R5Page::Main),
            (5, R5Page::Sub),
            (6, R5Page::Timing),
        ] {
            assert!(
                matches!(action(i,MENU[i]),Outcome::Edit(j,R5Edit::Open(p)) if j==i && p==page)
            );
        }
        let mut p = R5Program {
            main: R5Button::A,
            sub: R5Button::X,
            delay_ms: 250,
            ..Default::default()
        };
        let before = p;
        let Outcome::Edit(_, edit) = action(3, MENU[3]) else {
            panic!("expected primary edit")
        };
        edit.apply(&mut p);
        assert_eq!(
            p,
            R5Program {
                main: R5Button::Unbound,
                ..before
            }
        );
        assert!(matches!(
            action(4, MENU[4]),
            Outcome::Edit(_, R5Edit::Restore)
        ));
        assert!(matches!(action(2, MENU[2]), Outcome::Idle));
        assert!(matches!(action(7, MENU[7]), Outcome::Back));
    }
    #[test]
    fn w38_r5_compact_same_command_press_and_bounded_timing_never_write() {
        let program = R5Program {
            main: R5Button::B,
            sub: R5Button::Unbound,
            press: super::super::R5Press::Long,
            main_delay_ms: R5Program::MAX_MS,
            ..Default::default()
        };
        for (page, edit) in [
            (R5Page::Main, R5Edit::Main(R5Button::B)),
            (R5Page::Sub, R5Edit::Sub(R5Button::Unbound)),
            (R5Page::Trigger, R5Edit::Press(program.press)),
            (R5Page::Timing, R5Edit::MainDelay(50)),
        ] {
            let mut picker = super::super::Picker::default();
            picker.switch(super::super::View::R5(page));
            apply(&mut picker, page, program, edit, |_| panic!("no-op write"));
            let target = if page == R5Page::Timing {
                R5Page::Timing
            } else {
                R5Page::Menu
            };
            assert!(picker.view == super::super::View::R5(target));
            assert!(!picker.r5_save_failed);
        }
    }

    #[test]
    fn w38_r5_cancel_never_writes_and_explicit_sub_preserves_primary_recipe() {
        let mut picker = super::super::Picker::default();
        picker.switch(super::super::View::R5(R5Page::Menu));
        let program = R5Program {
            main: R5Button::B,
            press: super::super::R5Press::Long,
            ..Default::default()
        };
        apply(
            &mut picker,
            R5Page::Menu,
            program,
            R5Edit::Open(R5Page::Sub),
            |_| panic!("open write"),
        );
        assert!(picker.view == super::super::View::R5(R5Page::Sub));
        assert!(picker.back());
        assert!(picker.view == super::super::View::R5(R5Page::Menu));
        picker.switch(super::super::View::R5(R5Page::Sub));
        apply(
            &mut picker,
            R5Page::Sub,
            program,
            R5Edit::Sub(R5Button::X),
            |next| {
                assert_eq!(next, Some(R5Program { sub: R5Button::X, ..program }));
                true
            },
        );
        assert!(picker.view == super::super::View::R5(R5Page::Menu));
    }

    #[test]
    fn w38_r5_two_independent_row_activations_cannot_choose_by_draw_order() {
        let mut choice = FrameChoice::Empty;
        choice.offer(R5Page::Main);
        assert!(choice.unique() == Some(R5Page::Main));

        for (first, second) in [(R5Page::Main, R5Page::Sub), (R5Page::Sub, R5Page::Main)] {
            let mut choice = FrameChoice::Empty;
            choice.offer(first);
            choice.offer(second);
            choice.offer(R5Page::Trigger);
            assert!(choice.unique().is_none());
        }
    }

    #[test]
    fn m45e_gap9_retired_command_cannot_confirm_the_rehomed_row() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let view = Rect::from_min_size(pos2(0., 80.), vec2(1920., 920.));
        let grid = sheet(view.width(), view.height(), 1.).unwrap();
        let root = Id::unique("m45e-gap9-retired-row");
        let sub = Some(root.with(("r5-cmd", 5usize)));
        let current = R5Program { main: R5Button::Unbound, ..R5Program::default() };
        let mut draw = |program, has_override, opener, press, events, focused_row: Option<usize>| {
            let mut result = Outcome::Idle;
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view), events, ..Default::default() },
                |ui| {
                    focus.begin(ui, None, press);
                    if let Some(slot) = focused_row { focus.current = Some(root.with(("r5-cmd", slot))); }
                    result = show(
                        ui, &mut focus, view, grid, 1., root, RearKey::R5, program,
                        "Unbound", has_override, opener, true, false,
                    );
                },
            );
            textures.finish(&mut frame);
            (result, focus.current)
        };

        // Each case starts with a row that owned focus while it was enabled.
        // A separate view/epoch key is not available on this same-view refresh.
        for (retired, previous, override_before) in [
            (3usize, R5Program { main: R5Button::A, ..current }, false),
            (4usize, current, true),
        ] {
            let (_, focused) = draw(previous, override_before, retired, false, vec![], Some(retired));
            assert_eq!(focused, Some(root.with(("r5-cmd", retired))));
            let (action, focused) = draw(current, false, 5, true, vec![], None);
            assert!(matches!(action, Outcome::Idle));
            assert_eq!(focused, sub);
            let (action, focused) = draw(current, false, 5, true, vec![], None);
            assert!(matches!(action, Outcome::Edit(5, R5Edit::Open(R5Page::Sub))));
            assert_eq!(focused, sub);
        }

        let pt = rect(grid.row(6, 1.), view).center();
        let edge = |pressed| Event::PointerButton {
            pos: pt, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let _ = draw(current, false, 5, false, vec![Event::PointerMoved(pt), edge(true)], None);
        let (action, _) = draw(current, false, 5, false, vec![edge(false)], None);
        assert!(matches!(action, Outcome::Edit(6, R5Edit::Open(R5Page::Timing))));
    }
    #[test]
    fn w196_gap9_live_focus_skips_disabled_rows_and_entry_press_does_not_write() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let view = Rect::from_min_size(pos2(0., 80.), vec2(1920., 920.));
        let grid = sheet(view.width(), view.height(), 1.).unwrap();
        let root = Id::unique("gap9-test");
        let prog = R5Program {
            main: R5Button::Unbound,
            sub: R5Button::Unbound,
            ..Default::default()
        };
        let mut draw = |dir, press, ready, events| {
            let mut out = Outcome::Idle;
            let mut frame = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(view),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, dir, press);
                    out = show(
                        ui, &mut focus, view, grid, 1., root, RearKey::R5, prog, "Unbound", false, 1, ready, false,
                    );
                },
            );
            textures.finish(&mut frame);
            (out, focus.current)
        };
        let id = |i: usize| Some(root.with(("r5-cmd", i)));
        let (a, c) = draw(None, true, false, vec![]);
        assert!(matches!(a, Outcome::Idle));
        assert_eq!(c, id(1));
        let (_, c) = draw(Some(Dir::Down), false, false, vec![]);
        assert_eq!(c, id(5));
        assert!(matches!(
            draw(None, true, true, vec![]).0,
            Outcome::Edit(5, R5Edit::Open(R5Page::Sub))
        ));
        let esc = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(matches!(
            draw(None, false, true, vec![esc]).0,
            Outcome::Back
        ));
    }
}
