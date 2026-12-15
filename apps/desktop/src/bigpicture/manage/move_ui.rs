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

type SpaceProbe = std::sync::Arc<std::sync::OnceLock<Result<u64, local::odin_storage::StorageError>>>;

fn probe_space(selection: &Selection, dest: &std::path::Path, g: &model::InstalledGame, ctx: &egui::Context) -> SpaceProbe {
    let space = std::sync::Arc::new(std::sync::OnceLock::new());
    let (slot, copy, path, game, ctx) = (
        space.clone(),
        selection.clone(),
        dest.to_path_buf(),
        g.clone(),
        ctx.clone(),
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
    space
}

// A failed capacity check invalidates consent, not the selected paths.
// Identity or occupancy errors, however, require a fresh selection.
fn retry_probe(error: local::odin_storage::StorageError) -> bool {
    use local::odin_storage::StorageError::*;
    matches!(error, DownloadBusy | ReadOnly | PermissionDenied | SpaceUnknown | Full | Insufficient { .. })
}

fn still_confirmed(expected: u64, observed: Option<u64>) -> bool {
    observed == Some(expected)
}

pub(super) struct Review {
    visit: Visit,
    game: PathBuf,
    updated: Option<u64>,
    destination: PathBuf,
    selection: Selection,
    space: SpaceProbe,
    confirming: Option<u64>,
    size: u64,
    state: model::InstallState,
}

impl BigPicture {
    // Shared by the Cancel row and the controller Back handler.
    pub(in crate::bigpicture) fn cancel_move_review(&mut self) -> bool {
        let Page::GameManage(id) = self.page() else { return false };
        let Some(review) = self.manage.review.take() else { return false };
        if self.manage.app_id != Some(id) || self.page_since != review.visit.page {
            return false;
        }
        self.manage.next_focus = Some(Id::unique(("bp-manage-move", id, &review.destination)));
        self.focus.current = None;
        true
    }
}

fn contains_copy(rows: &[model::InstalledGame], id: AppId, root: &std::path::Path) -> bool {
    rows.iter().any(|row| row.app_id == id && row.library == root)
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
    // A game can begin launching while the live storage check is pending.
    let busy = busy || f.app.state.launching == Some(id) || f.app.exiting || f.app.demo
        || super::progress::worker_active(&f.app.state, id);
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
            && r.size == g.size_on_disk
            && r.state == g.state
            && f.app.local.libraries.contains(&r.destination)
            && !contains_copy(&f.app.local.installations, id, &r.destination)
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
        let confirm_hit = compact_row(
            bp,
            ui,
            f,
            Id::unique(("move-confirm", id, &r.destination)),
            row(*y),
            icons::DRIVES,
            if matches!(probe, Some(Err(_))) { t!("Recheck storage") } else { t!("Confirm move") },
            &status,
        );
        // Navigating to another action while the probe is pending withdraws
        // the click. Keep the fresh probe as information, never auto-submit it.
        if !confirm_hit.focused {
            r.confirming = None;
        }
        *y += 66.0 * s;
        if cancel {
            bp.manage.review = Some(r);
            bp.cancel_move_review();
            ui.ctx().request_repaint();
        } else if let (Some(expected), Some(result)) = (r.confirming, probe) {
            if let Err(error) = result && retry_probe(*error) {
                // Keep the failed probe visible. Rechecking it cannot send
                // MoveGame until the user confirms the next successful probe.
                r.confirming = None;
                r.visit = visit;
                bp.manage.review = Some(r);
                ui.ctx().request_repaint();
                return;
            }
            if !still_confirmed(expected, result.as_ref().ok().copied()) {
                let message = match result {
                    Err(error) => install_storage::message(*error),
                    Ok(_) => t!("Storage or session changed. Review the move again."),
                };
                f.actions.push(extensions::Action::Toast(message.into()));
                bp.manage.next_focus = Some(Id::unique(("bp-manage-move", id, &r.destination)));
                ui.ctx().request_repaint();
                return;
            }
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
            // Recheck the live mounts and the exact space the user reviewed.
            // Only a later, still-current UI visit can dispatch the command.
            if confirm_hit.activated && visit.frame > r.visit.frame && let Some(result) = probe {
                // A failed initial probe only offers a new check. Even if that
                // succeeds, the newly visible capacity still needs confirmation.
                r.confirming = result.as_ref().ok().copied();
                r.space = probe_space(&r.selection, &r.destination, g, ui.ctx());
                ui.ctx().request_repaint();
            }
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
        let occupied = contains_copy(&f.app.local.installations, id, &dest);
        let status = match &choice {
            Ok(_) if occupied => t!("Installed"),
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
            && !occupied
            && enabled
            && let Ok(selection) = choice
        {
            // A probe cannot dispatch a move, even if
            // the page or owner changes while the mount probe is outstanding.
            let space = probe_space(&selection, &dest, g, ui.ctx());
            bp.manage.review = Some(Review {
                space,
                confirming: None,
                size: g.size_on_disk,
                state: g.state,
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

#[cfg(test)]
#[test]
fn move_confirmation_requires_fresh_matching_space() {
    assert!(still_confirmed(4096, Some(4096)));
    assert!(!still_confirmed(4096, Some(2048)));
    assert!(!still_confirmed(4096, None));
}


#[cfg(test)]
#[test]
fn move_probe_keeps_capacity_errors_but_retires_changed_targets() {
    use local::odin_storage::StorageError::*;
    for error in [SpaceUnknown, Full, Insufficient { required: 4, available: 1 }, ReadOnly, PermissionDenied] {
        assert!(retry_probe(error));
    }
    for error in [Unavailable, GameMissing, Occupied, LibraryChanged, IdentityUnknown, UnsafeDirectory] {
        assert!(!retry_probe(error));
    }
}
