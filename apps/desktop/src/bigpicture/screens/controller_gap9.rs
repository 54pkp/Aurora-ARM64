//! W196B gap9: a live per-game R5 command menu. W196 gap10 owns the press flyout;
//! no duplicate Trigger route, key injection, background capture, or shadow command store.
use super::{R5Button, R5Edit, R5Page, R5Program, r5_press_label};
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
        Command::Main => (t!("Change command"), p.main.label()),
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
            p.sub.label(),
        ),
        Command::Timing => (t!("Edit multi-binding timing"), "›"),
        Command::Cancel => (t!("Cancel"), ""),
    }
}

fn rect(s: Sheet, view: Rect) -> Rect {
    Rect::from_min_size(view.min + vec2(s.x, s.y), vec2(s.w, s.h))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show(
    ui: &Ui,
    focus: &mut Focus,
    view: Rect,
    sheet: Sheet,
    u: f32,
    key: Id,
    program: R5Program,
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
    if !MENU
        .iter()
        .enumerate()
        .any(|(i, &c)| available(c) && focus.current == Some(row_id(i)))
    {
        let idx = MENU
            .get(opener)
            .filter(|&&c| available(c))
            .map_or(0, |_| opener);
        focus.current = Some(row_id(idx));
        focus.by_pointer = false;
    }

    let mut result = Outcome::Idle;
    for (i, c) in MENU.into_iter().enumerate() {
        let r = rect(sheet.row(i, u), view);
        let enabled = available(c);
        let focused = if enabled {
            let hit = focus.item(ui, row_id(i), r, clip.intersect(card), Place::Page);
            if ready && hit.activated {
                result = action(i, c);
            }
            if hit.focused {
                focus.hide_ring();
            }
            hit.focused
        } else {
            false
        }; // no fake keyboard / pointer / controller target
        let (label, value) = copy(c, program);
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
            label,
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
    if ready && (dismissed || ui.input(|i| i.key_pressed(egui::Key::Escape))) {
        Outcome::Back
    } else {
        result
    }
}

// Both layouts dispatch the same R5Edit and publish only after a successful write.
pub(super) fn apply(
    picker: &mut super::Picker,
    page: R5Page,
    mut program: R5Program,
    edit: R5Edit,
    write: impl FnOnce(Option<R5Program>) -> bool,
) {
    picker.r5_save_failed = false;
    if let R5Edit::Open(next) = edit {
        picker.switch(super::View::R5(next));
        return;
    }
    edit.apply(&mut program);
    let restore = matches!(edit, R5Edit::Restore);
    let ok = write(if restore { None } else { Some(program) });
    picker.r5_save_failed = !ok;
    if ok && page != R5Page::Timing {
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
    fn w196_gap9_live_focus_skips_disabled_rows_and_entry_press_does_not_write() {
        let ctx = egui::Context::default();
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
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(view),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, dir, press);
                    out = show(
                        ui, &mut focus, view, grid, 1., root, prog, false, 1, ready, false,
                    );
                },
            );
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
