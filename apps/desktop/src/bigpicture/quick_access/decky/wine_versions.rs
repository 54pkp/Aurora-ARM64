//! Native Wine Cellar subpage. The embedded document never receives a write endpoint.
use super::{DrawerRows, Frame, P08Entry, Plugin, Press, icons, qa_id};
use crate::bigpicture::{Playback, screens};
use client::runtime_config::{
    WineVersionSnapshot, set_wine_version_constraint, wine_version_snapshot,
};
use egui::Id;
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(PartialEq, Eq)]
struct Target {
    owner: model::SteamId,
    app: u32,
    title: String,
}

fn game_id(playback: Playback, detail: Option<u32>) -> Option<u32> {
    let id = match (playback, detail) {
        (Playback::Idle, Some(app)) | (Playback::Steam(app), None) => app,
        (Playback::Steam(app), Some(selected)) if selected == app => app,
        _ => return None,
    };
    (id != 0).then_some(id)
}

fn target(f: &mut Frame<'_>, playback: Playback, detail: Option<u32>) -> Option<Target> {
    let app = game_id(playback, detail)?;
    let owner = f.app.state.steam_id;
    if owner == 0 || f.app.demo || f.app.state.phase != client::state::Phase::LoggedIn {
        return None;
    }
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        if ctx.state.steam_id != owner
            || ctx.state.phase != client::state::Phase::LoggedIn
            || !lib.visible_to_plugins(app)
        {
            return None;
        }
        let owned = ctx.state.apps.as_ref()?.get(&app)?;
        if owned.app_id != app || !matches!(owned.kind.as_str(), "game" | "demo") {
            return None;
        }
        let mut games = ctx.local.games.iter().filter(|g| g.app_id == app);
        let installed = games.next()?;
        if games.next().is_some()
            || !matches!(
                installed.state,
                model::InstallState::Installed | model::InstallState::UpdateRequired
            )
        {
            return None;
        }
        Some(Target {
            owner,
            app,
            title: owned.name.clone(),
        })
    })
    .flatten()
}

// Read the same per-game Launch Options as Play, only on open, refresh or
// activation. Keep only the conflict bit here; never display or persist argv.
fn custom_wrapper(f: &mut Frame<'_>, target: &Target) -> Option<bool> {
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        (ctx.state.steam_id == target.owner && ctx.state.phase == client::state::Phase::LoggedIn
            && lib.visible_to_plugins(target.app))
            .then(|| lib.launch_args_for(target.app).wine_version_has_custom_wrapper())
    }).flatten()
}

pub(super) fn is_dashboard(plugin: &Plugin) -> bool {
    plugin.name == "Wine Cellar"
        && plugin.version.as_deref() == Some("0.1.7")
        && super::local_bridge::is_declared_plugin(plugin)
}

#[derive(Default)]
pub(super) struct Picker {
    target: Option<Target>,
    entry: P08Entry,
    open: bool,
    snapshot: Option<WineVersionSnapshot>,
    custom_wrapper: Option<bool>,
    pending: Option<Receiver<std::io::Result<WineVersionSnapshot>>>,
    notice: Option<&'static str>,
}

fn allowed(
    host: Option<&str>,
    available: &[String],
    current: Option<&str>,
    request: Option<&str>,
    custom_wrapper: Option<bool>,
) -> bool {
    match request {
        Some(value) => {
            custom_wrapper == Some(false)
                && !value.is_empty()
                && host.is_some_and(|h| !h.is_empty())
                && current != Some(value)
                && available.iter().any(|known| known == value)
        }
        None => current.is_some(),
    }
}

impl Picker {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn owns_input(&self, focused: Option<Id>) -> bool {
        self.open || (self.entry.rendered && focused == Some(qa_id("wine-version-open")))
    }

    pub(super) fn input(&mut self, p: Press, focused: Option<Id>) -> Option<bool> {
        let on_entry = focused == Some(qa_id("wine-version-open"));
        if self.open {
            if p == Press::B {
                self.reset();
                return Some(true);
            }
            // Native drawer rows own navigation and activation; do not forward to the web view.
            return Some(false);
        }
        if self.entry.input(p, on_entry) || (on_entry && matches!(p, Press::Move(_) | Press::A)) {
            return Some(true);
        }
        None
    }

    fn refresh(&mut self, f: &mut Frame<'_>, ctx: &egui::Context, app: u32) {
        self.snapshot = None;
        self.custom_wrapper = self.target.as_ref().and_then(|target| custom_wrapper(f, target));
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        let _reader = f.app._rt.spawn_blocking(move || {
            if tx.send(wine_version_snapshot(app)).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &mut Frame<'_>,
        playback: Playback,
        detail: Option<u32>,
    ) -> bool {
        let current = target(f, playback, detail);
        if current != self.target {
            // Drop the old receiver and any pending A press. A result from a different
            // owner/game, even with the same displayed Wine version, cannot be applied here.
            let was_bound = self.target.is_some();
            self.reset();
            self.target = current;
            if was_bound {
                rows.focus.take_press();
                rows.ui.ctx().request_repaint();
                return true;
            }
        }
        let Some(target) = self.target.as_ref() else {
            rows.note(t!(
                "Open an installed game's details, then reopen Wine Cellar."
            ));
            return false;
        };
        let app = target.app;
        let name = format!("{} ({})", target.title, app);
        if !self.open {
            if !self.entry.paint_named(
                rows,
                qa_id("wine-version-open"),
                t!("Wine version"),
                &name,
                false,
            ) {
                return false;
            }
            self.entry = P08Entry::default();
            self.open = true;
            self.refresh(f, rows.ui.ctx(), app);
            rows.ui.ctx().request_repaint();
            return true;
        }
        if rows.button(qa_id("decky-back"), icons::BACK, t!("Back"), "", false) {
            self.reset();
            rows.ui.ctx().request_repaint();
            return true;
        }
        rows.heading(t!("Wine version"));
        rows.caption(&name);
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(Ok(snapshot)) => {
                    self.pending = None;
                    self.snapshot = Some(snapshot);
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.notice = Some(t!("Wine version information is unavailable."));
                }
                Err(TryRecvError::Empty) => {
                    rows.note(t!("Loading…"));
                    return true;
                }
            }
        }
        if let Some(msg) = self.notice {
            rows.note(msg);
        }
        if rows.button(
            qa_id("wine-version-refresh"),
            icons::REFRESH,
            t!("Refresh"),
            "",
            false,
        ) {
            self.notice = None;
            self.refresh(f, rows.ui.ctx(), app);
            return true;
        }
        let Some(snap) = self.snapshot.as_ref() else {
            return true;
        };
        if let Some(host) = snap.host.as_deref() {
            rows.note(&format!("{}: {}", t!("Proton host"), host));
        }
        rows.note(&format!(
            "{}: {}",
            t!("Wine version"),
            snap.current.as_deref().unwrap_or(t!("Not set"))
        ));
        let mut request = None;
        if self.custom_wrapper == Some(true) {
            rows.note(t!("This game's custom launch wrapper prevents Wine version verification. Temporarily remove the wrapper in Properties > Launch Options, or leave the Wine version unset."));
        } else if self.custom_wrapper.is_none() {
            rows.note(t!("Wine version information is unavailable."));
        } else if snap.host.as_deref().is_none_or(str::is_empty) {
            rows.note(t!(
                "Select a Proton host for this game in Compatibility first."
            ));
        } else if snap.available.is_empty() {
            rows.note(t!("No verified Wine version for this Proton host."));
        } else {
            for version in &snap.available {
                if version.is_empty() {
                    continue;
                }
                let selected = snap.current.as_deref() == Some(version.as_str());
                let label = format!("Wine {}", version);
                let hit = rows.button(
                    qa_id("wine-version-select").with((app, version)),
                    icons::CHECK,
                    &label,
                    if selected { t!("Selected") } else { "" },
                    false,
                );
                if hit && !selected {
                    request = Some(Some(version.to_owned()));
                }
            }
        }
        if snap.current.is_some()
            && rows.button(
                qa_id("wine-version-clear").with(app),
                icons::X,
                t!("Clear Wine version"),
                "",
                false,
            )
        {
            request = Some(None);
        }
        if let Some(choice) = request {
            let value = choice.as_deref();
            // A launch option can change while the drawer is open. Do not
            // persist a stale choice; clearing never depends on that option.
            if value.is_some() {
                self.custom_wrapper = custom_wrapper(f, target);
            }
            if !allowed(
                snap.host.as_deref(),
                &snap.available,
                snap.current.as_deref(),
                value,
                self.custom_wrapper,
            ) {
                rows.ui.ctx().request_repaint();
                return true;
            }
            // One explicit native activation, exact snapshot and AppID. The backend
            // revalidates identity/host/artifacts and returns disk readback, not a launch receipt.
            match set_wine_version_constraint(app, snap, value) {
                Ok(new) if new.current.as_deref() == value => {
                    self.snapshot = Some(new);
                    self.notice = Some(t!("Saved"));
                }
                _ => {
                    self.notice = Some(t!(
                        "Wine version was not confirmed. Check the current selection."
                    ));
                    self.refresh(f, rows.ui.ctx(), app);
                }
            }
            rows.ui.ctx().request_repaint();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_game_must_be_unambiguous() {
        assert_eq!(game_id(Playback::Idle, Some(17)), Some(17));
        assert_eq!(game_id(Playback::Steam(17), None), Some(17));
        assert_eq!(game_id(Playback::Steam(17), Some(20)), None);
        assert_eq!(game_id(Playback::Multiple, Some(17)), None);
        assert_eq!(game_id(Playback::Idle, Some(0)), None);
    }
    #[test]
    fn leaving_the_native_page_discards_a_pending_read_and_controller_activation() {
        let (tx, rx) = mpsc::channel();
        let mut picker = Picker {
            open: true,
            pending: Some(rx),
            ..Default::default()
        };
        assert_eq!(picker.input(Press::A, None), Some(false));
        assert_eq!(picker.input(Press::B, None), Some(true));
        assert!(!picker.owns_input(None));
        assert!(
            tx.send(Err(std::io::ErrorKind::Interrupted.into()))
                .is_err()
        );
        assert_eq!(picker.input(Press::A, None), None);
    }
    #[test]
    fn only_versions_from_an_explicit_host_can_be_selected() {
        let versions = vec!["test-version".to_string()];
        let clear = Some(false);
        assert!(!allowed(None, &versions, None, Some("test-version"), clear));
        assert!(!allowed(Some("host-a"), &versions, None, Some("host-a"), clear));
        assert!(!allowed(
            Some("host-a"),
            &versions,
            None,
            Some("other-version"),
            clear
        ));
        assert!(allowed(
            Some("host-a"),
            &versions,
            None,
            Some("test-version"),
            clear
        ));
        assert!(allowed(None, &[], Some("old-version"), None, clear));
        assert!(!allowed(Some("host-a"), &versions, None, None, clear));
    }

    #[test]
    fn custom_wrapper_blocks_setting_but_never_clearing_a_wine_version() {
        let versions = vec![String::from("11.0")];
        for (raw, conflict) in [
            ("custom-launcher %command%", true),
            ("LABEL=demo custom-launcher %COMMAND% --windowed", true),
            ("LABEL=demo %command% --windowed", false),
            ("%command% custom-launcher", false),
            ("--windowed", false),
            ("", false),
        ] {
            let args = client::LaunchArgs::user(raw);
            let status = Some(args.wine_version_has_custom_wrapper());
            assert_eq!(status, Some(conflict));
            assert_eq!(allowed(Some("host"), &versions, None, Some("11.0"), status), !conflict);
            assert!(allowed(None, &[], Some("11.0"), None, status));
            assert_eq!(args.user, raw);
        }
        assert!(!allowed(Some("host"), &versions, None, Some("11.0"), None));
        assert!(allowed(None, &[], Some("11.0"), None, None));
    }
}
