//! Native Wine Cellar subpage. The embedded document never receives a write endpoint.
use super::{DrawerRows, Frame, P08Entry, Plugin, Press, icons, qa_id};
use crate::bigpicture::{Playback, paint, screens};
use client::runtime_config::{
    WineVersionSnapshot, set_wine_version_constraint, wine_version_snapshot,
};
use egui::{Align2, Id, pos2};
use i18n::t;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use ui::widgets as w;

const READ_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    owner: model::SteamId,
    login_epoch: u64,
    playing_revision: u64,
    playback: Playback,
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
    let login_epoch = f.app.state.launch_epoch;
    let playing_revision = f.app.state.playing_revision;
    if owner == 0 || login_epoch == 0 || f.app.demo || f.app.state.phase != client::state::Phase::LoggedIn {
        return None;
    }
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        if ctx.state.steam_id != owner
            || ctx.state.launch_epoch != login_epoch
            || ctx.state.playing_revision != playing_revision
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
            login_epoch,
            playing_revision,
            playback,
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
        (ctx.state.steam_id == target.owner
            && ctx.state.launch_epoch == target.login_epoch
            && ctx.state.playing_revision == target.playing_revision
            && ctx.state.phase == client::state::Phase::LoggedIn
            && lib.visible_to_plugins(target.app))
            .then(|| lib.launch_args_for(target.app).wine_version_has_custom_wrapper())
    }).flatten()
}

pub(super) fn is_dashboard(plugin: &Plugin) -> bool {
    plugin.name == "Wine Cellar"
        && plugin.version.as_deref() == Some("0.1.7")
        && super::local_bridge::is_declared_plugin(plugin)
}

struct PendingRead {
    rx: Receiver<std::io::Result<WineVersionSnapshot>>,
    started: Instant,
}

impl PendingRead {
    fn poll_at(&self, now: Instant) -> Result<std::io::Result<WineVersionSnapshot>, TryRecvError> {
        if now.saturating_duration_since(self.started) >= READ_TIMEOUT {
            // A late completion is as unusable as a dropped reader. The next
            // explicit Refresh creates a different receiver and gesture scope.
            Err(TryRecvError::Disconnected)
        } else {
            self.rx.try_recv()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteNotice {
    Saved,
    Unconfirmed,
}

impl WriteNotice {
    fn text(self) -> &'static str {
        match self {
            Self::Saved => t!("Saved"),
            Self::Unconfirmed => t!("Wine version was not confirmed. Check the current selection."),
        }
    }
}

// A picker row's identity, not its index in the next version list.
enum ReadFocus {
    Refresh,
    Clear { saved: String },
    Version {
        witness: WineVersionSnapshot,
        version: String,
    },
}

#[derive(Default)]
pub(super) struct Picker {
    target: Option<Target>,
    entry: P08Entry,
    open: bool,
    snapshot: Option<WineVersionSnapshot>,
    custom_wrapper: Option<bool>,
    pending: Option<PendingRead>,
    read_failed: bool,
    write_notice: Option<WriteNotice>,
    // An egui pointer release or controller A from one visit/read must never
    // activate a newly painted row with the same AppID and text.
    generation: u64,
    return_pending: bool,
    focus_body: bool,
    read_focus: Option<ReadFocus>,
}

fn nonblank(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn format_version_status(verified: Option<&str>, current: Option<&str>) -> String {
    match (verified, current) {
        (Some(version), _) => version.to_owned(),
        (None, Some(saved)) if nonblank(saved) => format!("{} ({saved})", t!("Unavailable")),
        (None, Some(_)) => t!("Unavailable").to_owned(),
        (None, None) => t!("Not set").to_owned(),
    }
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
                && nonblank(value)
                && host.is_some_and(nonblank)
                && current != Some(value)
                && available.iter().any(|known| known == value)
        }
        None => current.is_some(),
    }
}

// A version string and the public Proton key can both survive reinstalling
// the carrier. Reacquire the old row only under the same full backend witness.
fn witnessed_version<T: PartialEq>(
    original: &T,
    refreshed: &T,
    version: &str,
    available: &[String],
    custom_wrapper: Option<bool>,
) -> bool {
    original == refreshed
        && custom_wrapper == Some(false)
        && nonblank(version)
        && available.iter().any(|known| known == version)
}

fn verified_arm64_carrier(host: Option<&str>, available: &[String]) -> bool {
    // The backend only fills available from an inspected ARM64 payload with
    // a registered, explicit host. A display name alone proves neither fact.
    host.is_some_and(nonblank) && available.iter().any(|version| nonblank(version))
}

fn verified_selection<'a>(
    current: Option<&'a str>,
    host: Option<&str>,
    available: &[String],
    custom_wrapper: Option<bool>,
) -> Option<&'a str> {
    current.filter(|saved| {
        custom_wrapper == Some(false)
            && verified_arm64_carrier(host, available)
            && nonblank(saved)
            && available.iter().any(|version| version.as_str() == *saved)
    })
}

// The normal drawer tile is retained for text that fits. Long releases must
// stay distinguishable (including their trailing patch number) on narrow QAMs.
fn version_button(rows: &mut DrawerRows<'_>, id: Id, label: &str, selected: bool) -> bool {
    let s = rows.s;
    let p = rows.ui.painter();
    let color = rows.theme.text;
    let width = rows.span.span();
    let pad = if rows.open_style { 18.0 * s } else { 16.0 * s };
    let value = if selected { t!("Selected") } else { "" };
    let value_width = paint::text_width(p, value, w::font_medium(18.0 * s));
    let label_width = paint::text_width(p, label, w::font_semibold(20.5 * s));
    if value_width <= width * 0.36
        && label_width <= (width - (2.0 * pad + 48.0 * s) - value_width).max(0.0)
    {
        return rows.button(id, icons::CHECK, label, value, false);
    }
    let text = if selected { format!("{label} · {value}") } else { label.to_owned() };
    let available = (width - 2.0 * pad - 36.0 * s).max(1.0);
    let mut job = egui::text::LayoutJob::simple(text.clone(), w::font_semibold(20.5 * s), color, available);
    job.wrap.break_anywhere = true;
    let galley = p.layout_job(job);
    let base: f32 = if rows.open_style { 56.0 } else { 50.0 };
    let rect = rows.next_rect(base.max(galley.size().y / s + 20.0));
    let hit = rows.tile(id, rect);
    let p = rows.ui.painter();
    p.text(pos2(rect.left() + pad, rect.center().y), Align2::LEFT_CENTER, icons::CHECK, w::font(23.0 * s), color);
    paint::line_galley(p, pos2(rect.left() + pad + 36.0 * s, rect.center().y),
        Align2::LEFT_CENTER, &text, galley, color);
    hit.activated
}

impl Picker {
    fn row_id(&self, name: &str) -> Id {
        qa_id(name).with(self.generation)
    }

    pub(super) fn reset(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self { generation, ..Default::default() };
    }

    fn close(&mut self) {
        self.reset();
        self.return_pending = true;
    }

    pub(super) fn owns_input(&self, focused: Option<Id>) -> bool {
        self.return_pending || self.open
            || (self.entry.rendered && focused == Some(self.row_id("wine-version-open")))
    }

    pub(super) fn input(&mut self, p: Press, focused: Option<Id>) -> Option<bool> {
        let on_entry = focused == Some(self.row_id("wine-version-open"));
        if self.return_pending && matches!(p, Press::A | Press::B | Press::Move(_)) {
            return Some(true);
        }
        if self.open {
            if p == Press::B {
                self.close();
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

    fn begin_read(&mut self, pending: PendingRead) {
        self.generation = self.generation.wrapping_add(1);
        self.focus_body = true;
        self.read_focus = None;
        self.snapshot = None;
        self.read_failed = false;
        // A fresh read cannot prove what happened to the previous write.
        // In particular, a failed save can be a failed readback after persistence.
        if self.write_notice == Some(WriteNotice::Saved) {
            self.write_notice = None;
        }
        self.pending = Some(pending);
    }

    fn poll_read(&mut self, now: Instant) -> Option<Duration> {
        let pending = self.pending.as_ref()?;
        match pending.poll_at(now) {
            Ok(Ok(snapshot)) => {
                self.pending = None;
                self.snapshot = Some(snapshot);
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                self.pending = None;
                self.read_failed = true;
            }
            Err(TryRecvError::Empty) => {
                let elapsed = now.saturating_duration_since(pending.started);
                return Some(READ_TIMEOUT.saturating_sub(elapsed));
            }
        }
        None
    }

    fn resolved_read_focus(
        &self,
        app: u32,
        wanted: &ReadFocus,
        snap: &WineVersionSnapshot,
    ) -> Id {
        match wanted {
            ReadFocus::Clear { saved } if snap.current.as_deref() == Some(saved.as_str()) => {
                self.row_id("wine-version-clear").with(app)
            }
            ReadFocus::Version { witness, version }
                if verified_arm64_carrier(snap.host.as_deref(), &snap.available)
                    && witnessed_version(
                        witness, snap, version, &snap.available, self.custom_wrapper,
                    ) =>
            {
                let host = snap.host.as_deref().filter(|h| nonblank(h));
                self.row_id("wine-version-select").with((app, host, version.as_str()))
            }
            _ => self.row_id("wine-version-refresh"),
        }
    }

    fn take_read_focus(&mut self, app: u32) -> Option<Id> {
        if self.pending.is_some() {
            return None;
        }
        let wanted = self.read_focus.take()?;
        Some(match self.snapshot.as_ref() {
            Some(snap) => self.resolved_read_focus(app, &wanted, snap),
            None => self.row_id("wine-version-refresh"),
        })
    }

    fn refresh(
        &mut self, f: &mut Frame<'_>, ctx: &egui::Context, app: u32, wanted: Option<ReadFocus>,
    ) {
        self.custom_wrapper = self.target.as_ref().and_then(|target| custom_wrapper(f, target));
        let (tx, rx) = mpsc::channel();
        self.begin_read(PendingRead {
            rx,
            started: Instant::now(),
        });
        self.read_focus = wanted;
        let ctx = ctx.clone();
        let _reader = f.app._rt.spawn_blocking(move || {
            if tx.send(wine_version_snapshot(app)).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    /// Synchronize target binding. Returns `(return_early, consume_press)`.
    /// Preserves the return press fence across `close()` -> same-game rebind.
    fn reconcile_target(&mut self, current: Option<Target>) -> (bool, bool) {
        if current != self.target {
            // Drop the old receiver and any pending A press. A result from a different
            // owner/game, even with the same displayed Wine version, cannot be applied here.
            let was_bound = self.target.is_some();
            let was_returning = self.return_pending;
            self.reset();
            self.target = current;
            if was_bound {
                self.return_pending = true;
                return (true, true);
            }
            if was_returning {
                return (false, true);
            }
        }
        if self.return_pending {
            self.return_pending = false;
            return (false, true);
        }
        (false, false)
    }

    pub(super) fn show(
        &mut self,
        rows: &mut DrawerRows<'_>,
        f: &mut Frame<'_>,
        playback: Playback,
        detail: Option<u32>,
    ) -> bool {
        let current = target(f, playback, detail);
        let (return_early, consume_press) = self.reconcile_target(current);
        if consume_press {
            rows.focus.take_press();
        }
        if return_early {
            rows.ui.ctx().request_repaint();
            return true;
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
            let entry_id = self.row_id("wine-version-open");
            if !self.entry.paint_named(
                rows,
                entry_id,
                t!("Wine version"),
                &name,
                false,
            ) {
                return false;
            }
            self.entry = P08Entry::default();
            self.open = true;
            self.refresh(f, rows.ui.ctx(), app, None);
            rows.ui.ctx().request_repaint();
            return true;
        }
        let back_id = self.row_id("decky-back");
        let wait = self.poll_read(Instant::now());
        if let Some(id) = self.take_read_focus(app) {
            self.focus_body = false;
            // A press queued while the old list was visible or the new one
            // was loading cannot activate a row on the restoration frame.
            rows.focus.take_press();
            rows.focus.redirect_direction(id);
        } else if std::mem::take(&mut self.focus_body) {
            rows.focus.take_press();
            rows.focus.redirect_direction(back_id);
        }
        if rows.button(back_id, icons::BACK, t!("Back"), "", false) {
            self.close();
            rows.ui.ctx().request_repaint();
            return true;
        }
        rows.heading(t!("Wine version"));
        rows.note(&name);
        if let Some(notice) = self.write_notice {
            rows.note(notice.text());
        }
        if self.read_failed {
            rows.note(t!("Wine version information is unavailable."));
        }
        if let Some(wait) = wait {
            rows.ui.ctx().request_repaint_after(wait);
            rows.note(t!("Loading…"));
            return true;
        }
        if rows.button(
            self.row_id("wine-version-refresh"),
            icons::REFRESH,
            t!("Refresh"),
            "",
            false,
        ) {
            self.refresh(f, rows.ui.ctx(), app, Some(ReadFocus::Refresh));
            return true;
        }
        let Some(snap) = self.snapshot.as_ref() else {
            return true;
        };
        let host = snap.host.as_deref().filter(|h| nonblank(h));
        let current = snap.current.as_deref();
        let verified = verified_selection(current, host, &snap.available, self.custom_wrapper);
        if let Some(host) = host {
            if verified_arm64_carrier(Some(host), &snap.available) {
                rows.note(&format!("{}: {} (ARM64)", t!("Proton host"), host));
            } else {
                // This is the configured key, not proof that its current
                // payload was found or is eligible as the native carrier.
                rows.note(&format!("{}: {}", t!("Proton host"), host));
            }
        }
        let version_status = format_version_status(verified, current);
        rows.note(&format!("{}: {}", t!("Wine version"), version_status));
        let mut request = None;
        if current.is_some()
            && verified.is_none()
            && self.write_notice != Some(WriteNotice::Unconfirmed)
        {
            rows.note(t!("Wine version was not confirmed. Check the current selection."));
        }
        if self.custom_wrapper == Some(true) {
            rows.note(t!("This game's custom launch wrapper prevents Wine version verification. Temporarily remove the wrapper in Properties > Launch Options, or leave the Wine version unset."));
        } else if self.custom_wrapper.is_none() {
            rows.note(t!("Wine version information is unavailable."));
        } else if host.is_none() {
            rows.note(t!(
                "Select a Proton host for this game in Compatibility first."
            ));
        } else if !snap.available.iter().any(|version| nonblank(version)) {
            rows.note(t!("No verified Wine version for this Proton host."));
        } else {
            let mut seen = std::collections::HashSet::new();
            for version in &snap.available {
                if !nonblank(version) || !seen.insert(version.as_str()) {
                    continue;
                }
                let selected = verified == Some(version.as_str());
                let label = format!("Wine {}", version);
                let hit = version_button(
                    rows,
                    self.row_id("wine-version-select").with((app, host, version.as_str())),
                    &label,
                    selected,
                );
                if hit && !selected {
                    request = Some(Some(version.to_owned()));
                }
            }
        }
        if snap.current.is_some()
            && rows.button(
                self.row_id("wine-version-clear").with(app),
                icons::X,
                t!("Clear Wine version"),
                "",
                false,
            )
        {
            request = Some(None);
        }
        if let Some(choice) = request {
            let Some(target) = self.target.as_ref() else { return false; };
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
            // Recheck the same owner, login generation, running-game revision,
            // detail and installed/visible game at the point of activation.
            // A stale press must never edit another session's local config.
            if self::target(f, playback, detail).as_ref() != Some(target) {
                self.close();
                rows.focus.take_press();
                rows.ui.ctx().request_repaint();
                return true;
            }
            // One explicit native activation, exact snapshot and AppID. The backend
            // revalidates identity/host/artifacts and returns disk readback, not a launch receipt.
            match set_wine_version_constraint(app, snap, value) {
                Ok(new) if new.current.as_deref() == value => {
                    self.snapshot = Some(new);
                    self.write_notice = Some(WriteNotice::Saved);
                    if value.is_none() {
                        // Clear disappeared; retire the old input IDs and
                        // focus the unchanged recovery action, not a version.
                        self.generation = self.generation.wrapping_add(1);
                        self.read_focus = Some(ReadFocus::Refresh);
                    }
                }
                _ => {
                    self.write_notice = Some(WriteNotice::Unconfirmed);
                    let wanted = match value {
                        Some(version) => ReadFocus::Version {
                            witness: snap.clone(),
                            version: version.to_owned(),
                        },
                        None => snap.current.clone().map_or(ReadFocus::Refresh, |saved| {
                            ReadFocus::Clear { saved }
                        }),
                    };
                    self.refresh(f, rows.ui.ctx(), app, Some(wanted));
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
            pending: Some(PendingRead { rx, started: Instant::now() }),
            ..Default::default()
        };
        assert_eq!(picker.input(Press::A, None), Some(false));
        assert_eq!(picker.input(Press::B, None), Some(true));
        // Before the opener is repainted, no new A may fall through into
        // the old web page or a replacing native row.
        assert!(picker.owns_input(None));
        assert!(
            tx.send(Err(std::io::ErrorKind::Interrupted.into()))
                .is_err()
        );
        assert_eq!(picker.input(Press::A, None), Some(true));
        picker.return_pending = false;
        assert_eq!(picker.input(Press::A, None), None);
    }
    #[test]
    fn same_owner_and_game_in_new_session_or_playback_are_new_targets() {
        let original = Target { owner: 17, login_epoch: 3, playing_revision: 5,
            playback: Playback::Steam(31), app: 31, title: "Synthetic title".into() };
        let new_login = Target { login_epoch: 4, ..original.clone() };
        let replay = Target { playing_revision: 6, ..original.clone() };
        let stopped = Target { playback: Playback::Idle, ..original.clone() };
        assert_ne!(original, new_login);
        assert_ne!(original, replay);
        assert_ne!(original, stopped);
    }

    #[test]
    fn retired_view_ids_and_press_cannot_reopen_the_replacing_view() {
        let mut picker = Picker::default();
        let opener = picker.row_id("wine-version-open");
        let version = picker.row_id("wine-version-select");
        picker.close();
        assert_ne!(opener, picker.row_id("wine-version-open"));
        assert_ne!(version, picker.row_id("wine-version-select"));
        assert_eq!(picker.input(Press::A, Some(opener)), Some(true));
        picker.return_pending = false;
        assert_eq!(picker.input(Press::A, Some(opener)), None);
        assert_eq!(picker.input(Press::A, Some(picker.row_id("wine-version-open"))), Some(true));
    }

    #[test]
    fn pending_read_rejects_late_completion_at_exact_timeout() {
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        let pending = PendingRead { rx, started: start };
        assert!(matches!(pending.poll_at(start), Err(TryRecvError::Empty)));
        tx.send(Err(std::io::ErrorKind::Interrupted.into())).unwrap();
        assert!(matches!(pending.poll_at(start + READ_TIMEOUT), Err(TryRecvError::Disconnected)));
        // A reply received before the deadline retains the actual error;
        // no success is manufactured from a completion or from timeout.
        assert!(matches!(pending.poll_at(start + READ_TIMEOUT - Duration::from_millis(1)),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted));
    }

    #[test]
    fn w52_wine_picker_keeps_unconfirmed_write_during_refresh_error_and_timeout() {
        let mut picker = Picker {
            open: true,
            write_notice: Some(WriteNotice::Unconfirmed),
            ..Default::default()
        };
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        picker.begin_read(PendingRead { rx, started: now });
        assert_eq!(picker.poll_read(now), Some(READ_TIMEOUT));
        assert_eq!(picker.write_notice, Some(WriteNotice::Unconfirmed));

        tx.send(Err(std::io::ErrorKind::Interrupted.into())).unwrap();
        assert_eq!(picker.poll_read(now), None);
        assert!(picker.read_failed);
        assert!(picker.snapshot.is_none());
        assert_eq!(picker.write_notice, Some(WriteNotice::Unconfirmed));

        let (tx, rx) = mpsc::channel();
        picker.begin_read(PendingRead { rx, started: now });
        assert!(!picker.read_failed);
        assert_eq!(picker.poll_read(now + READ_TIMEOUT), None);
        assert!(picker.read_failed);
        assert!(tx.send(Err(std::io::ErrorKind::Interrupted.into())).is_err());
        assert_eq!(picker.write_notice, Some(WriteNotice::Unconfirmed));
        assert_eq!(picker.input(Press::B, None), Some(true));
        assert_eq!(picker.write_notice, None);
        assert!(!picker.read_failed);
        assert!(picker.return_pending);
    }

    #[test]
    fn w52_wine_picker_refresh_does_not_claim_a_previous_save() {
        let mut picker = Picker {
            write_notice: Some(WriteNotice::Saved),
            ..Default::default()
        };
        let (_tx, rx) = mpsc::channel();
        let now = Instant::now();
        picker.begin_read(PendingRead { rx, started: now });
        assert_eq!(picker.write_notice, None);
        assert_eq!(picker.poll_read(now), Some(READ_TIMEOUT));
    }

    #[test]
    fn w52_wine_picker_restores_only_the_same_verified_carrier() {
        // Synthetic private artifact stamps: public host/version labels alone
        // do not tell a refresh whether the same registration still exists.
        let old = ("host-a", "11.0", 101);
        let versions = vec!["12.1".to_owned(), "11.0".to_owned()];
        assert!(witnessed_version(&old, &old, "11.0", &versions, Some(false)));
        assert!(!witnessed_version(&old, &("host-a", "11.0", 102), "11.0", &versions, Some(false)));
        assert!(!witnessed_version(&old, &("host-b", "11.0", 101), "11.0", &versions, Some(false)));
        assert!(!witnessed_version(&old, &old, "11.0", &versions[..1], Some(false)));
        assert!(!witnessed_version(&old, &old, "11.0", &versions, Some(true)));
    }

    #[test]
    fn old_wine_preference_is_not_a_verified_selection_or_architecture() {
        let versions = vec!["11.0".to_owned()];
        assert!(!verified_arm64_carrier(Some("same-aarch64-name"), &[]));
        assert!(!verified_arm64_carrier(None, &versions));
        assert!(verified_arm64_carrier(Some("explicit-host"), &versions));
        assert_eq!(verified_selection(Some("10.1"), Some("explicit-host"), &versions, Some(false)), None);
        assert_eq!(verified_selection(Some("11.0"), Some("explicit-host"), &[], Some(false)), None);
        assert_eq!(verified_selection(Some("11.0"), Some("explicit-host"), &versions, Some(true)), None);
        assert_eq!(verified_selection(Some("11.0"), Some("explicit-host"), &versions, Some(false)), Some("11.0"));
    }

    #[test]
    fn w52_wine_picker_does_not_retarget_while_loading_or_preserve_a_failed_read() {
        let mut picker = Picker::default();
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        let old = picker.row_id("wine-version-refresh");
        picker.begin_read(PendingRead { rx, started: now });
        picker.read_focus = Some(ReadFocus::Clear { saved: "11.0".into() });
        assert_eq!(picker.take_read_focus(17), None);
        tx.send(Err(std::io::ErrorKind::Interrupted.into())).unwrap();
        assert_eq!(picker.poll_read(now), None);
        let refresh = picker.row_id("wine-version-refresh");
        assert_ne!(old, refresh);
        assert_eq!(picker.take_read_focus(17), Some(refresh));
        assert_eq!(picker.take_read_focus(17), None);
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

    #[test]
    fn w53_wine_picker_close_preserves_return_press_fence_and_game_switch_retires_state() {
        let game_a = Target {
            owner: 17,
            login_epoch: 3,
            playing_revision: 5,
            playback: Playback::Idle,
            app: 101,
            title: "Synthetic Game A".into(),
        };
        let game_b = Target {
            app: 202,
            title: "Synthetic Game B".into(),
            ..game_a.clone()
        };

        // Terminal Back/Cancel inside subpage must still consume any queued press
        // when the same game rebinds on the return frame.
        let mut picker = Picker {
            target: Some(game_a.clone()),
            open: true,
            read_failed: true,
            write_notice: Some(WriteNotice::Unconfirmed),
            ..Default::default()
        };
        picker.close();
        assert!(picker.return_pending);
        assert!(picker.target.is_none());
        assert_eq!(picker.reconcile_target(Some(game_a.clone())), (false, true));
        assert!(!picker.return_pending);
        assert!(!picker.open);
        assert_eq!(picker.target.as_ref(), Some(&game_a));
        assert_eq!(picker.reconcile_target(Some(game_a.clone())), (false, false));

        // Switching from Game A to Game B retires any in-flight read and
        // consumes press on both the retirement frame and the repaint frame.
        let (tx, rx) = mpsc::channel();
        picker.open = true;
        picker.pending = Some(PendingRead { rx, started: Instant::now() });
        assert_eq!(picker.reconcile_target(Some(game_b.clone())), (true, true));
        assert!(tx.send(Err(std::io::ErrorKind::Interrupted.into())).is_err());
        assert!(!picker.open);
        assert_eq!(picker.target.as_ref(), Some(&game_b));
        assert!(picker.return_pending);
        assert_eq!(picker.reconcile_target(Some(game_b.clone())), (false, true));
        assert!(!picker.return_pending);
    }

    #[test]
    fn w53_wine_picker_rejects_blank_or_control_host_and_versions_and_formats_status() {
        let blank_versions = vec!["   ".to_owned(), "\t\n".to_owned(), "\u{0007}".to_owned()];
        let valid_versions = vec!["11.0".to_owned()];

        assert!(!verified_arm64_carrier(Some("   "), &valid_versions));
        assert!(!verified_arm64_carrier(Some("host\n"), &valid_versions));
        assert!(!verified_arm64_carrier(Some("explicit-host"), &blank_versions));
        assert_eq!(
            verified_selection(Some("   "), Some("explicit-host"), &blank_versions, Some(false)),
            None
        );
        assert!(!allowed(
            Some("   "),
            &valid_versions,
            None,
            Some("11.0"),
            Some(false)
        ));
        assert!(!allowed(
            Some("explicit-host"),
            &blank_versions,
            None,
            Some("   "),
            Some(false)
        ));
        assert!(!witnessed_version(
            &1_u8,
            &1_u8,
            "   ",
            &blank_versions,
            Some(false)
        ));

        // Corrupt/blank persisted values show "Unavailable" (not "Unavailable ()")
        // while still allowing explicit Clear.
        assert_eq!(format_version_status(None, Some("   ")), t!("Unavailable"));
        assert_eq!(format_version_status(None, Some("")), t!("Unavailable"));
        assert_eq!(format_version_status(None, Some("10.0")), format!("{} (10.0)", t!("Unavailable")));
        assert_eq!(format_version_status(Some("11.0"), Some("11.0")), "11.0");
        assert_eq!(format_version_status(None, None), t!("Not set"));
        assert!(allowed(None, &[], Some("   "), None, Some(false)));
    }
}
