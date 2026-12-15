use super::*;
use crate::builtin::library::install_storage;
use crate::odin_resume::{Input, InputStamp};
use client::odin_storage::Selection;

#[derive(Clone, Copy, PartialEq)]
struct Visit {
    account: model::SteamId,
    page: f64,
    frame: u64,
    wake: Option<InputStamp>,
}

impl Visit {
    fn follows(self, old: Self) -> bool {
        self.account == old.account
            && self.page == old.page
            && self.wake == old.wake
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
    }
}

pub(super) struct Review {
    visit: Visit,
    game: PathBuf,
    updated: Option<u64>,
    destination: PathBuf,
    selection: Selection,
    space: std::sync::Arc<std::sync::OnceLock<Result<u64, local::odin_storage::StorageError>>>,
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    g: &model::InstalledGame,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
) {
    let id = g.app_id;
    let s = f.s;
    let input = ui.ctx().data(|d| d.get_temp::<Input>(Id::NULL));
    let visit = Visit {
        account: f.app.state.steam_id,
        page: bp.page_since,
        frame: ui.ctx().cumulative_frame_nr(),
        wake: input.as_ref().map(Input::stamp),
    };
    let enabled = !busy
        && ui.is_enabled()
        && !bp.manage.confirm_uninstall
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && !bp.launch_dialog
        && super::super::handoff::focused(ui.ctx());
    let had_review = bp.manage.review.is_some();
    let next = bp.manage.next_focus.take();
    let mut review = bp.manage.review.take().filter(|r| {
        enabled
            && visit.follows(r.visit)
            && r.game == g.install_dir
            && r.updated == g.last_updated
            && f.app.local.libraries.contains(&r.destination)
            && Selection::capture(&g.library, &r.destination).as_ref() == Ok(&r.selection)
    });
    if let Some(mut r) = review.take() {
        let Some(folder) = g.install_dir.file_name() else {
            return;
        };
        let target = r.destination.join("steamapps/common").join(folder);
        for label in [
            t!("Move from {path}", path = g.install_dir.display()),
            t!("Move to {path}", path = target.display()),
        ] {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &label,
                w::font(18.0 * s),
                f.t.text,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
        }
        let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
        if next == Some(Id::unique(("move-cancel", id))) {
            bp.preferred = next;
            bp.focus.current = None;
        }
        let cancel = compact_row(
            bp,
            ui,
            f,
            Id::unique(("move-cancel", id)),
            row(*y),
            icons::X,
            t!("Cancel"),
            "",
        )
        .activated;
        *y += 66.0 * s;
        let probe = r.space.get();
        let status = match probe {
            None => t!("Checking storage…").to_string(),
            Some(Err(e)) => install_storage::message(*e).to_string(),
            Some(Ok(bytes)) => t!("{free} free", free = ui::bytes(*bytes)),
        };
        let confirm = compact_row(
            bp,
            ui,
            f,
            Id::unique(("move-confirm", id, &r.destination)),
            row(*y),
            icons::DRIVES,
            t!("Confirm move"),
            &status,
        )
        .activated
            && matches!(probe, Some(Ok(_)));
        *y += 66.0 * s;
        if cancel {
            bp.manage.next_focus = Some(Id::unique(("bp-manage-move", id, &r.destination)));
            ui.ctx().request_repaint();
        } else if confirm && visit.frame > r.visit.frame {
            let send = || {
                f.app.client.send(Command::MoveGame {
                    game: g.clone(),
                    dest_library: r.destination,
                    selection: Ok(r.selection),
                })
            };
            match (input, visit.wake) {
                (Some(input), Some(stamp)) => {
                    input.if_current(stamp, send);
                }
                (None, None) => send(),
                _ => {}
            }
            bp.focus.current = Some(Id::unique(("bp-manage-fav", id)));
        } else {
            r.visit = visit;
            bp.manage.review = Some(r);
        }
        return;
    }

    if had_review && enabled {
        f.actions.push(extensions::Action::Toast(
            t!("Storage or session changed. Review the move again.").into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for (dest, _) in bp.manage.move_targets.clone() {
        let choice = Selection::capture(&g.library, &dest);
        if !seen.insert(
            choice
                .as_ref()
                .map_or(dest.as_path(), Selection::destination)
                .to_owned(),
        ) {
            continue;
        }
        let status = match &choice {
            Err(e) => install_storage::message(*e),
            Ok(_) if busy => t!("Busy"),
            Ok(_) => t!("Review move"),
        };
        if next == Some(Id::unique(("bp-manage-move", id, &dest))) {
            bp.preferred = next;
            bp.focus.current = None;
        }
        let hit = compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-move", id, &dest)),
            Rect::from_min_size(pos2(left, *y), vec2(width, 58.0 * s)),
            icons::DRIVES,
            &t!("Move to {path}", path = dest.display()),
            status,
        );
        *y += 66.0 * s;
        if hit.activated
            && !had_review
            && enabled
            && let Ok(selection) = choice
        {
            // One worker per explicit review. It cannot dispatch a move, even if
            // the page or owner changes while the mount probe is outstanding.
            let space = std::sync::Arc::new(std::sync::OnceLock::new());
            let (slot, copy, path, game, ctx) = (
                space.clone(),
                selection.clone(),
                dest.clone(),
                g.clone(),
                ui.ctx().clone(),
            );
            if std::thread::Builder::new()
                .spawn(move || {
                    let _ = slot.set(copy.available(&game, &path));
                    ctx.request_repaint();
                })
                .is_err()
            {
                let _ = space.set(Err(local::odin_storage::StorageError::SpaceUnknown));
            }
            bp.manage.review = Some(Review {
                space,
                visit,
                game: g.install_dir.clone(),
                updated: g.last_updated,
                destination: dest,
                selection,
            });
            bp.manage.next_focus = Some(Id::unique(("move-cancel", id)));
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
#[test]
fn review_expires_across_gaps_navigation_and_wake() {
    let (input, change) = Input::test_pair();
    let old = Visit {
        account: 17,
        page: 1.0,
        frame: 5,
        wake: Some(input.stamp()),
    };
    assert!(Visit { frame: 6, ..old }.follows(old));
    assert!(!Visit { frame: 7, ..old }.follows(old));
    assert!(!Visit { account: 19, ..old }.follows(old));
    assert!(!Visit { page: 2.0, ..old }.follows(old));
    change(crate::odin_resume::Action::PrepareForSleep);
    assert!(
        !Visit {
            wake: Some(input.stamp()),
            ..old
        }
        .follows(old)
    );
}
