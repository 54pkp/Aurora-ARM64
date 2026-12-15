//! Create a new, visible choice. A Failed phase can also mean cancellation.
use super::*;
use model::{DownloadPhase, InstallState, InstalledGame};

#[derive(Debug, PartialEq)]
enum Choice {
    InstallOptions,
    Update,
    CheckLocation,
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
        || g.install_dir.parent()? != g.library.join("steamapps/common")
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
    let failed = st
        .downloads
        .get(&id)
        .filter(|d| d.phase == DownloadPhase::Failed);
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
        let Some(g) = path else { return false };
        std::slice::from_ref(g)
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
            return false;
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
