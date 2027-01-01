//! An external Run link names a game, never a copy, command line or approval.
use super::{Action, Command, Env, LocalState, Phase, State, SteamApp};
use crate::builtin::library::{Library, MainAction};
use model::{AppId, InstallState, InstalledGame};

fn known_copy<'a, V>(
    state: &State, local: &'a LocalState, id: AppId, picker: bool,
    probe: impl FnOnce(&InstalledGame) -> Option<V>,
) -> Option<(&'a InstalledGame, V)> {
    if id == 0 || picker || !local.incomplete_scans.is_empty()
        || state.phase != Phase::LoggedIn || state.steam_id == 0 || state.account == "demo"
        || matches!(state.link, client::Link::Reconnecting { .. })
        || state.launching.is_some() || state.playing.is_some()
        || state.download_held(id) || state.restoring.as_ref().is_some_and(|r| r.app_id == id)
    {
        return None;
    }
    let app = state.apps.as_ref()?.get(&id)?;
    if app.app_id != id || app.is_dlc() || !app.launch.iter().any(|opt| {
        !opt.executable.trim().is_empty()
            && (opt.runs_on_this_os() || opt.os_list.split(',').any(|os| os.trim() == "windows"))
    }) {
        return None;
    }
    // Count all rows before filtering. A partial second copy is still ambiguous.
    let mut rows = local.installations.iter().filter(|game| game.app_id == id);
    let game = rows.next()?;
    if rows.next().is_some() || game.state != InstallState::Installed
        || (!app.install_dir.is_empty() && game.install_dir.file_name() != Some(std::ffi::OsStr::new(&app.install_dir)))
        || local::odin_verify::manual_targets(id, &local.installations).next().is_none()
    {
        return None;
    }
    let listed = local.games.iter().find(|g| g.app_id == id)?;
    if listed.state != game.state || listed.library != game.library || listed.install_dir != game.install_dir {
        return None;
    }
    Some((game, probe(game)?))
}

// The normal multifunction button can also stop, update, pause or resume.
// A protocol request may only produce Play, never invoke those other actions.
fn play_args(lib: &Library, state: &State, id: AppId, action: MainAction) -> Option<client::LaunchArgs> {
    // A local installation is not proof that the current preferred family
    // copy is available. Use the normal Play path's live negative gate.
    (action == MainAction::Play && !lib.launch_dialog_pending()
        && crate::builtin::library::family_launch_block(state, id).is_none())
        .then(|| lib.launch_args_for(id))
}

// The IPC drain routes every pending link before it applies navigation. Once
// a Run has claimed this input frame, another Run must not replace its copy
// choice or launch a different game ahead of that deferred navigation.
fn take_run_frame(ctx: &egui::Context, id: AppId) -> bool {
    if id == 0 { return false; }
    let frame = ctx.cumulative_frame_nr_for(egui::ViewportId::ROOT);
    let key = egui::Id::unique("odin-protocol-run-frame");
    ctx.data_mut(|data| {
        if data.get_temp::<u64>(key) == Some(frame) { return false; }
        data.insert_temp(key, frame);
        true
    })
}

// An external link cannot acquire the foreground while another flow owns it.
#[derive(Default)]
struct RunForeground {
    game_running: bool,
    lock_screen: bool,
    pin_modal: bool,
    launch_dialog: bool,
    critical_battery: bool,
}

impl RunForeground {
    fn available(&self) -> bool {
        !self.game_running
            && !self.lock_screen
            && !self.pin_modal
            && !self.launch_dialog
            && !self.critical_battery
    }

    fn allows_launch(&self, idle: bool) -> bool {
        idle && self.available()
    }

    fn allows_copy_picker_entry(&self, eligible: impl FnOnce() -> bool) -> bool {
        self.available() && eligible()
    }
}

impl SteamApp {
    pub(super) fn route_odin_run(&mut self, ctx: &egui::Context, id: AppId, actions: &mut Vec<Action>) {
        if self.exiting || self.confirm_exit || !take_run_frame(ctx, id) { return; }
        let picker = crate::bigpicture::needs_copy_picker(ctx, self, id);
        let foreground = RunForeground {
            game_running: self.bigpicture.is_game_running(),
            lock_screen: self.bigpicture.is_lock_screen_active(),
            pin_modal: self.bigpicture.pin_modal_open(),
            // Check the live owners too: the Big Picture flag is not updated
            // while the desktop is active, or between inputs in one drain.
            launch_dialog: self.bigpicture.launch_dialog || self.launch_popup.is_some()
                || !self.anti_cheat_notices.is_empty() || !self.steam_handoffs.is_empty(),
            critical_battery: self.critical_battery_banner_secs.is_some(),
        };
        let idle = foreground.allows_launch(
            !self.demo && !self.overlay.is_visible() && self.overlay.game.is_none(),
        );
        if idle && let Some((game, volume)) = known_copy(&self.state, &self.local, id, picker, |game| {
                let volume = local::odin_storage::scanned_library(&game.library).ok()?;
                volume.check_launch(&game.install_dir).ok()?;
                Some(volume)
            })
        {
            let env = Env {
                state: &self.state, local: &self.local, theme: &self.prefs.theme,
                zoom: self.prefs.zoom, client: &self.client, actions,
            };
            let args = self.registry.with_ext::<Library, _>("library", env, |lib, cx| {
                let action = lib.action_for_copy(cx, id, Some(game));
                play_args(lib, cx.state, id, action)
            }).flatten();
            if let Some(args) = args {
                if self.state.online() {
                    if let Some(ticket) = client::LaunchCopyTicket::issue(self.state.steam_id, self.state.launch_epoch, game, volume) {
                        if self.client.try_launch_selected(ticket.clone(), args) {
                            let mut popup = crate::launch_popup::LaunchPopup::new(id, game.name.clone(), ctx.input(|i| i.time));
                            popup.expect_initial_copy(ticket);
                            self.launch_popup = Some(popup);
                            return;
                        }
                    }
                } else {
                    // Preserve the existing authorized offline Play. Without a
                    // real online actor receipt it cannot acquire a retry ticket.
                    let mut popup = crate::launch_popup::LaunchPopup::new(id, game.name.clone(), ctx.input(|i| i.time));
                    popup.expect_offline_shader_copy(&self.state, game, volume.clone());
                    self.launch_popup = Some(popup);
                    self.client.send(Command::Launch {
                        app_id: id, install_dir: game.install_dir.clone(), args: args.with_selected_copy(game, volume),
                    });
                    return;
                }
            }
        }
        if idle && crate::links::may_resolve_projected_run(&self.state, id,
            !picker && self.local.incomplete_scans.is_empty()
                && !self.local.installations.iter().chain(&self.local.games).any(|g| g.app_id == id))
        {
            let env = Env { state: &self.state, local: &self.local, theme: &self.prefs.theme,
                zoom: self.prefs.zoom, client: &self.client, actions };
            let handled = self.registry.with_ext::<Library, _>("library", env, |lib, cx| {
                let Some(key) = crate::links::projected_run_key(lib, cx, id) else { return false; };
                // The normal launcher owns prefix confirmation, rechecks the key
                // and publishes RunningShortcut only when it has a real child.
                if let Err(error) = lib.request_shortcut(key, ctx, cx) {
                    cx.toast(crate::builtin::library::format_shortcut_error(&error));
                }
                true
            }).unwrap_or(false);
            if handled { return; }
        }
        // Only Big Picture has the per-visit copy picker. Do not interrupt a game
        // or redirect a request coming from its overlay to a new fullscreen UI.
        if foreground.allows_copy_picker_entry(|| {
            picker && !self.bigpicture.active && self.state.playing.is_none()
                && self.state.launching.is_none() && !self.overlay.is_visible()
                && !self.overlay.game_has_focus(&self.local)
        }) {
            actions.push(Action::EnterBigPicture);
        }
        actions.push(Action::Navigate { page: "library".into(), arg: Some(id.to_string()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{LaunchOption, OwnedApp};

    fn fixture(id: AppId, os: &str) -> (State, LocalState) {
        let game = InstalledGame {
            app_id: id, name: "Fixture".into(), library: "/fixture".into(),
            install_dir: "/fixture/steamapps/common/Test".into(), state: InstallState::Installed,
            size_on_disk: 0, last_updated: None, last_update_bytes: None, last_played: None, playtime_minutes: None,
        };
        let local = LocalState { games: vec![game.clone()], installations: vec![game], ..Default::default() };
        let app = OwnedApp {
            app_id: id, kind: "game".into(), install_dir: "Test".into(),
            launch: vec![LaunchOption { executable: "Test".into(), os_list: os.into(), ..Default::default() }],
            ..Default::default()
        };
        let mut state = State::default();
        state.phase = Phase::LoggedIn;
        state.steam_id = 17;
        state.account = "fixture".into();
        state.apps = Some([(id, app)].into());
        (state, local)
    }

    #[test]
    fn protocol_foreground_owners_block_launch_and_copy_picker_entry() {
        for (owner, foreground) in [
            ("running shortcut", RunForeground { game_running: true, ..RunForeground::default() }),
            ("lock screen", RunForeground { lock_screen: true, ..RunForeground::default() }),
            ("PIN modal", RunForeground { pin_modal: true, ..RunForeground::default() }),
            ("launch dialog", RunForeground { launch_dialog: true, ..RunForeground::default() }),
            ("critical battery", RunForeground { critical_battery: true, ..RunForeground::default() }),
        ] {
            assert!(!foreground.allows_launch(true), "{owner}");
            assert!(!foreground.allows_copy_picker_entry(|| panic!("checked picker eligibility under {owner}")), "{owner}");
        }
    }

    #[test]
    fn m45g_copy_choice_cannot_be_replaced_by_another_run_in_the_same_input_frame() {
        let ctx = egui::Context::default();
        let mut samples = Vec::new();
        // Cancellation or a change in readiness does not replay the second
        // input. A *new* request for either target on a later frame may act.
        for (first, other) in [(42, 73), (73, 42), (42, 42)] {
            let mut out = ctx.run_ui(Default::default(), |_ui| {
                samples.push((
                    take_run_frame(&ctx, 0),
                    take_run_frame(&ctx, first),
                    take_run_frame(&ctx.clone(), other),
                ));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        assert_eq!(samples, [(false, true, false); 3]);
    }

    #[test]
    fn protocol_clear_foreground_preserves_each_existing_route_gate() {
        let foreground = RunForeground::default();
        assert!(foreground.allows_launch(true));
        assert!(!foreground.allows_launch(false));
        assert!(foreground.allows_copy_picker_entry(|| true));
        assert!(!foreground.allows_copy_picker_entry(|| false));
    }

    #[test]
    fn protocol_uses_only_local_options_for_native_and_proton() {
        let mut lib = Library::default();
        for (id, os) in [(70300, "linux"), (553420, "windows")] {
            let (mut state, local) = fixture(id, os);
            assert_eq!(crate::links::parse(&format!("steam://run/{id}/ignored")), Some(crate::links::Link::Run(id)));
            for link in [client::Link::Online, client::Link::Offline] {
                state.link = link;
                let (game, volume) = known_copy(&state, &local, id, false, |_| Some(7)).unwrap();
                assert_eq!((game.app_id, volume), (id, 7));
            }
            lib.set_game_launch_options(id, format!("--fixture-{id}"));
            let args = play_args(&lib, &state, id, MainAction::Play).unwrap();
            assert_eq!(args.user, format!("--fixture-{id}"));
            assert!(args.connect.is_empty());
            assert_eq!(args, lib.launch_args_for(id));
            assert!(known_copy(&state, &local, id, false, |_| None::<u8>).is_none());
        }
    }

    #[test]
    fn m45g_protocol_rechecks_preferred_family_copy_before_play() {
        use client::Event;
        use model::{Family, FamilyMember, FamilyPlayingMember, FamilyRole, FamilyRunningApp, FamilyStatus, SharedApp};
        let lib = Library::default();
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        state.apply(&Event::Family { steam_id: 7, result: Ok(FamilyStatus {
            role: FamilyRole::Adult,
            family: Some(Family { id: 1, shared_available: true,
                members: [7, 8, 9, 10].into_iter().map(|steam_id| FamilyMember {
                    steam_id, role: FamilyRole::Adult, ..Default::default()
                }).collect(),
                shared: vec![SharedApp { app_id: 42, owners: vec![8, 9], ..Default::default() }],
                preferred: vec![(42, 8)], ..Default::default()
            }), ..Default::default()
        }) });
        let report = |state: &mut State, busy: bool| {
            state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 1,
                apps: vec![FamilyRunningApp { app_id: 42, playing_members: if busy {
                    vec![FamilyPlayingMember { member: 10, owner: 8 }]
                } else { vec![] } }],
            });
        };
        report(&mut state, false);
        assert!(play_args(&lib, &state, 42, MainAction::Play).is_some());
        report(&mut state, true);
        assert!(play_args(&lib, &state, 42, MainAction::Play).is_none(), "do not substitute the other free lender");
        assert!(play_args(&lib, &state, 73, MainAction::Play).is_some(), "a different game has no such block");
        report(&mut state, false);
        assert!(play_args(&lib, &state, 42, MainAction::Play).is_some(), "fresh release permits the original request again");
    }

    #[test]
    fn ambiguous_missing_and_stale_copies_never_use_the_first_row() {
        let (state, mut local) = fixture(42, "linux");
        let ready = |local: &LocalState, picker| known_copy(&state, local, 42, picker, |_| Some(())).is_some();
        assert!(ready(&local, false));
        assert!(!ready(&local, true));
        let mut other = local.games[0].clone();
        other.library = "/other".into();
        other.install_dir = "/other/steamapps/common/Test".into();
        local.installations.push(other);
        assert!(!ready(&local, false));
        local.installations[1].state = InstallState::Downloading;
        assert!(!ready(&local, false));
        local.installations.pop();
        local.incomplete_scans.push("/other".into());
        assert!(!ready(&local, false));
        local.incomplete_scans.clear();
        local.games[0].install_dir = "/fixture/steamapps/common/Stale".into();
        assert!(!ready(&local, false));
        local.installations.clear();
        assert!(!ready(&local, false));
    }

    #[test]
    fn not_ready_or_busy_never_dispatches_an_alternate_button() {
        let (mut state, local) = fixture(42, "windows");
        let ready = |state: &State| known_copy(state, &local, 42, false, |_| Some(())).is_some();
        state.playing = Some(7);
        assert!(!ready(&state));
        state.playing = None;
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 0 };
        assert!(!ready(&state));
        state.link = client::Link::Online;
        state.apps.as_mut().unwrap().get_mut(&42).unwrap().install_dir = "Other".into();
        assert!(!ready(&state));
        state.apps.as_mut().unwrap().get_mut(&42).unwrap().install_dir = "Test".into();
        state.apps.as_mut().unwrap().get_mut(&42).unwrap().app_id = 7;
        assert!(!ready(&state));
        state.apps = None;
        assert!(!ready(&state));
        let lib = Library::default();
        for action in [MainAction::Running, MainAction::Update, MainAction::Queued, MainAction::Preparing,
            MainAction::Syncing, MainAction::Install, MainAction::Busy { fraction: 0.0, verifying: false, paused: true }]
        {
            assert!(play_args(&lib, &state, 42, action).is_none());
        }
    }
}
