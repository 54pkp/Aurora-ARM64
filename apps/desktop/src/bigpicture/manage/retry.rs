//! Create a new, visible choice. A Failed phase can also mean cancellation.
use super::*;
use model::{DownloadPhase, InstallState, InstalledGame};

#[derive(Debug, PartialEq)]
enum Choice {
    InstallOptions,
    Update,
    CheckLocation,
}

fn offline_retry(online: bool, failed: bool, unhealthy: bool) -> bool {
    !online && (failed || unhealthy)
}

// A lost SD card is not proof that this was a new install. In particular,
// the first available library may now be the internal drive.
fn missing_library(path: Option<&std::path::Path>, libraries: &[std::path::PathBuf]) -> bool {
    let Some(path) = path else { return false };
    path.file_name().is_none()
        || !libraries.iter().any(|lib| path.parent().is_some_and(|dir| dir == lib.join("steamapps/common")))
}

// An unreadable manifest may hide the original installation even when its
// library is still mounted. A failed scan is not evidence of an empty slot.
fn checked_choice(
    choice: Choice,
    destination: Option<&std::path::Path>,
    libraries: &[std::path::PathBuf],
    incomplete: &[std::path::PathBuf],
) -> Choice {
    if missing_library(destination, libraries) {
        return Choice::CheckLocation;
    }
    if choice == Choice::InstallOptions && incomplete.iter().any(|lib| {
        destination.is_none_or(|dest| dest.parent().is_some_and(|p| p == lib.join("steamapps/common")))
    }) {
        return Choice::CheckLocation;
    }
    choice
}

fn choose(
    id: AppId,
    games: &[InstalledGame],
    failed: Option<Option<&std::path::Path>>,
    reviewed: bool,
    blocked: bool,
) -> Option<Choice> {
    if blocked || (failed.is_none() && !reviewed) {
        return None;
    }
    let mut rows = games.iter().filter(|g| g.app_id == id);
    let Some(g) = rows.next() else {
        return failed.map(|_| Choice::InstallOptions);
    };
    if rows.next().is_some()
        || !matches!(
            g.state,
            InstallState::Installed | InstallState::UpdateRequired
        )
        || !g.library.is_absolute()
        || g.install_dir.file_name().is_none()
        || g.install_dir.parent().is_none_or(|p| p != g.library.join("steamapps/common"))
        || g.install_dir
            .to_str()
            .is_none_or(|p| p.chars().any(char::is_control))
        || failed.is_some_and(|old| old != Some(g.install_dir.as_path()))
    {
        return Some(Choice::CheckLocation);
    }
    Some(Choice::Update)
}

pub(super) fn show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    reviewed: bool,
    busy: bool,
    y: &mut f32,
    width: f32,
) -> bool {
    let st = &f.app.state;
    let busy = busy || st.launching == Some(id) || f.app.exiting || f.app.demo
        || super::progress::worker_active(st, id);
    let failed = st
        .downloads
        .get(&id)
        .filter(|d| d.phase == DownloadPhase::Failed);
    if !busy && st.phase == client::state::Phase::LoggedIn && st.steam_id != 0
        && offline_retry(st.online(), failed.is_some(), reviewed)
    {
        *y = paint::wrapped(
            ui.painter(),
            pos2(f.view.left() + f.pad, *y),
            t!("Go online to retry the download."),
            w::font(18.0 * f.s),
            f.t.away,
            width,
            usize::MAX,
        ).bottom() + 10.0 * f.s;
        return false;
    }
    let blocked = busy
        || st.download_held(id)
        || st.restoring.as_ref().is_some_and(|r| r.app_id == id)
        || !st.online()
        || st.phase != client::state::Phase::LoggedIn
        || st.steam_id == 0
        || st
            .apps
            .as_ref()
            .and_then(|a| a.get(&id))
            .is_none_or(|a| a.is_dlc());
    let path = bp.installation(f.app, id);
    let rows = if bp.slot.active(id) {
        path.map_or(&[][..], std::slice::from_ref)
    } else {
        &f.app.local.games[..]
    };
    let Some(action) = choose(
        id,
        rows,
        failed.map(|d| d.install_dir.as_deref()),
        reviewed,
        blocked,
    ) else {
        return false;
    };
    let s = f.s;
    let left = f.view.left() + f.pad;
    // A verification failure may have no download record. Still check
    // the selected installation, and never convert a lost slot into Install.
    let action = if bp.slot.active(id) && path.is_none() {
        Choice::CheckLocation
    } else {
        checked_choice(
            action,
            failed.map_or_else(|| path.map(|g| g.install_dir.as_path()), |d| d.install_dir.as_deref()),
            &f.app.local.libraries,
            &f.app.local.incomplete_scans,
        )
    };
    let label = match action {
        Choice::InstallOptions => t!("Choose installation options again"),
        Choice::CheckLocation => {
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                t!("Check the library and installation folder before trying again."),
                w::font(18.0 * s),
                f.t.away,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
            return super::progress::storage_row(bp, ui, f, id, y, width);
        }
        Choice::Update => {
            let Some(g) = path else { return false };
            *y = paint::wrapped(
                ui.painter(),
                pos2(left, *y),
                &g.install_dir.display().to_string(),
                w::font(18.0 * s),
                f.t.text,
                width,
                usize::MAX,
            )
            .bottom()
                + 10.0 * s;
            t!("Update this installation with current settings")
        }
    };
    let selected = path.map(|g| g.library.clone());
    let hit = compact_row(
        bp,
        ui,
        f,
        Id::unique(("manage-reselect", st.steam_id, id, &selected)),
        Rect::from_min_size(pos2(left, *y), vec2(width, 58.0 * s)),
        icons::DOWNLOAD,
        label,
        "",
    );
    *y += 66.0 * s;
    if !hit.activated
        || !ui.is_enabled()
        || !super::super::handoff::focused(ui.ctx())
        || bp.launch_dialog
        || bp.menu.is_some()
        || bp.quick_access.is_some()
    {
        return false;
    }
    bp.focus.pause_frame();
    if let Some(library) = selected {
        // Match the detail page's last live check before queuing an update.
        if !bp.slot.valid_now(f.app, id) {
            bp.slot.retire();
            f.actions.push(extensions::Action::Toast(t!("Install folder unavailable").into()));
            ui.ctx().request_repaint();
            return true;
        }
        bp.focus.current = Some(Id::unique(("bp-manage-fav", id)));
        with_library(f.app, f.actions, |lib, cx| {
            lib.queue_update_game(cx, id, library)
        });
        return false;
    }
    bp.install = None;
    bp.open(Page::Install(id), f.now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> InstalledGame {
        let library = std::path::PathBuf::from(if cfg!(windows) {
            "D:/sample"
        } else {
            "/sample"
        });
        InstalledGame {
            app_id: 17,
            install_dir: library.join("steamapps/common/item"),
            library,
            name: String::new(),
            size_on_disk: 20,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }
    #[test]
    fn failed_scan_does_not_offer_a_fresh_install_on_another_drive() {
        let old = sample();
        let internal = old.library.with_file_name("internal");
        let libraries = [internal.clone(), old.library.clone()];
        let dest = Some(old.install_dir.as_path());
        let route = |rows: &[InstalledGame], incomplete: &[std::path::PathBuf]| {
            let action = choose(17, rows, Some(dest), false, false).unwrap();
            checked_choice(action, dest, &libraries, incomplete)
        };
        let partial = std::slice::from_ref(&old.library);
        assert_eq!(route(&[], partial), Choice::CheckLocation);
        assert_eq!(route(&[], &[internal]), Choice::InstallOptions);
        assert_eq!(route(&[], &[]), Choice::InstallOptions);
        // A different corrupt manifest does not invalidate a known row.
        assert_eq!(route(&[sample()], partial), Choice::Update);
        let mut replacement = sample();
        replacement.library = libraries[0].clone();
        replacement.install_dir = replacement.library.join("steamapps/common/item");
        assert_eq!(route(&[replacement], &[]), Choice::CheckLocation);
    }

    #[test]
    fn retry_refuses_an_unknown_destination_during_a_partial_scan() {
        let mut game = sample();
        let libs = std::slice::from_ref(&game.library);
        assert_eq!(checked_choice(Choice::InstallOptions, None, libs, libs), Choice::CheckLocation);
        assert_eq!(checked_choice(Choice::InstallOptions, None, libs, &[]), Choice::InstallOptions);
        let action = choose(17, std::slice::from_ref(&game), None, true, false).unwrap();
        assert_eq!(checked_choice(action, Some(&game.install_dir), &[], &[]), Choice::CheckLocation);
        game.install_dir = game.library.ancestors().last().unwrap().to_owned();
        assert_eq!(choose(17, &[game], None, true, false), Some(Choice::CheckLocation));
    }

    #[test]
    fn held_or_busy_wins() {
        assert_eq!(choose(17, &[sample()], Some(None), true, true), None);
        assert_eq!(choose(17, &[], Some(None), false, true), None);
    }
    #[test]
    fn only_a_fresh_choice_for_absent_games() {
        assert_eq!(
            choose(17, &[], Some(None), false, false),
            Some(Choice::InstallOptions)
        );
        assert_eq!(choose(17, &[], None, true, false), None);
    }
    #[test]
    fn exact_directory_or_no_update() {
        let g = sample();
        let p = Some(Some(g.install_dir.as_path()));
        assert_eq!(
            choose(17, &[sample()], p, false, false),
            Some(Choice::Update)
        );
        assert_eq!(
            choose(17, &[sample(), sample()], p, false, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], Some(None), false, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], Some(Some(&g.library)), true, false),
            Some(Choice::CheckLocation)
        );
        assert_eq!(
            choose(17, &[sample()], None, true, false),
            Some(Choice::Update)
        );
        assert_eq!(choose(17, &[sample()], None, false, false), None);
    }
}

#[cfg(test)]
#[test]
fn offline_retry_notice_clears_on_reconnect() {
    assert!(offline_retry(false, false, true));
    assert!(!offline_retry(true, false, true));
    assert!(!offline_retry(false, false, false));
}

#[cfg(test)]
#[test]
fn missing_sd_is_not_a_fresh_internal_install() {
    let dir = std::path::Path::new("/sd/steamapps/common/Game");
    assert!(missing_library(Some(dir), &["/internal".into()]));
    assert!(!missing_library(Some(dir), &["/internal".into(), "/sd".into()]));
    assert!(!missing_library(None, &["/internal".into()]));
}
