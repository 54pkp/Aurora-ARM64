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
// A registration can change without publishing a preference notification.
// Recheck only while this picker is visible; never read the file on a UI frame.
const RECHECK_AFTER: Duration = Duration::from_secs(5);
const WITNESS_LIFETIME: Duration = Duration::from_secs(10);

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

struct ReadReceipt {
    snapshot: WineVersionSnapshot,
    checked_at: Instant,
}

struct PendingRead {
    rx: Receiver<std::io::Result<ReadReceipt>>,
    started: Instant,
    preferences: u64,
    recheck: bool,
}

impl PendingRead {
    #[cfg(test)]
    fn foreground(
        rx: Receiver<std::io::Result<ReadReceipt>>,
        started: Instant,
        preferences: u64,
    ) -> Self {
        Self { rx, started, preferences, recheck: false }
    }

    fn poll_at(&self, now: Instant) -> Result<std::io::Result<ReadReceipt>, TryRecvError> {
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
    checked_at: Option<Instant>,
    preferences: Option<u64>,
    // A retired value is shown only as Unavailable; it grants no row/action.
    unverified_saved: Option<String>,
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

fn admits_read<T: PartialEq>(
    shown: Option<&T>,
    receipt: &T,
    recheck: bool,
    started_preferences: u64,
    live_preferences: u64,
) -> bool {
    started_preferences == live_preferences && (!recheck || shown == Some(receipt))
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

// Focus only: an unconfirmed write may already have changed the saved value,
// and list order/membership is not carrier identity. Match the still-visible
// row and compare every other field (including private registration, app and
// session evidence). The exact snapshot is still required for every save.
fn same_version_for_focus(
    previous: &WineVersionSnapshot,
    refreshed: &WineVersionSnapshot,
    version: &str,
    custom_wrapper: Option<bool>,
) -> bool {
    if !previous.available.iter().any(|row| row == version) {
        return false;
    }
    let mut identity = previous.clone();
    identity.current.clone_from(&refreshed.current);
    identity.available.clone_from(&refreshed.available);
    witnessed_version(&identity, refreshed, version, &refreshed.available, custom_wrapper)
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

// Only exact versions from the current verified snapshot reach the picker.
fn version_rows<'a>(
    available: &'a [String],
    verified: Option<&'a str>,
) -> impl Iterator<Item = (&'a str, String, bool)> + 'a {
    let mut seen = std::collections::HashSet::new();
    available.iter().map(String::as_str)
        .filter(move |version| nonblank(version) && seen.insert(*version))
        .map(move |version| (version, format!("Wine {version}"), verified == Some(version)))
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
        self.unverified_saved = self.snapshot.take().and_then(|s| s.current)
            .or_else(|| self.unverified_saved.take());
        self.checked_at = None;
        self.preferences = Some(pending.preferences);
        self.read_failed = false;
        // A fresh read cannot prove what happened to the previous write.
        // In particular, a failed save can be a failed readback after persistence.
        if self.write_notice == Some(WriteNotice::Saved) {
            self.write_notice = None;
        }
        self.pending = Some(pending);
    }

    fn retire_read(&mut self, saved: Option<String>) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
        self.snapshot = None;
        self.checked_at = None;
        self.preferences = None;
        self.unverified_saved = saved;
        self.read_failed = true;
        self.focus_body = false;
        self.read_focus = Some(ReadFocus::Refresh);
        if self.write_notice == Some(WriteNotice::Saved) {
            self.write_notice = None;
        }
    }

    fn read_is_current(&self, now: Instant, preferences: u64) -> bool {
        self.preferences.is_none_or(|observed| observed == preferences)
            && self.checked_at.is_none_or(|checked| {
                now.saturating_duration_since(checked) < WITNESS_LIFETIME
            })
    }

    fn forget_if_stale(&mut self, now: Instant, preferences: u64) {
        if !self.read_is_current(now, preferences) {
            let saved = self.snapshot.as_ref().and_then(|s| s.current.clone())
                .or_else(|| self.unverified_saved.take());
            self.retire_read(saved);
        }
    }

    fn publish_read(&mut self, snapshot: WineVersionSnapshot, at: Instant, preferences: u64) {
        self.snapshot = Some(snapshot);
        self.checked_at = Some(at);
        self.preferences = Some(preferences);
        self.unverified_saved = None;
        self.read_failed = false;
    }

    fn poll_read(&mut self, now: Instant, preferences: u64) -> Option<Duration> {
        if self.preferences.is_some_and(|observed| observed != preferences) {
            self.forget_if_stale(now, preferences);
        }
        let Some(pending) = self.pending.as_ref() else {
            self.forget_if_stale(now, preferences);
            return None;
        };
        let result = pending.poll_at(now);
        let recheck = pending.recheck;
        let started_preferences = pending.preferences;
        let started = pending.started;
        match result {
            Ok(Ok(ReadReceipt { snapshot, checked_at })) => {
                self.pending = None;
                if admits_read(
                    self.snapshot.as_ref(), &snapshot, recheck, started_preferences, preferences,
                ) && now.saturating_duration_since(checked_at) < WITNESS_LIFETIME {
                    // A late paint does not renew the worker's witness lease.
                    self.publish_read(snapshot, checked_at, preferences);
                } else {
                    // A valid read of a *different* registration is not a
                    // replacement consent. Present the saved value as unverified.
                    self.retire_read(snapshot.current);
                }
            }
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {
                self.pending = None;
                if recheck {
                    let saved = self.snapshot.as_ref().and_then(|s| s.current.clone());
                    self.retire_read(saved);
                } else {
                    self.preferences = None;
                    self.read_failed = true;
                }
            }
            Err(TryRecvError::Empty) => {
                if !recheck {
                    let elapsed = now.saturating_duration_since(started);
                    return Some(READ_TIMEOUT.saturating_sub(elapsed));
                }
            }
        }
        // A same-generation recheck that already completed can renew an
        // unchanged witness before a late frame retires the previous lease.
        self.forget_if_stale(now, preferences);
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
                    && same_version_for_focus(witness, snap, version, self.custom_wrapper) =>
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

    fn start_read(
        f: &mut Frame<'_>, ctx: &egui::Context, app: u32, recheck: bool,
    ) -> PendingRead {
        let (tx, rx) = mpsc::channel();
        let preferences = client::preferences_revision();
        let started = Instant::now();
        let ctx = ctx.clone();
        let _reader = f.app._rt.spawn_blocking(move || {
            let receipt = wine_version_snapshot(app).map(|snapshot| ReadReceipt {
                snapshot,
                checked_at: Instant::now(),
            });
            if tx.send(receipt).is_ok() {
                ctx.request_repaint();
            }
        });
        PendingRead { rx, started, preferences, recheck }
    }

    fn refresh(
        &mut self, f: &mut Frame<'_>, ctx: &egui::Context, app: u32, wanted: Option<ReadFocus>,
    ) {
        self.custom_wrapper = self.target.as_ref().and_then(|target| custom_wrapper(f, target));
        self.refresh_with(wanted, || Self::start_read(f, ctx, app, false));
    }

    fn refresh_with(&mut self, wanted: Option<ReadFocus>, start: impl FnOnce() -> PendingRead) {
        // Even with unchanged preferences, the old scan may have read before
        // the update. Drop its receiver before starting the new witness/timeout.
        self.pending = None;
        self.begin_read(start());
        self.read_focus = wanted;
    }

    fn maintain_witness(&mut self, f: &mut Frame<'_>, ctx: &egui::Context, app: u32, now: Instant) {
        let Some(checked) = self.checked_at else { return; };
        let age = now.saturating_duration_since(checked);
        if self.pending.is_none() && age >= RECHECK_AFTER {
            self.pending = Some(Self::start_read(f, ctx, app, true));
        }
        let deadline = if self.pending.is_some() { WITNESS_LIFETIME } else { RECHECK_AFTER };
        ctx.request_repaint_after(deadline.saturating_sub(age));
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
        let now = Instant::now();
        let preferences = client::preferences_revision();
        let wait = self.poll_read(now, preferences);
        self.forget_if_stale(now, client::preferences_revision());
        self.maintain_witness(f, rows.ui.ctx(), app, now);
        let back_id = self.row_id("decky-back");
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
        if let Some(wait) = wait.filter(|_| self.pending.is_some()) {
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
            if let Some(saved) = self.unverified_saved.as_deref() {
                rows.note(&format!(
                    "{}: {}", t!("Wine version"), format_version_status(None, Some(saved)),
                ));
            }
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
            for (version, label, selected) in version_rows(&snap.available, verified) {
                let hit = version_button(
                    rows,
                    self.row_id("wine-version-select").with((app, host, version)),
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
            if !self.read_is_current(Instant::now(), client::preferences_revision()) {
                let saved = snap.current.clone();
                self.retire_read(saved);
                rows.focus.take_press();
                rows.ui.ctx().request_repaint();
                return true;
            }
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
            let checked_at = Instant::now();
            match set_wine_version_constraint(app, snap, value) {
                Ok(new) if new.current.as_deref() == value => {
                    // Any pending passive reply predates this explicit edit.
                    self.pending = None;
                    self.publish_read(new, checked_at, client::preferences_revision());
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
            pending: Some(PendingRead::foreground(rx, Instant::now(), 0)),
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
        let pending = PendingRead::foreground(rx, start, 0);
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
        picker.begin_read(PendingRead::foreground(rx, now, 0));
        assert_eq!(picker.poll_read(now, 0), Some(READ_TIMEOUT));
        assert_eq!(picker.write_notice, Some(WriteNotice::Unconfirmed));

        tx.send(Err(std::io::ErrorKind::Interrupted.into())).unwrap();
        assert_eq!(picker.poll_read(now, 0), None);
        assert!(picker.read_failed);
        assert!(picker.snapshot.is_none());
        assert_eq!(picker.write_notice, Some(WriteNotice::Unconfirmed));

        let (tx, rx) = mpsc::channel();
        picker.begin_read(PendingRead::foreground(rx, now, 0));
        assert!(!picker.read_failed);
        assert_eq!(picker.poll_read(now + READ_TIMEOUT, 0), None);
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
        picker.begin_read(PendingRead::foreground(rx, now, 0));
        assert_eq!(picker.write_notice, None);
        assert_eq!(picker.poll_read(now, 0), Some(READ_TIMEOUT));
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
    fn w53_wine_version_retires_visible_witness_on_same_game_host_change() {
        let now = Instant::now();
        let target = Target {
            owner: 17,
            login_epoch: 3,
            playing_revision: 5,
            playback: Playback::Idle,
            app: 31,
            title: "Synthetic title".into(),
        };
        let mut picker = Picker { target: Some(target.clone()), open: true, ..Default::default() };
        let old_select = picker.row_id("wine-version-select");
        let a = ("host-a", "11.0", 101);
        let reinstalled_a = ("host-a", "11.0", 102);
        let b = ("host-b", "11.0", 103);

        // Unchanged background evidence accepts without advancing row IDs/focus.
        assert!(admits_read(Some(&a), &a, true, 7, 7));
        assert_eq!(picker.reconcile_target(Some(target.clone())), (false, false));
        assert_eq!(picker.row_id("wine-version-select"), old_select);
        assert!(picker.take_read_focus(target.app).is_none());

        // The same game/name/release is not necessarily the same registration,
        // and a queued first receipt cannot survive a preference transition.
        assert!(!admits_read(Some(&a), &reinstalled_a, true, 7, 7));
        assert!(!admits_read(Some(&a), &b, true, 7, 8));
        assert!(!admits_read(None, &a, false, 7, 8));

        picker.checked_at = Some(now);
        picker.preferences = Some(7);
        picker.unverified_saved = Some("11.0".into());
        picker.write_notice = Some(WriteNotice::Saved);
        picker.forget_if_stale(now + RECHECK_AFTER, 7);
        assert_eq!(picker.row_id("wine-version-select"), old_select);
        picker.forget_if_stale(now + RECHECK_AFTER, 8);
        assert_eq!(picker.target.as_ref(), Some(&target));
        assert!(picker.open && picker.read_failed && picker.snapshot.is_none());
        assert_eq!(picker.unverified_saved.as_deref(), Some("11.0"));
        assert_eq!(picker.write_notice, None);
        assert_ne!(picker.row_id("wine-version-select"), old_select);
        assert_eq!(picker.take_read_focus(target.app), Some(picker.row_id("wine-version-refresh")));
        assert!(picker.take_read_focus(target.app).is_none());

        // A same-visit pending A read is dropped (not retargeted to B).
        let (tx, rx) = mpsc::channel();
        picker.begin_read(PendingRead::foreground(rx, now, 7));
        assert_eq!(picker.poll_read(now, 8), None);
        assert!(tx.send(Err(std::io::ErrorKind::Interrupted.into())).is_err());
        assert!(picker.read_failed);
        assert!(admits_read(None, &b, false, 8, 8));
        assert!(admits_read(Some(&b), &b, true, 8, 8));

        // An unreadable/stalled passive inspection cannot renew the old lease.
        picker.checked_at = Some(now);
        picker.preferences = Some(8);
        let (tx, rx) = mpsc::channel();
        picker.pending = Some(PendingRead { rx, started: now + RECHECK_AFTER, preferences: 8, recheck: true });
        assert_eq!(picker.poll_read(now + WITNESS_LIFETIME, 8), None);
        assert!(tx.send(Err(std::io::ErrorKind::Interrupted.into())).is_err());
        assert!(picker.snapshot.is_none());
        assert_eq!(picker.take_read_focus(target.app), Some(picker.row_id("wine-version-refresh")));

        let (_fresh_tx, fresh_rx) = mpsc::channel();
        let refresh_at = now + WITNESS_LIFETIME;
        picker.refresh_with(Some(ReadFocus::Refresh), || {
            PendingRead::foreground(fresh_rx, refresh_at, 8)
        });
        assert_eq!(picker.poll_read(refresh_at, 8), Some(READ_TIMEOUT));
        assert!(!picker.read_failed);
        assert_eq!(picker.target.as_ref(), Some(&target));
        assert_eq!(picker.unverified_saved.as_deref(), Some("11.0"));
        assert!(picker.take_read_focus(target.app).is_none());
    }

    #[test]
    fn w53_wine_picker_explicit_refresh_discards_in_flight_recheck_and_reads_post_update_state() {
        // The preview root is process-wide. Run only this exact test in a clean
        // test process, with no host selected, so the real snapshot reader never
        // consults an installed carrier or a user's profile.
        const CHILD: &str = "AURORA_W53_WINE_REFRESH_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = concat!(module_path!(),
                "::w53_wine_picker_explicit_refresh_discards_in_flight_recheck_and_reads_post_update_state");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1, "--test-threads=1"])
                .env(CHILD, "1")
                .env_remove("AURORA_ODIN_SESSION")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"),
                "{stdout} {}", String::from_utf8_lossy(&out.stderr));
            return;
        }

        let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
            .unwrap().expect("isolated private profile");
        let config = client::store::config_dir_for_read();
        assert_eq!(config, profile.path());
        let app = 31;
        let path = client::runtime_config::config_path_in(&config, app);
        std::fs::create_dir(path.parent().unwrap()).unwrap();

        for (old_revision, live_revision) in [(7, 8), (8, 8)] {
            std::fs::write(&path, br#"{"wine_version":"11.0"}"#).unwrap();
            let old = wine_version_snapshot(app).unwrap();
            assert!(old.host.is_none());
            assert_eq!(old.current.as_deref(), Some("11.0"));

            let before = Instant::now();
            let refresh_at = before + RECHECK_AFTER + Duration::from_millis(500);
            let (old_tx, old_rx) = mpsc::channel();
            let mut picker = Picker {
                open: true,
                preferences: Some(old_revision),
                checked_at: Some(before),
                snapshot: Some(old.clone()),
                pending: Some(PendingRead {
                    rx: old_rx, started: before + RECHECK_AFTER,
                    preferences: old_revision, recheck: true,
                }),
                write_notice: Some(WriteNotice::Saved),
                ..Default::default()
            };
            let stale_row = picker.row_id("wine-version-select");
            std::fs::write(&path, br#"{"wine_version":"12.1"}"#).unwrap();

            let (fresh_tx, fresh_rx) = mpsc::channel();
            picker.refresh_with(Some(ReadFocus::Refresh), || {
                // The old worker completed after the click, but its snapshot
                // came from before the update (even at the same revision).
                assert!(old_tx.send(Ok(ReadReceipt {
                    snapshot: old, checked_at: refresh_at,
                })).is_err());
                PendingRead::foreground(fresh_rx, refresh_at, live_revision)
            });
            assert_eq!(picker.unverified_saved.as_deref(), Some("11.0"));
            assert!(picker.snapshot.is_none());
            assert_ne!(picker.row_id("wine-version-select"), stale_row);
            assert_eq!(picker.write_notice, None);
            assert_eq!(picker.poll_read(refresh_at, live_revision), Some(READ_TIMEOUT));
            assert!(!picker.read_failed);
            assert!(picker.take_read_focus(app).is_none());

            fresh_tx.send(Ok(ReadReceipt {
                snapshot: wine_version_snapshot(app).unwrap(), checked_at: refresh_at,
            })).unwrap();
            assert_eq!(picker.poll_read(refresh_at, live_revision), None);
            assert_eq!(picker.snapshot.as_ref().unwrap().current.as_deref(), Some("12.1"));
            assert_eq!(picker.checked_at, Some(refresh_at));
            assert_eq!(picker.preferences, Some(live_revision));
            assert!(!picker.read_failed);
            assert!(picker.unverified_saved.is_none());
            assert_eq!(picker.take_read_focus(app), Some(picker.row_id("wine-version-refresh")));
            assert!(picker.take_read_focus(app).is_none());
        }
        let shown = wine_version_snapshot(app).unwrap();
        assert_m55k_download_gap_rebinds_only_fresh_installed_rows(shown.clone(), app);
        assert_m42n_relabel_and_shortcut_refresh(shown.clone(), app);
        assert_m46f_same_label_carrier_loss_retires_cancelled_refresh(shown.clone(), app);
        assert_m43r_readback_focus_uses_unchanged_carrier_not_old_list_or_pin(shown, app);
    }

    // Losing the installed target may happen without changing the app or the
    // displayed version, e.g. while files are being downloaded again. Retire
    // the entire picker visit, not just the rows removed from that frame.
    fn assert_m55k_download_gap_rebinds_only_fresh_installed_rows(
        mut before: WineVersionSnapshot,
        app: u32,
    ) {
        let stable = "12.10";
        let replacement = "12.10.1";
        let prefs = 87;
        let now = Instant::now();
        let bound = Target {
            owner: 17,
            login_epoch: 4,
            playing_revision: 9,
            playback: Playback::Idle,
            app,
            title: "Same synthetic game".into(),
        };
        before.host = Some("fixture-arm64-a".into());
        before.current = Some(stable.into());
        before.available = [stable, "12.1", stable].map(str::to_owned).to_vec();
        let mut picker = Picker {
            target: Some(bound.clone()),
            open: true,
            custom_wrapper: Some(false),
            ..Default::default()
        };
        picker.publish_read(before.clone(), now, prefs);
        picker.write_notice = Some(WriteNotice::Saved);
        let old_row = picker.row_id("wine-version-select")
            .with((app, before.host.as_deref(), stable));

        let (old_tx, old_rx) = mpsc::channel();
        picker.pending = Some(PendingRead {
            rx: old_rx, started: now, preferences: prefs, recheck: true,
        });
        // Drive the production target-reconciliation boundary as if the
        // installed-only lookup had returned None; no download is invoked.
        assert_eq!(picker.reconcile_target(None), (true, true));
        assert!(old_tx.send(Ok(ReadReceipt {
            snapshot: before.clone(), checked_at: now,
        })).is_err());
        assert!(!picker.open && picker.snapshot.is_none());
        assert_eq!(picker.write_notice, None);
        assert_eq!(picker.input(Press::A, Some(old_row)), Some(true));

        // Same AppID, game title and preference revision do not resume the
        // old gesture. A fresh visit receives a different source and releases.
        assert_eq!(picker.reconcile_target(Some(bound)), (false, true));
        assert_eq!(picker.input(Press::A, Some(old_row)), None);
        let mut fresh = before;
        fresh.host = Some("fixture-arm64-b".into());
        fresh.available = [replacement, "12.1", replacement].map(str::to_owned).to_vec();
        let (tx, rx) = mpsc::channel();
        picker.open = true;
        picker.custom_wrapper = Some(false);
        picker.refresh_with(Some(ReadFocus::Refresh), || {
            PendingRead::foreground(rx, now, prefs)
        });
        assert_eq!(picker.poll_read(now, prefs), Some(READ_TIMEOUT));
        assert!(picker.snapshot.is_none() && picker.take_read_focus(app).is_none());

        tx.send(Ok(ReadReceipt { snapshot: fresh, checked_at: now })).unwrap();
        assert_eq!(picker.poll_read(now, prefs), None);
        assert_eq!(picker.take_read_focus(app), Some(picker.row_id("wine-version-refresh")));
        let current = picker.snapshot.as_ref().unwrap();
        let host = current.host.as_deref();
        let saved = current.current.as_deref();
        let selected = verified_selection(saved, host, &current.available, picker.custom_wrapper);
        assert_eq!(selected, None);
        assert_eq!(format_version_status(selected, saved), format!("{} ({stable})", t!("Unavailable")));
        assert_eq!(
            version_rows(&current.available, selected).collect::<Vec<_>>(),
            [(replacement, format!("Wine {replacement}"), false), ("12.1", "Wine 12.1".into(), false)]
        );
        assert!(!allowed(host, &current.available, saved, Some(stable), picker.custom_wrapper));
        assert!(allowed(host, &current.available, saved, Some(replacement), picker.custom_wrapper));
        assert!(allowed(host, &current.available, saved, None, picker.custom_wrapper));
        assert_ne!(old_row, picker.row_id("wine-version-select").with((app, host, replacement)));
        assert_eq!(picker.write_notice, None);
    }

    // The installed carrier can disappear or be replaced by a build of the
    // same public name/version without a preferences event. A completed scan
    // with no eligible ARM64 payload must not leave a valid row or Saved notice,
    // and a later explicitly cancelled refresh cannot restore them.
    fn assert_m46f_same_label_carrier_loss_retires_cancelled_refresh(
        mut eligible: WineVersionSnapshot,
        app: u32,
    ) {
        let host = "fixture-same-public-name";
        let version = "11.0";
        let preferences = 7;
        let now = Instant::now();
        eligible.host = Some(host.into());
        eligible.available = vec![version.into()];
        eligible.current = Some(version.into());
        let mut wrong_arch_or_removed = eligible.clone();
        // The backend returns no available version for an unverified payload.
        // Neither the public host name nor the stored version changes.
        wrong_arch_or_removed.available.clear();

        let mut picker = Picker {
            open: true,
            custom_wrapper: Some(false),
            ..Default::default()
        };
        picker.publish_read(eligible.clone(), now, preferences);
        picker.write_notice = Some(WriteNotice::Saved);
        let old_row = picker.row_id("wine-version-select").with((app, Some(host), version));
        let displayed = picker.snapshot.as_ref().unwrap();
        let verified = verified_selection(
            displayed.current.as_deref(), displayed.host.as_deref(),
            &displayed.available, picker.custom_wrapper,
        );
        assert_eq!(format_version_status(verified, displayed.current.as_deref()), version);

        let probe_at = now + RECHECK_AFTER;
        let (old_tx, old_rx) = mpsc::channel();
        picker.pending = Some(PendingRead {
            rx: old_rx, started: probe_at, preferences, recheck: true,
        });
        old_tx.send(Ok(ReadReceipt {
            snapshot: wrong_arch_or_removed.clone(), checked_at: probe_at,
        })).unwrap();
        assert_eq!(picker.poll_read(probe_at, preferences), None);
        assert!(picker.snapshot.is_none(), "the old architecture/installation witness survived");
        assert_ne!(picker.row_id("wine-version-select").with((app, Some(host), version)), old_row);
        assert_eq!(picker.write_notice, None, "old Saved text must be retired");
        assert_eq!(picker.take_read_focus(app), Some(picker.row_id("wine-version-refresh")));
        assert_eq!(
            format_version_status(None, picker.unverified_saved.as_deref()),
            format!("{} ({version})", t!("Unavailable")),
        );

        let (late_tx, late_rx) = mpsc::channel();
        let started = probe_at + Duration::from_millis(1);
        picker.refresh_with(Some(ReadFocus::Refresh),
            || PendingRead::foreground(late_rx, started, preferences));
        assert!(picker.snapshot.is_none());
        assert_eq!(picker.poll_read(started, preferences), Some(READ_TIMEOUT));
        assert!(picker.take_read_focus(app).is_none());
        assert_eq!(picker.input(Press::B, None), Some(true));
        assert!(late_tx.send(Ok(ReadReceipt {
            snapshot: eligible.clone(), checked_at: started,
        })).is_err(), "a cancelled read must not publish in a new view");
        assert_eq!(picker.input(Press::A, Some(old_row)), Some(true));
        assert!(!picker.open && picker.snapshot.is_none());
        assert!(picker.write_notice.is_none());

        // A new explicit refresh may show the saved value as unavailable
        // and allow only clearing it; same-named foreign builds prove nothing.
        let (new_tx, new_rx) = mpsc::channel();
        picker.open = true;
        picker.custom_wrapper = Some(false);
        picker.refresh_with(Some(ReadFocus::Refresh),
            || PendingRead::foreground(new_rx, started, preferences));
        new_tx.send(Ok(ReadReceipt {
            snapshot: wrong_arch_or_removed, checked_at: started,
        })).unwrap();
        assert_eq!(picker.poll_read(started, preferences), None);
        let displayed = picker.snapshot.as_ref().unwrap();
        let host = displayed.host.as_deref();
        let current = displayed.current.as_deref();
        assert!(!verified_arm64_carrier(host, &displayed.available));
        assert!(!allowed(host, &displayed.available, None, Some(version), picker.custom_wrapper));
        assert!(allowed(host, &displayed.available, current, None, picker.custom_wrapper));
        assert_eq!(
            format_version_status(
                verified_selection(current, host, &displayed.available, picker.custom_wrapper), current
            ),
            format!("{} ({version})", t!("Unavailable")),
        );
        assert!(picker.write_notice.is_none());
    }

    fn assert_m43r_readback_focus_uses_unchanged_carrier_not_old_list_or_pin(
        mut before: WineVersionSnapshot, app: u32,
    ) {
        let version = "11.1-arm64-release-candidate-12345678901234567890.1";
        let adjacent = "11.1-arm64-release-candidate-12345678901234567890.2";
        before.host = Some("fixture-arm64-carrier".to_owned());
        before.available = vec![version.into(), adjacent.into()];
        before.current = Some(adjacent.into());

        let mut reordered = before.clone();
        reordered.available.reverse();
        reordered.current = Some(version.into());
        let mut removed = reordered.clone();
        removed.available.retain(|row| row != version);
        let mut replacement = reordered.clone();
        replacement.host = Some("another-fixture-arm64-carrier".to_owned());

        let prefs = 123;
        let now = Instant::now();
        for (fresh, should_restore) in [(reordered, true), (removed, false), (replacement, false)] {
            let mut picker = Picker { open: true, custom_wrapper: Some(false), ..Default::default() };
            picker.publish_read(before.clone(), now, prefs);
            let old = picker.row_id("wine-version-select").with((app, before.host.as_deref(), version));
            let (late_tx, late_rx) = mpsc::channel();
            picker.pending = Some(PendingRead {
                rx: late_rx, started: now, preferences: prefs, recheck: true,
            });
            let (fresh_tx, fresh_rx) = mpsc::channel();
            picker.refresh_with(
                Some(ReadFocus::Version { witness: before.clone(), version: version.into() }),
                || PendingRead::foreground(fresh_rx, now, prefs),
            );
            assert!(late_tx.send(Ok(ReadReceipt { snapshot: before.clone(), checked_at: now })).is_err());
            assert!(picker.take_read_focus(app).is_none());
            assert_eq!(picker.poll_read(now, prefs), Some(READ_TIMEOUT));

            fresh_tx.send(Ok(ReadReceipt { snapshot: fresh.clone(), checked_at: now })).unwrap();
            assert_eq!(picker.poll_read(now, prefs), None);
            assert_eq!(picker.snapshot.as_ref(), Some(&fresh));
            let new = picker.row_id("wine-version-select").with((app, fresh.host.as_deref(), version));
            let neighbor = picker.row_id("wine-version-select").with((app, fresh.host.as_deref(), adjacent));
            assert_ne!(old, new);
            assert_ne!(neighbor, new);
            assert_eq!(picker.take_read_focus(app), Some(if should_restore {
                new
            } else {
                picker.row_id("wine-version-refresh")
            }));
            assert!(picker.take_read_focus(app).is_none());
        }
    }

    // Exercise the live picker lifecycle with fixture read receipts; archive
    // inspection is covered by the backend, not simulated as a live install.
    fn assert_m42n_relabel_and_shortcut_refresh(mut shown: WineVersionSnapshot, app: u32) {
        let target = Target {
            owner: 17,
            login_epoch: 3,
            playing_revision: 5,
            playback: Playback::Steam(app),
            app,
            title: "Synthetic title".into(),
        };
        shown.host = Some("fixture-carrier-id".into());
        shown.available = vec!["12.1".into()];
        shown.current = Some("12.1".into());
        let mut renamed = shown.clone();
        renamed.available = vec!["12.2".into()];
        let prefs = 8;
        let now = Instant::now();
        let mut picker = Picker {
            target: Some(target.clone()),
            open: true,
            custom_wrapper: Some(false),
            ..Default::default()
        };
        picker.publish_read(shown.clone(), now, prefs);
        let old_version =
            picker
                .row_id("wine-version-select")
                .with((app, shown.host.as_deref(), "12.1"));
        let observe = |picker: &mut Picker, snapshot, at| {
            let (tx, rx) = mpsc::channel();
            picker.pending = Some(PendingRead {
                rx,
                started: at,
                preferences: prefs,
                recheck: true,
            });
            tx.send(Ok(ReadReceipt {
                snapshot,
                checked_at: at,
            }))
            .unwrap();
            assert_eq!(picker.poll_read(at, prefs), None);
        };

        // An equal witness must keep the existing selection,
        // generation and focus rather than needlessly restarting the drawer.
        let stable_at = now + RECHECK_AFTER;
        observe(&mut picker, shown.clone(), stable_at);
        assert_eq!(picker.snapshot.as_ref(), Some(&shown));
        assert!(picker.take_read_focus(app).is_none());
        assert_eq!(
            picker
                .row_id("wine-version-select")
                .with((app, shown.host.as_deref(), "12.1")),
            old_version,
        );
        assert_eq!(
            verified_selection(
                shown.current.as_deref(),
                shown.host.as_deref(),
                &shown.available,
                picker.custom_wrapper
            ),
            Some("12.1"),
        );

        // Real poll/admit logic retires same-key relabels without treating
        // the refreshed artifact as consent or silently migrating a saved pin.
        let rename_at = stable_at + RECHECK_AFTER;
        observe(&mut picker, renamed.clone(), rename_at);
        assert!(picker.open && picker.read_failed && picker.snapshot.is_none());
        assert_eq!(picker.unverified_saved.as_deref(), Some("12.1"));
        assert_eq!(
            format_version_status(None, picker.unverified_saved.as_deref()),
            format!("{} (12.1)", t!("Unavailable")),
        );
        assert_ne!(
            picker
                .row_id("wine-version-select")
                .with((app, shown.host.as_deref(), "12.1")),
            old_version,
        );
        let refresh = picker.row_id("wine-version-refresh");
        assert_eq!(picker.take_read_focus(app), Some(refresh));
        assert!(picker.take_read_focus(app).is_none());

        let (fresh_tx, fresh_rx) = mpsc::channel();
        picker.refresh_with(Some(ReadFocus::Refresh), || {
            PendingRead::foreground(fresh_rx, rename_at, prefs)
        });
        fresh_tx
            .send(Ok(ReadReceipt {
                snapshot: renamed.clone(),
                checked_at: rename_at,
            }))
            .unwrap();
        assert_eq!(picker.poll_read(rename_at, prefs), None);
        let current = picker.snapshot.as_ref().unwrap();
        let host = current.host.as_deref();
        let saved = current.current.as_deref();
        assert_eq!(saved, Some("12.1"));
        assert_eq!(
            verified_selection(saved, host, &current.available, picker.custom_wrapper),
            None
        );
        assert!(!allowed(
            host,
            &current.available,
            saved,
            Some("12.1"),
            picker.custom_wrapper
        ));
        assert!(allowed(
            host,
            &current.available,
            saved,
            Some("12.2"),
            picker.custom_wrapper
        ));

        // A configured key, including an x86 carrier with no inspected
        // ARM64 releases, is neither an ARM64 badge nor a selectable row.
        let x86 = Some("fixture-x86-proton");
        assert!(!verified_arm64_carrier(x86, &[]));
        assert_eq!(
            verified_selection(saved, x86, &[], picker.custom_wrapper),
            None
        );
        assert!(!allowed(
            x86,
            &[],
            saved,
            Some("12.2"),
            picker.custom_wrapper
        ));

        assert_eq!(
            picker.take_read_focus(app),
            Some(picker.row_id("wine-version-refresh"))
        );

        // Even a shortcut using this Steam app's profile cannot inherit its
        // picker or redirect an already outstanding read to a new owner.
        let (late_tx, late_rx) = mpsc::channel();
        picker.refresh_with(Some(ReadFocus::Refresh), || {
            PendingRead::foreground(late_rx, rename_at, prefs)
        });
        let shortcut = Playback::Shortcut {
            serial: 11,
            profile: Some(app),
        };
        assert_eq!(game_id(shortcut, Some(app)), None);
        let shortcut_target = game_id(shortcut, Some(app)).map(|_| target.clone());
        assert_eq!(picker.reconcile_target(shortcut_target), (true, true));
        assert!(
            late_tx
                .send(Ok(ReadReceipt {
                    snapshot: renamed,
                    checked_at: rename_at
                }))
                .is_err()
        );
        assert!(picker.target.is_none() && picker.snapshot.is_none() && !picker.open);
        assert!(picker.unverified_saved.is_none() && picker.take_read_focus(app).is_none());
        assert!(picker.owns_input(None));
        assert_eq!(picker.input(Press::A, Some(old_version)), Some(true));
        assert_eq!(picker.reconcile_target(None), (false, true));
        assert_eq!(picker.input(Press::A, Some(old_version)), None);
        assert_eq!(picker.reconcile_target(Some(target)), (false, false));
        assert!(picker.snapshot.is_none() && !picker.open);
    }

    #[test]
    fn m54d_picker_rows_preserve_verified_order_and_clear_labels_when_list_is_replaced() {
        let old = ["12.10", "12.2", "  ", "12.10", "12.20", "12.2", "12.2\n"]
            .map(str::to_owned);
        let checked = verified_selection(Some("12.2"), Some("arm64-carrier"), &old, Some(false));
        assert_eq!(version_rows(&old, checked).collect::<Vec<_>>(), [
            ("12.10", "Wine 12.10".to_owned(), false),
            ("12.2", "Wine 12.2".to_owned(), true),
            ("12.20", "Wine 12.20".to_owned(), false),
        ]);

        // "12.2" survives as a stored preference, not as a selection, while
        // the same display name has no independently verified ARM64 payload.
        let replacement: Vec<String> = vec![];
        let checked = verified_selection(Some("12.2"), Some("arm64-carrier"), &replacement, Some(false));
        assert_eq!(format_version_status(checked, Some("12.2")), format!("{} (12.2)", t!("Unavailable")));
        assert_eq!(version_rows(&replacement, checked).count(), 0);
        assert!(!verified_arm64_carrier(Some("arm64-carrier"), &replacement));
        assert!(!allowed(Some("arm64-carrier"), &replacement, Some("12.2"), Some("12.20"), Some(false)));
        assert!(allowed(Some("arm64-carrier"), &replacement, Some("12.2"), None, Some(false)));

        let fresh = ["12.20", "12.20", "13.1"].map(str::to_owned);
        let checked = verified_selection(Some("12.2"), Some("other-arm64-carrier"), &fresh, Some(false));
        assert_eq!(version_rows(&fresh, checked).collect::<Vec<_>>(), [
            ("12.20", "Wine 12.20".to_owned(), false),
            ("13.1", "Wine 13.1".to_owned(), false),
        ]);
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
        picker.begin_read(PendingRead::foreground(rx, now, 0));
        picker.read_focus = Some(ReadFocus::Clear { saved: "11.0".into() });
        assert_eq!(picker.take_read_focus(17), None);
        tx.send(Err(std::io::ErrorKind::Interrupted.into())).unwrap();
        assert_eq!(picker.poll_read(now, 0), None);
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
        picker.pending = Some(PendingRead::foreground(rx, Instant::now(), 0));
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
