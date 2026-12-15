//! Read-only game and account help. Never load tickets or enter the profile editor.
use super::*;
use model::{InstallState, SteamId, Visibility};

fn destination(app: Option<AppId>) -> Option<String> {
    const BASE: &str = "https://help.steampowered.com/en/wizard/";
    match app {
        Some(0) => None,
        Some(id) => Some(format!("{BASE}HelpWithGame/?appid={id}")),
        None => Some(format!("{BASE}HelpWithAccount")),
    }
}

fn advice(state: Option<InstallState>, found: Option<bool>) -> &'static str {
    match state {
        None | Some(InstallState::Unknown) => t!("Installation not confirmed. Check the library and storage before installing again."),
        Some(InstallState::Downloading) => t!("Check Downloads for a paused or incomplete download before launching."),
        Some(_) if found == Some(false) => {
            t!("The last library check could not confirm the game folder. Check that the storage is connected.")
        }
        Some(InstallState::UpdateRequired) => t!("Check Downloads for the required update before launching."),
        Some(InstallState::Installed) => {
            t!("If the game closes at startup, check Installed files under Manage. File verification may download repairs.")
        }
    }
}

fn visibility(value: Visibility) -> &'static str {
    match value {
        Visibility::Public => t!("Public"),
        Visibility::FriendsOnly => t!("Friends only"),
        Visibility::Private => t!("Private"),
        Visibility::Unknown => t!("Unknown"),
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, owner: SteamId, app: Option<AppId>) -> f32 {
    let state = &f.app.state;
    if owner == 0 || f.app.demo || state.account == "demo" || state.steam_id != owner || state.phase != client::state::Phase::LoggedIn || app == Some(0) {
        bp.support_pending = None;
        bp.back(f.now);
        return 0.0;
    }
    let online = state.online();
    let allow = online
        && !f.app.exiting
        && !bp.in_game()
        && bp.active
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && ui.ctx().input(|i| {
            i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true)
                && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
        });
    let scope = (owner, app);
    let frame = ui.ctx().cumulative_frame_nr();
    if !allow || !matches!(bp.support_pending, Some((target, first)) if target == scope && first <= frame) {
        bp.support_pending = None;
    }
    let topic = app.map(|id| crate::builtin::support_game_label(id, state.app_name(id),
        f.app.local.games.iter().filter(|g| g.app_id == id).map(|g| g.name.as_str())));
    let s = f.s;
    let mut y = top + 18.0 * s;
    let left = f.view.left() + f.pad;
    let width = f.view.width() - 2.0 * f.pad;
    let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, 62.0 * s));
    let line = |y: &mut f32, text: &str| {
        let r = paint::wrapped(ui.painter(), pos2(left, *y), text, w::font(21.0 * s), f.t.text, width, usize::MAX);
        *y = r.bottom() + 14.0 * s;
    };
    let key = |tag: &'static str| Id::unique(("support", scope, tag));
    if let Some((_, first)) = bp.support_pending {
        // Different IDs and a fresh frame separate the request from consent.
        heading(ui, f, &mut y, t!("Open in browser"));
        line(
            &mut y,
            t!(
                "This opens Steam Support in your external browser. Check which account is signed in there. Aurora will not submit a request."
            ),
        );
        let Some(url) = destination(app) else { return 0.0 };
        line(&mut y, topic.as_deref().unwrap_or_else(|| t!("Privacy and security")));
        line(&mut y, &url);
        bp.preferred = Some(key("cancel"));
        let cancel = compact_row(bp, ui, f, key("cancel"), row(y), icons::CARET_LEFT, t!("Cancel"), "").activated;
        y += 74.0 * s;
        let open = compact_row(bp, ui, f, key("open"), row(y), icons::INFO, t!("Open in browser"), "").activated;
        y += 74.0 * s;
        let copy = compact_row(bp, ui, f, key("copy"), row(y), icons::COPY, t!("Copy link"), "").activated;
        if cancel || ((open || copy) && frame > first && !bp.focus.moved && ui.ctx().current_pass_index() == 0) {
            bp.support_pending = None;
            if !cancel && open && !copy {
                crate::links::open_support(ui.ctx(), &url);
            } else if !cancel && copy && !open {
                ui.ctx().copy_text(url);
            }
            ui.ctx().request_repaint();
        }
        return y - top + 90.0 * s;
    }

    heading(
        ui,
        f,
        &mut y,
        if app.is_some() {
            t!("Help with a game")
        } else {
            t!("Privacy and security")
        },
    );
    if compact_row(bp, ui, f, key("back"), row(y), icons::CARET_LEFT, t!("Back"), t!("Read only")).activated {
        bp.back(f.now);
        return 0.0;
    }
    y += 76.0 * s;
    if let Some(id) = app {
        let mut games = f.app.local.games.iter().filter(|g| g.app_id == id);
        let game = games.next().filter(|_| games.next().is_none());
        if let Some(label) = &topic {
            line(&mut y, label);
        }
        let install = game.map(|g| g.state);
        let found = if install.is_some_and(complete_manifest) {
            check_folders(ui, f.app).ready.get().map(|rows| rows.contains_key(&id))
        } else {
            None
        };
        let label = install
            .filter(|v| *v != InstallState::Unknown)
            .map(|v| i18n::tr_dyn(v.label()))
            .unwrap_or_else(|| t!("Unknown").into());
        line(&mut y, &format!("{} · {label}", t!("Installed files")));
        if state.playing == Some(id) {
            line(&mut y, t!("In game"));
        } else if state.launching == Some(id) {
            line(&mut y, t!("Launching…"));
        } else {
            line(&mut y, advice(install, found));
        }
    } else {
        line(&mut y, t!("Last known settings. Unknown does not mean disabled."));
        let ask = f.app.shared_flags().lock().ok().map(|flags| flags.ask_account);
        let ask = match ask {
            Some(true) => t!("On"),
            Some(false) => t!("Off"),
            None => t!("Unknown"),
        };
        line(&mut y, &format!("{} · {ask}", t!("Ask which account to use")));
        if online {
            let profile = state.profiles.get(&owner).map(|p| p.visibility).unwrap_or_default();
            line(&mut y, &format!("{} · {}", t!("My profile"), visibility(profile)));
            // The protocol maps an absent optional flag to false.
            let guard = if matches!(&state.account_security, Some(Ok(data)) if data.steam_guard) {
                t!("Enabled")
            } else {
                t!("Unknown")
            };
            line(&mut y, &format!("{} · {guard}", t!("Steam Guard")));
        }
    }
    if !online {
        line(&mut y, t!("You're offline"));
    } else if bp.in_game() {
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Available in the launcher")));
    } else {
        let request = compact_row(
            bp,
            ui,
            f,
            key("request"),
            row(y),
            icons::INFO,
            t!("Steam Support"),
            t!("Opens in your browser"),
        );
        if request.activated && allow && !bp.focus.moved && ui.ctx().current_pass_index() == 0 {
            bp.support_pending = Some((scope, frame));
            ui.ctx().request_repaint();
        }
        y += 76.0 * s;
    }
    y - top + 20.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_urls_only_take_numeric_games_or_the_account_topic() {
        assert_eq!(destination(Some(0)), None);
        assert_eq!(
            destination(Some(12)).as_deref(),
            Some("https://help.steampowered.com/en/wizard/HelpWithGame/?appid=12")
        );
        assert_eq!(
            destination(None).as_deref(),
            Some("https://help.steampowered.com/en/wizard/HelpWithAccount")
        );
    }

    #[test]
    fn back_revokes_browser_permission_before_leaving_support() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Support(7, Some(42)));
        bp.support_pending = Some(((7, Some(42)), 10));
        bp.back(1.0);
        assert!(bp.support_pending.is_none());
        assert_eq!(bp.page(), Page::Support(7, Some(42)));
        bp.support_pending = Some(((7, Some(42)), 11));
        bp.open_menu(2.0);
        assert!(bp.support_pending.is_none());
    }

    #[test]
    fn partial_install_does_not_suggest_a_verified_folder() {
        let ok = advice(Some(InstallState::Installed), Some(true));
        assert_ne!(advice(Some(InstallState::Downloading), None), ok);
        assert_ne!(advice(Some(InstallState::UpdateRequired), Some(true)), ok);
        assert_ne!(advice(Some(InstallState::Installed), Some(false)), ok);
        assert_eq!(advice(None, None), advice(Some(InstallState::Unknown), None));
        assert_eq!(visibility(Visibility::Unknown), t!("Unknown"));
    }
}
