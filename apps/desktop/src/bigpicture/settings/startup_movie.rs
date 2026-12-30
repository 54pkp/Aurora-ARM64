//! Settings-side startup movie controls. Only the authenticated current
//! inventory and the existing preview handoff are authority; this module
//! never fetches, stores, decodes or invents media.

use super::*;
use model::ProfileItemChoice;
use std::cell::Cell;

const REQUEST_WAIT: f64 = 15.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    owner: u64,
    epoch: u64,
    visit: u64,
    since: u64,
}

impl Scope {
    fn capture(bp: &BigPicture, f: &Frame<'_>) -> Option<Self> {
        let state = &f.app.state;
        (listed_dropdown_root(bp)
            && bp.settings.section == APPEARANCE
            && !bp.settings.steam_theme_nav.is_open()
            && !bp.in_game()
            && !f.app.demo
            && !f.app.exiting
            && state.account != "demo"
            && state.phase == client::state::Phase::LoggedIn
            && state.online()
            && state.steam_id != 0
            && state.launch_epoch != 0)
            .then_some(Self {
                owner: state.steam_id,
                epoch: state.launch_epoch,
                visit: bp.page_focus_epoch,
                since: bp.page_since.to_bits(),
            })
    }

    fn login(self) -> (u64, u64) {
        (self.owner, self.epoch)
    }

    fn key(self, witness: Id, control: &str) -> String {
        format!(
            "startup-movie-{:016x}-{control}",
            Id::new((self, witness)).value()
        )
    }

    fn current(self, bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
        !ctx.will_discard()
            && super::super::super::handoff::focused(ctx)
            && Self::capture(bp, f) == Some(self)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MovieReply {
    #[default]
    None,
    Pending(model::StartupMovieTicket),
    Failed(model::StartupMovieTicket),
    Ready(model::StartupMovieTicket),
}

impl MovieReply {
    fn observe(state: &client::State) -> Self {
        let Some(receipt) = state.startup_movies_receipt() else {
            return Self::None;
        };
        match &receipt.status {
            model::StartupMovieStatus::Pending => Self::Pending(receipt.ticket),
            model::StartupMovieStatus::Failed(_) => Self::Failed(receipt.ticket),
            model::StartupMovieStatus::Ready(_) => Self::Ready(receipt.ticket),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct LoadGate {
    login: Option<(u64, u64)>,
    requested_at: Option<f64>,
    refreshing: Option<Id>,
    last_visit: Option<(u64, u64)>,
    last_frame: Option<u64>,
    request_baseline: MovieReply,
    failed: bool,
}

impl LoadGate {
    fn observe(&mut self, login: Option<(u64, u64)>) {
        if self.login != login {
            self.login = login;
            self.requested_at = None;
            self.refreshing = None;
            self.last_visit = None;
            self.last_frame = None;
            self.request_baseline = MovieReply::None;
            self.failed = false;
        }
    }

    /// Observe only the independent owner's movie receipt, not the profile editor.
    fn observe_reply(&mut self, login: (u64, u64), available: bool, stamp: Id, reply: MovieReply) {
        self.observe(Some(login));
        if available {
            self.failed = false;
            if self.refreshing.is_some_and(|old| old != stamp)
                || matches!(reply, MovieReply::Ready(_)) && reply != self.request_baseline
            {
                // A fresh receipt ends Checking even if it contains the same cards.
                self.refreshing = None;
            }
            self.request_baseline = reply;
        } else if self.requested_at.is_some()
            && matches!(reply, MovieReply::Failed(_))
            && reply != self.request_baseline
        {
            // A retry may still see the old failed receipt before the worker begins.
            self.refreshing = None;
            self.failed = true;
        }
    }

    fn timed_out(self, now: f64) -> bool {
        self.login.is_some()
            && now.is_finite()
            && self.requested_at.is_some_and(|at| now - at >= REQUEST_WAIT)
    }

    fn may_retry(self, now: f64) -> bool {
        self.login.is_some()
            && now.is_finite()
            && self.requested_at.is_some()
            && (self.failed || self.timed_out(now))
    }

    // A real inventory can also have an unavailable card or a temporarily
    // missing saved choice. Only an explicit current-scope recheck may
    // refresh that inventory, sharing the existing 15-second request gate.
    fn may_refresh(self, now: f64) -> bool {
        self.login.is_some() && now.is_finite()
            && self.requested_at.is_none_or(|at| now - at >= REQUEST_WAIT)
    }

    fn refresh(&mut self, login: (u64, u64), now: f64, stamp: Id) -> bool {
        // A stale action cannot re-arm the gate for another login.
        if self.login != Some(login) || !self.may_refresh(now) { return false; }
        self.requested_at = Some(now);
        self.refreshing = Some(stamp);
        self.failed = false;
        true
    }

    #[cfg(test)]
    fn request(&mut self, login: (u64, u64), available: bool, now: f64, retry: bool) -> bool {
        self.request_with_reply(login, available, now, retry, MovieReply::None)
    }

    fn request_with_reply(
        &mut self,
        login: (u64, u64),
        available: bool,
        now: f64,
        retry: bool,
        reply: MovieReply,
    ) -> bool {
        self.observe(Some(login));
        if !now.is_finite()
            || available
            || (self.requested_at.is_some() && !(retry && self.may_retry(now)))
        {
            return false;
        }
        self.requested_at = Some(now);
        self.refreshing = None;
        self.request_baseline = reply;
        self.failed = false;
        true
    }

    /// Drive first-arrival and return-visit reads without duplicating in-flight
    /// requests or re-fetching a verified cached owned catalog.
    fn drive_visit(
        &mut self,
        scope: Scope,
        frame: u64,
        available: bool,
        stamp: Id,
        reply: MovieReply,
        now: f64,
    ) -> bool {
        let login = scope.login();
        self.observe_reply(login, available, stamp, reply);
        let visit = (scope.visit, scope.since);
        let returned = self.last_visit.is_some_and(|prev| prev != visit)
            || self.last_frame.is_some_and(|prev| frame > prev.saturating_add(1));
        self.last_visit = Some(visit);
        self.last_frame = Some(frame);
        if available {
            return false;
        }
        if self.requested_at.is_none() && now.is_finite() && matches!(reply, MovieReply::Pending(_)) {
            // A current owner read already exists. Observe its bounded wait without replacing it.
            self.requested_at = Some(now);
            self.request_baseline = reply;
            return false;
        }
        let auto_retry_on_return = returned && self.may_retry(now);
        self.request_with_reply(login, false, now, auto_retry_on_return, reply)
    }

    fn remaining_wait(self, available: bool, stamp: Id, now: f64) -> Option<std::time::Duration> {
        if !now.is_finite() {
            return None;
        }
        let waiting = (!available && !self.failed)
            || (available && self.refreshing == Some(stamp));
        if !waiting {
            return None;
        }
        let at = self.requested_at?;
        let elapsed = now - at;
        if elapsed < 0.0 || elapsed >= REQUEST_WAIT {
            return None;
        }
        Some(std::time::Duration::from_secs_f64((REQUEST_WAIT - elapsed).max(0.0)))
    }
}

thread_local! {
    static LOAD: Cell<LoadGate> = const { Cell::new(LoadGate {
        login: None,
        requested_at: None,
        refreshing: None,
        last_visit: None,
        last_frame: None,
        request_baseline: MovieReply::None,
        failed: false,
    }) };
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MovieIdentity {
    id: u64,
    app: model::AppId,
    url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct OwnedRow {
    id: u64,
    name: String,
    playable: Option<MovieIdentity>,
    // The selection card keeps the exact admitted art witness; the separate
    // text-only preview control does not use the thumbnail.
    thumbnail: Option<String>,
}

impl OwnedRow {
    fn key(&self, scope: Scope, verb: &str) -> String {
        // The text-only Preview opener follows the exact admitted source.
        // A delayed title or poster is decoration, not a different movie.
        // Resource, owner, login and visit changes still retire the opener.
        let witness = if verb == "preview" {
            Id::new(("startup-movie-preview-row", self.id, &self.playable))
        } else {
            // A delayed localized title is presentation, not a different
            // selector. Keep the admitted artwork/source and scope witnesses;
            // the action closure still rechecks the complete catalog stamp.
            Id::new(("startup-movie-row", self.id, &self.playable, &self.thumbnail))
        };
        scope.key(witness, &format!("{verb}-{}", self.id))
    }
}

fn playable_identity(item: &ProfileItemChoice) -> Option<MovieIdentity> {
    if item.id == 0 {
        return None;
    }
    // The playback owner defines actual supported formats; do not let the
    // settings path drift into claiming formats the decoder cannot consume.
    let url = crate::bigpicture::startup_movie::playable_url(item)?;
    Some(MovieIdentity {
        id: item.id,
        app: item.app_id,
        url,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Catalog {
    available: bool,
    rows: Vec<OwnedRow>,
}

impl Catalog {
    fn from_inventory(inventory: Option<&[ProfileItemChoice]>) -> Self {
        let Some(items) = inventory else {
            return Self::default();
        };
        let mut rows: Vec<OwnedRow> = Vec::new();
        for item in items.iter().filter(|item| item.id != 0) {
            if rows.iter().any(|r| r.id == item.id) {
                continue;
            }
            let mut name: String = item
                .name
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            name = name.trim().to_owned();
            if name.is_empty() {
                name = t!("Startup movie").to_owned();
            }
            let unique = items.iter().filter(|p| p.id == item.id).take(2).count() == 1;
            rows.push(OwnedRow {
                id: item.id,
                name,
                playable: if unique {
                    playable_identity(item)
                } else {
                    None
                },
                thumbnail: if unique {
                    crate::bigpicture::startup_movie::public_thumbnail(item)
                } else {
                    None
                },
            });
        }
        // Stable order independent of arrival/order of the service snapshot.
        // Group playable owned movies ahead of unavailable ones to match the
        // official available-before-not-downloaded card order.
        rows.sort_by_key(|row| (row.playable.is_none(), row.id));
        Self {
            available: true,
            rows,
        }
    }

    fn current(state: &client::State) -> Self {
        // C05's real owner/epoch/armed/online receipt. The generic cached
        // ProfileEdit may contain unrelated data and is not a freshness proof.
        Self::from_inventory(state.owned_startup_movies())
    }

    fn identity(&self, id: u64) -> Option<&MovieIdentity> {
        self.rows.iter().find(|r| r.id == id)?.playable.as_ref()
    }

    fn has_playable(&self) -> bool {
        self.rows.iter().any(|r| r.playable.is_some())
    }

    fn admits(&self, wanted: &MovieIdentity) -> bool {
        self.identity(wanted.id) == Some(wanted)
    }

    fn stamp(&self) -> Id {
        Id::new(self)
    }

    fn needs_available_refresh(&self, saved: Selection, owner: u64) -> bool {
        self.available && (self.rows.iter().any(|row| row.playable.is_none())
            || (saved.owner==owner && saved.id!=0 && self.identity(saved.id).is_none())
            || saved.launch_mode(saved.effective(owner,self),true)==LaunchMode::Fallback)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Selection {
    owner: u64,
    id: u64,
    shuffle: bool,
    resume: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaunchMode {
    Default,
    Fixed(u64),
    Shuffle,
    Pending,
    Fallback,
}

impl Selection {
    fn read(f: &Frame<'_>) -> Self {
        Self {
            owner: f.app.prefs.bp_startup_movie_owner,
            id: f.app.prefs.bp_startup_movie_id,
            shuffle: f.app.prefs.bp_startup_movie_shuffle,
            resume: f.app.prefs.bp_startup_movie_resume,
        }
    }

    fn effective(self, owner: u64, catalog: &Catalog) -> Self {
        if owner == 0 || self.owner != owner {
            return Self {
                owner,
                ..Default::default()
            };
        }
        let id = if catalog.identity(self.id).is_some() {
            self.id
        } else {
            0
        };
        let shuffle = self.shuffle && catalog.has_playable();
        let resume = self.resume && (id != 0 || shuffle);
        Self {
            owner,
            id,
            shuffle,
            resume,
        }
    }

    fn launch_mode(self, current: Self, verified: bool) -> LaunchMode {
        // Playback gives shuffle priority over a remembered fixed choice.
        // A missing owned receipt does not turn a saved preference into Default.
        if current.shuffle {
            LaunchMode::Shuffle
        } else if current.id != 0 {
            LaunchMode::Fixed(current.id)
        } else if self.owner != current.owner || (self.id == 0 && !self.shuffle) {
            LaunchMode::Default
        } else if verified {
            LaunchMode::Fallback
        } else {
            LaunchMode::Pending
        }
    }

    fn shuffle_preference(self, owner: u64) -> bool {
        owner != 0 && self.owner == owner && self.shuffle
    }

    fn can_set_shuffle(self, owner: u64, catalog: &Catalog, wanted: bool) -> bool {
        catalog.has_playable() || (!wanted && self.shuffle_preference(owner))
    }

    fn next(self, owner: u64, catalog: &Catalog, intent: &Change) -> Option<Self> {
        if owner == 0 {
            return None;
        }
        let mut next = self.effective(owner, catalog);
        match intent {
            // A direct selection must actually win over the random picker.
            Change::Choose(None) => {
                next.id = 0;
                next.shuffle = false;
            }
            Change::Choose(Some(item)) if catalog.admits(item) => {
                next.id = item.id;
                next.shuffle = false;
            }
            Change::Shuffle(value) if self.can_set_shuffle(owner, catalog, *value) => {
                next.shuffle = *value;
            }
            Change::Resume(value) if next.id != 0 || next.shuffle => next.resume = *value,
            _ => return None,
        }
        // A temporary inventory gap invalidates playback, not the owner's
        // stored choice. Restore that choice before judging the saved wake
        // preference: disabling shuffle must not mistake an unavailable fixed
        // movie for an explicit Default selection. Effective playback and the
        // Resume action above still require a verified current playable item.
        if self.owner == owner && !matches!(intent, Change::Choose(_)) {
            next.id = self.id;
        }
        if next.id == 0 && !next.shuffle {
            next.resume = false;
        } else if self.owner == owner && !matches!(intent, Change::Resume(_)) {
            next.resume = self.resume;
        }
        Some(next)
    }

    fn apply(self, f: &mut Frame<'_>) {
        // These are the four normal Prefs fields. The existing eframe
        // save path persists them; no separate file or optimistic IO claim.
        f.app.prefs.bp_startup_movie_owner = self.owner;
        f.app.prefs.bp_startup_movie_id = self.id;
        f.app.prefs.bp_startup_movie_shuffle = self.shuffle;
        f.app.prefs.bp_startup_movie_resume = self.resume;
    }
}

enum Change {
    Choose(Option<MovieIdentity>),
    Shuffle(bool),
    Resume(bool),
}

fn still_current(
    scope: Scope,
    expected: Id,
    bp: &BigPicture,
    f: &Frame<'_>,
    ctx: &egui::Context,
) -> Option<Catalog> {
    if !scope.current(bp, f, ctx) {
        return None;
    }
    let catalog = Catalog::current(&f.app.state);
    (catalog.stamp() == expected).then_some(catalog)
}

fn preview_admitted(
    expected: Selection,
    observed: Selection,
    catalog: &Catalog,
    wanted: &MovieIdentity,
) -> bool {
    // An unrelated row, title or poster can arrive while confirming.
    // Neither an old preference nor a replacement for this movie may do so.
    expected == observed && catalog.admits(wanted)
}

fn changed_notice(f: &mut Frame<'_>) {
    f.actions.push(Action::Toast(
        t!("Startup movie selection changed. Review the list again.").into(),
    ));
}

fn change_act(scope: Scope, stamp: Id, observed: Selection, change: Change) -> Act {
    act(move |bp, f, ctx| {
        let Some(catalog) = still_current(scope, stamp, bp, f, ctx) else {
            changed_notice(f);
            return;
        };
        if Selection::read(f) != observed {
            changed_notice(f);
            return;
        }
        if let Some(next) = observed.next(scope.owner, &catalog, &change) {
            next.apply(f);
            ctx.request_repaint();
        } else {
            changed_notice(f);
        }
    })
}

fn row_button(key: String, icon: &'static str, label: String, checked: bool, action: Act) -> Row {
    Row::Button {
        key,
        icon,
        label,
        danger: false,
        checked,
        act: action,
    }
}

fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row::Info {
        label: label.into(),
        value: value.into(),
    }
}

fn loc(token: &str, fallback: &str) -> String {
    i18n::steam_loc_or(token, fallback)
}

fn drive_catalog_load(
    scope: Scope,
    frame: u64,
    available: bool,
    stamp: Id,
    reply: MovieReply,
    f: &mut Frame<'_>,
    ctx: &egui::Context,
) -> LoadGate {
    let (send, gate) = LOAD.with(|slot| {
        let mut gate = slot.get();
        let send = gate.drive_visit(scope, frame, available, stamp, reply, f.now);
        slot.set(gate);
        (send, gate)
    });
    if send {
        send_catalog_read(f);
    }
    if let Some(wait) = gate.remaining_wait(available, stamp, f.now) {
        ctx.request_repaint_after_for(wait, egui::ViewportId::ROOT);
    }
    gate
}

fn request_catalog(
    scope: Scope,
    available: bool,
    reply: MovieReply,
    f: &mut Frame<'_>,
    ctx: &egui::Context,
    retry: bool,
) {
    let send = LOAD.with(|slot| {
        let mut gate = slot.get();
        let send = gate.request_with_reply(scope.login(), available, f.now, retry, reply);
        slot.set(gate);
        send
    });
    if send {
        send_catalog_read(f);
        if retry {
            ctx.request_repaint();
        }
        // Without any worker result, wake once to expose Retry at its real deadline.
        ctx.request_repaint_after_for(
            std::time::Duration::from_secs_f64(REQUEST_WAIT),
            egui::ViewportId::ROOT,
        );
    }
}

fn send_catalog_read(f: &mut Frame<'_>) {
    f.app.client.send(client::Command::LoadStartupMovies {
        language: i18n::language().steam_name().to_string(),
    });
}

fn refresh_available_act(scope: Scope, stamp: Id, observed: Selection) -> Act {
    act(move |bp, f, ctx| {
        let Some(catalog) = still_current(scope, stamp, bp, f, ctx) else {
            changed_notice(f);
            return;
        };
        if Selection::read(f) != observed || !catalog.needs_available_refresh(observed,scope.owner) {
            changed_notice(f);
            return;
        }
        let send = LOAD.with(|slot| {
            let mut gate = slot.get();
            let send = gate.refresh(scope.login(), f.now, stamp);
            slot.set(gate);
            send
        });
        if send {
            // Ask only for the already existing authenticated inventory.
            // Never download/rewrite a movie or claim a successful refresh
            // merely because the command was queued.
            send_catalog_read(f);
            ctx.request_repaint();
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(REQUEST_WAIT));
        }
    })
}

fn reset_load_if_logged_out(f: &Frame<'_>) {
    if f.app.demo
        || f.app.state.phase != client::state::Phase::LoggedIn
        || !f.app.state.online()
        || f.app.state.steam_id == 0
        || f.app.state.launch_epoch == 0
    {
        LOAD.with(|slot| {
            let mut gate = slot.get();
            gate.observe(None);
            slot.set(gate);
        });
    }
}

fn reduced_motion_preview_note() -> String {
    format!("{} · {}: {}", t!("Off"), t!("Reduce Motion"), t!("On"))
}

fn append_movie_cards(
    out: &mut Vec<Row>, scope: Scope, stamp: Id, observed: Selection, current: Selection,
    catalog: &Catalog,
) {
    // Selection actions keep the rendered catalog fence. Preview actions
    // instead recheck the actual movie, not the whole inventory snapshot.
    for row in &catalog.rows {
        if let Some(item) = &row.playable {
            out.push(row_button(
                row.key(scope, "select"),
                icons::PLAY,
                row.name.clone(),
                // The verified remembered choice stays checked while the
                // separate Shuffle toggle controls playback. A missing item
                // or a different login never receives a check.
                current.id == row.id,
                change_act(scope, stamp, observed, Change::Choose(Some(item.clone()))),
            ));
            // Each real owned playable card has its own explicit preview.
            // Preview does not select the card or change launch/shuffle/wake.
            {
                let item = item.clone();
                let opener = Id::unique(("bp-set-row", APPEARANCE, row.key(scope, "preview").as_str()));
                out.push(row_button(
                    row.key(scope, "preview"),
                    icons::EYE,
                    format!("{} · {}", t!("Preview startup movie"), row.name),
                    false,
                    act(move |bp, f, ctx| {
                        if !scope.current(bp, f, ctx)
                            || !preview_admitted(
                                observed,
                                Selection::read(f),
                                &Catalog::current(&f.app.state),
                                &item,
                            )
                        {
                            changed_notice(f);
                            return;
                        }
                        // These states prohibit playback at the root. Give feedback
                        // instead of queuing a ticket that will be silently retired.
                        if crate::bigpicture::paint::is_reduced_motion_ctx(ctx) {
                            f.actions.push(Action::Toast(format!("{}: {}",
                                t!("Preview startup movie"), reduced_motion_preview_note())));
                            return;
                        }
                        if f.app.state.playing.is_some() || f.app.state.launching.is_some() {
                            f.actions.push(Action::Toast(t!("Could not play startup movie.").to_owned()));
                            return;
                        }
                        // Selecting/previewing are separate. Preview does not change
                        // preferences; the shared owner intercepts and restores focus.
                        if !crate::bigpicture::startup_movie::request_preview(ctx, scope.owner, scope.epoch, scope.visit,
                            item.id, item.app, &item.url, &*f.app) {
                            changed_notice(f);
                        } else {
                            // Only an accepted real cover request can own the
                            // one-shot return. No selection or media receipt.
                            SettingsPageLayout::remember_startup_movie_return(
                                ctx, (scope.owner, scope.epoch, scope.visit, scope.since),
                                opener, bp.focus.current);
                        }
                        ctx.request_repaint();
                    }),
                ));
            }
        } else {
            // Same semantic card identity, but no action. The production
            // settings pass paints this as a passive, non-focusable card.
            // It never becomes a playable choice or a download receipt.
            out.push(row_button(
                row.key(scope, "unavailable"),
                icons::PLAY,
                row.name.clone(),
                false,
                act(|_, _, _| {}),
            ));
        }
    }
}

fn saver_note(status: crate::bigpicture::screen_saver::PreviewStatus) -> &'static str {
    use crate::bigpicture::screen_saver::PreviewStatus::*;
    match status {
        Queued => t!("Preview requested"),
        Loading => t!("Loading…"),
        Started => t!("Preview started"),
        NoArt => t!("No cached game artwork is available."),
        SourceUnavailable => t!("Game artwork is currently unavailable."),
        NoShots => t!("No eligible screenshots are available."),
        ShotsUnavailable => t!("Screenshots are currently unavailable."),
        NotAllowed => t!("Screensaver preview is unavailable in this session."),
        Revoked => t!("Screensaver preview is no longer available."),
        Finished => t!("Preview finished"),
        Cancelled => t!("Cancelled"),
    }
}

fn shot_mode_label(mode:crate::bigpicture::screen_saver::ShotMode)->String{
    use crate::bigpicture::screen_saver::ShotMode::*;
    match mode{
        All=>loc("#Settings_Customization_Screensaver_Screenshots_All","All"),
        General=>loc("#Settings_Customization_Screensaver_Screenshots_General","General"),
        None=>loc("#Settings_Customization_Screensaver_Screenshots_None","None"),
    }
}

/// A preview is a read-only view of the currently shown confirmed choices,
/// not an implicit opt-in or a substitute for a pending preference write.
fn saver_preview_choices_current(
    expected: (Option<crate::bigpicture::screen_saver::RecentArtOwner>, crate::bigpicture::screen_saver::RecentArtView,
        Option<crate::bigpicture::screen_saver::ShotOwner>, crate::bigpicture::screen_saver::ShotView),
    observed: (Option<crate::bigpicture::screen_saver::RecentArtOwner>, crate::bigpicture::screen_saver::RecentArtView,
        Option<crate::bigpicture::screen_saver::ShotOwner>, crate::bigpicture::screen_saver::ShotView),
) -> bool {
    expected == observed && !observed.1.saving && !observed.3.saving
}

fn append_saver_rows(out: &mut Vec<Row>, scope: Option<Scope>, native: bool,
    recent_owner: Option<crate::bigpicture::screen_saver::RecentArtOwner>,
    recent: crate::bigpicture::screen_saver::RecentArtView,
    shot_owner:Option<crate::bigpicture::screen_saver::ShotOwner>,
    shots:crate::bigpicture::screen_saver::ShotView) {
    use crate::bigpicture::screen_saver as saver;
    out.push(info(loc("#Settings_Customization_Screensaver", "Screensaver"), ""));
    // A read-only projection of the real native source policy, not a
    // fabricated mode selector or a claim that art exists in the cache.
    out.push(info(loc("#Settings_Customization_CurrentScreensaver", "Current Screensaver"),
        if native { loc("#Settings_Customization_ScreensaverGameSlideshow", "Game Slideshow") }
        else { t!("Unavailable").to_owned() }));
    let recent_title=loc("#Settings_Customization_Screensaver_GameArtwork", "Include artwork from recently played games");
    if let (true,Some(scope),Some(owner),Some(on))=(native,scope,recent_owner,recent.enabled) {
        let note=if recent.saving {t!("Saving…")}
            else if recent.failed {t!("Could not save settings.")}
            else if recent.busy {t!("Loading…")}
            else {""};
        out.push(toggle_enabled(scope.key(Id::new("screen-saver"),"saver-recent-art"),
            &recent_title,note,on,!recent.busy,
            act(move|bp,f,ctx|{
                if !scope.current(bp,f,ctx) || !saver_customization_root(bp)
                    || saver::RecentArtOwner::current(&f.app.state)!=Some(owner)
                    || !saver::request_recent_art(ctx,owner,recent) {
                    if !ctx.will_discard() {f.actions.push(Action::Toast(t!("Could not save settings.").into()));}
                }
            })));
    } else {
        // No authenticated readback cannot pretend the checkbox is Off.
        let reason=if !native || scope.is_none() || recent_owner.is_none() {t!("Unavailable")}
            else if recent.failed {t!("Readback unavailable")}
            else {t!("Loading…")};
        out.push(info(recent_title,reason));
    }
    let title=loc("#Settings_Customization_Screensaver_Screenshots","Include my recent screenshots");
    if let (true,Some(scope),Some(owner),Some(mode))=(native,scope,shot_owner,shots.mode){
        let selected=saver::ShotMode::ALL.iter().position(|value|*value==mode);
        let note=if shots.saving{t!("Saving…")}else if shots.failed{t!("Could not save settings.")}
            else if shots.busy{t!("Loading…")}else{""};
        if !shots.busy{
            let step=menu_step(saver::ShotMode::ALL.map(shot_mode_label),selected,
                move|bp,f,ctx,change|{
                    // Native listed menus route Pick only on an explicit
                    // presented choice. Left/right is not an opt-in.
                    let ChoiceChange::Pick(index)=change else{return;};
                    let Some(wanted)=saver::ShotMode::ALL.get(index).copied()else{return;};
                    if wanted==mode{return;}
                    if !scope.current(bp,f,ctx)||!saver_customization_root(bp)
                        ||bp.is_lock_screen_active()||bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
                        ||saver::ShotOwner::current(&f.app.state)!=Some(owner)
                        ||!saver::request_shot_mode(ctx,owner,shots,wanted){
                        if !ctx.will_discard(){f.actions.push(Action::Toast(t!("Could not save settings.").into()));}
                    }
                });
            out.push(choice(scope.key(Id::new("screen-saver"),"saver-shots"),&title,note,
                shot_mode_label(mode),false,false,step));
        }else{
            // Same exact dropdown and focus ID, but the existing read-only
            // listed selector retires any old popup while a write is pending.
            out.push(choice(scope.key(Id::new("screen-saver"),"saver-shots"),&title,note,
                shot_mode_label(mode),true,true,step_act(|_,_,_,_|{})));
        }
    }else{
        let reason=if !native||scope.is_none()||shot_owner.is_none(){t!("Unavailable")}
            else if shots.failed{t!("Readback unavailable")}else{t!("Loading…")};
        out.push(info(title,reason));
    }
    let origin = scope.map(|s| saver::PreviewVisit::new(s.owner, s.epoch, s.visit, s.since));
    let key = scope.map_or_else(|| "screensaver-preview-unavailable".to_owned(),
        |s| s.key(Id::new("screen-saver"), "saver-preview"));
    let opener = Id::unique(("bp-set-row", APPEARANCE, key.as_str()));
    out.push(row_button(key, icons::EYE,
        loc("#Settings_Customization_Preview", "Test your screensaver selection"), false,
        act(move |bp, f, ctx| {
            if let (true, Some(scope), Some(origin)) = (native, scope, origin)
                && scope.current(bp, f, ctx) && saver_customization_root(bp)
            {
                let recent_now = saver::RecentArtOwner::current(&f.app.state);
                let shots_now = saver::ShotOwner::current(&f.app.state);
                if saver_preview_choices_current((recent_owner, recent, shot_owner, shots),
                    (recent_now, saver::recent_art_view(recent_now), shots_now, saver::shot_view(shots_now)))
                {
                    saver::request_preview(ctx, origin, opener, &f.app.state);
                } else if !ctx.will_discard() {
                    // Leave the same preview control selected and make a
                    // fresh explicit press necessary after readback changes.
                    f.actions.push(Action::Toast(t!("Readback unavailable").into()));
                    ctx.request_repaint();
                }
            } else if !ctx.will_discard() {
                f.actions.push(Action::Toast(saver_note(saver::PreviewStatus::NotAllowed).into()));
            }
        })));
    let status = origin.and_then(saver::preview_status)
        .or_else(|| (!native || scope.is_none()).then_some(saver::PreviewStatus::NotAllowed));
    if let Some(status) = status {
        out.push(info(t!("Screensaver preview"), saver_note(status)));
    }
    out.push(info(loc("#Settings_Customization_Screensaver_WhileInGame", "Show screensaver while playing"),
        t!("Off")));
    if let Some(scope) = scope {
        let key = scope.key(Id::new("screen-saver"), "power");
        let opener = Id::unique(("bp-set-row", APPEARANCE, key.as_str()));
        out.push(row_button(key, icons::GEAR,
            loc("#Settings_Customization_Screensaver_ViewPowerSettings", "View power settings"), false,
            act(move |bp, f, ctx| {
                if scope.current(bp, f, ctx) && saver_customization_root(bp) {
                    open_saver_power(bp, f, ctx, opener);
                }
            })));
    }
}

/// The section already owns a read-only info row. Reuse it for transient
/// status so polling does not insert/remove a second full-height row under
/// the Default card or move the following Points Shop/Decky controls.
fn catalog_intro_value(available: bool, empty: bool, stamp: Id, gate: LoadGate, now: f64) -> &'static str {
    if !available {
        if gate.may_retry(now) { t!("Startup movie list is unavailable.") }
        else { t!("Loading…") }
    } else if gate.refreshing == Some(stamp)
        && gate.requested_at.is_some_and(|at| (0.0..REQUEST_WAIT).contains(&(now - at)))
    {
        // A queued re-read is not a verified new receipt. Keep the existing
        // cards unchanged and retire the indication on new evidence/timeout.
        t!("Checking…")
    } else if empty {
        t!("You don't own any yet. They're in the Points Shop.")
    } else {
        t!("Choose an owned startup movie for this device.")
    }
}

fn catalog_intro_status(
    catalog: &Catalog,
    stamp: Id,
    gate: LoadGate,
    now: f64,
) -> Option<&'static str> {
    let status = catalog_intro_value(catalog.available, catalog.rows.is_empty(), stamp, gate, now);
    if catalog.available && !catalog.rows.is_empty() && !catalog.has_playable()
        && status == t!("Choose an owned startup movie for this device.")
    {
        Some(t!("No verified playable startup movie."))
    } else if status == t!("Choose an owned startup movie for this device.") {
        None
    } else {
        Some(status)
    }
}

fn movie_intro_copy(status: Option<&str>) -> String {
    // A persistent description, independent of transient catalog status.
    let help = loc("#Settings_Customization_StartupVideo_Desc",
        "Choose a custom movie to play when Steam starts.");
    match status {
        Some(value) if !value.is_empty() => format!("{help}\n{value}"),
        _ => help,
    }
}

fn movie_toggle_note(shuffle: bool, unavailable: Option<&str>) -> String {
    let help = if shuffle {
        loc("#Settings_Customization_StartupVideo_Shuffle_Desc",
            "Choose a random movie each time Steam starts")
    } else {
        loc("#Settings_Customization_StartupVideo_Resume_Desc",
            "Play the selected movie when resuming from sleep")
    };
    match unavailable {
        Some(reason) => format!("{help}\n{reason}"),
        None => help,
    }
}

fn fixed_movie_control_key(scope: Scope, control: &str) -> String {
    // Refresh changes the action's exact stamp, not this focus identity.
    scope.key(Id::new("startup-movie-fixed-control"), control)
}

fn append_online_movie_rows(
    out: &mut Vec<Row>,
    heading: String,
    scope: Scope,
    catalog: &Catalog,
    stamp: Id,
    gate: LoadGate,
    observed: Selection,
    now: f64,
    retry_wait: Option<std::time::Duration>,
    reduced_motion: bool,
) {
    out.push(info(
        heading,
        movie_intro_copy(catalog_intro_status(catalog, stamp, gate, now)),
    ));
    let current = observed.effective(scope.owner, catalog);
    let mode = observed.launch_mode(current, catalog.available);

    let shuffle_title = loc(
        "#Settings_Customization_StartupVideo_Shuffle",
        "Shuffle Startup Movie",
    );
    let resume_title = loc(
        "#Settings_Customization_StartupVideo_Resume",
        "Use as Wake Movie",
    );
    let ready = catalog.has_playable();
    // Show the saved intent honestly even when today's inventory cannot
    // play it. A user can turn it off without waiting for the list to reload.
    let shuffle_on = observed.shuffle_preference(scope.owner);
    let can_toggle_shuffle = observed.can_set_shuffle(scope.owner, catalog, !shuffle_on);
    let can_resume = current.id != 0 || current.shuffle;
    // Match official two-line toggles: the intro carries transient catalog
    // status once so neither switch repeats "Loading…" or squeezes cards below.
    let shuffle_note = movie_toggle_note(true, None);
    let resume_note = movie_toggle_note(false, None);
    out.push(toggle_enabled(
        fixed_movie_control_key(scope, "shuffle"),
        &shuffle_title,
        &shuffle_note,
        shuffle_on,
        can_toggle_shuffle,
        change_act(scope, stamp, observed, Change::Shuffle(!shuffle_on)),
    ));
    out.push(toggle_enabled(
        fixed_movie_control_key(scope, "resume"),
        &resume_title,
        &resume_note,
        observed.owner == scope.owner && observed.resume,
        can_resume,
        change_act(scope, stamp, observed, Change::Resume(!current.resume)),
    ));

    out.push(row_button(
        fixed_movie_control_key(scope, "default"),
        icons::PLAY,
        loc("#Settings_Customization_StartupVideo_Default", "Startup"),
        mode == LaunchMode::Default,
        change_act(scope, stamp, observed, Change::Choose(None)),
    ));
    if mode == LaunchMode::Fallback || retry_wait.is_some() {
        out.push(info(
            t!("Startup movie"),
            t!("Your saved startup movie is unavailable. Using the default for now."),
        ));
    }
    if !catalog.available && gate.may_retry(now) {
        out.push(row_button(
            scope.key(stamp, "retry"),
            icons::REFRESH,
            t!("Retry").into(),
            false,
            act(move |bp, f, ctx| {
                if let Some(current) = still_current(scope, stamp, bp, f, ctx) {
                    let reply = MovieReply::observe(&f.app.state);
                    request_catalog(scope, current.available, reply, f, ctx, true);
                }
            }),
        ));
    }

    if ready && reduced_motion {
        out.push(info(t!("Preview startup movie"), reduced_motion_preview_note()));
    }
    append_movie_cards(out, scope, stamp, observed, current, catalog);
    if catalog.needs_available_refresh(observed, scope.owner) {
        // A received inventory can still lack a currently verified resource.
        // Offer an actual bounded re-read, not a fake download or a passive
        // card that silently changes the saved preference.
        if gate.may_refresh(now) {
            out.push(row_button(
                scope.key(stamp, "retry"),
                icons::REFRESH,
                t!("Retry").into(),
                false,
                refresh_available_act(scope, stamp, observed),
            ));
        }
    }
}

pub(super) fn rows(bp: &mut BigPicture, f: &mut Frame<'_>, ctx: &egui::Context) -> Vec<Row> {
    if bp.settings.steam_theme_nav.is_open() {
        return Vec::new();
    }
    let heading = loc("#Settings_Customization_StartupVideo", "Startup Movie");
    let Some(scope) = Scope::capture(bp, f) else {
        reset_load_if_logged_out(f);
        let unavailable = t!("This page needs a connection to Steam.");
        let mut out = vec![info(heading, movie_intro_copy(Some(unavailable)))];
        // No owner receipt: keep official help without inventing switch values
        // or duplicating the connection notice on every row.
        out.push(info(loc("#Settings_Customization_StartupVideo_Shuffle", "Shuffle Startup Movie"),
            movie_toggle_note(true, None)));
        out.push(info(loc("#Settings_Customization_StartupVideo_Resume", "Use as Wake Movie"),
            movie_toggle_note(false, None)));
        out.push(info(t!("Default"), unavailable));
        if bp.is_steam_skin() && !bp.in_game() {
            append_theme_points_rows(&mut out, ThemePointsKind::StartupMovie, bp, f, ctx);
        }
        append_saver_rows(&mut out, None, crate::bigpicture::screen_saver::native_source_available(),
            None, crate::bigpicture::screen_saver::RecentArtView::default(),
            None,crate::bigpicture::screen_saver::ShotView::default());
        return out;
    };
    let catalog = Catalog::current(&f.app.state);
    let stamp = catalog.stamp();
    let reply = MovieReply::observe(&f.app.state);
    let gate = drive_catalog_load(
        scope,
        ctx.cumulative_frame_nr(),
        catalog.available,
        stamp,
        reply,
        f,
        ctx,
    );
    let observed = Selection::read(f);
    let current = observed.effective(scope.owner, &catalog);
    let mode = observed.launch_mode(current, catalog.available);
    // Keep the remembered check and switches, but report what will actually
    // happen when all currently chosen automatic sources just failed.
    let automatic_sources = catalog.rows.iter().filter_map(|row| {
        let item = row.playable.as_ref()?;
        (mode == LaunchMode::Shuffle || mode == LaunchMode::Fixed(item.id))
            .then_some(item.url.as_str())
    });
    let retry_wait = bp.startup_movie.automatic_fallback_remaining(scope.owner, scope.epoch,
        std::time::Instant::now(), automatic_sources);
    if let Some(wait) = retry_wait {
        ctx.request_repaint_after_for(wait, egui::ViewportId::ROOT);
    }
    let mut out = Vec::new();
    append_online_movie_rows(
        &mut out,
        heading,
        scope,
        &catalog,
        stamp,
        gate,
        observed,
        f.now,
        retry_wait,
        crate::bigpicture::paint::is_reduced_motion_ctx(ctx),
    );
    append_theme_points_rows(&mut out, ThemePointsKind::StartupMovie, bp, f, ctx);

    let recent_owner=crate::bigpicture::screen_saver::RecentArtOwner::current(&f.app.state);
    let shot_owner=crate::bigpicture::screen_saver::ShotOwner::current(&f.app.state);
    append_saver_rows(&mut out, Some(scope), crate::bigpicture::screen_saver::native_source_available(),
        recent_owner, crate::bigpicture::screen_saver::recent_art_view(recent_owner),
        shot_owner,crate::bigpicture::screen_saver::shot_view(shot_owner));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w52_saver_source_projection_does_not_invent_writers_or_screenshot_access() {
        let scope = Scope { owner: 11, epoch: 2, visit: 3, since: 4 };
        let mut rows = Vec::new();
        use crate::bigpicture::screen_saver::{RecentArtOwner,RecentArtView};
        let owner=RecentArtOwner::synthetic(scope.owner,scope.epoch);
        let recent_key=scope.key(Id::new("screen-saver"),"saver-recent-art");
        append_saver_rows(&mut rows, Some(scope), true, Some(owner), RecentArtView::synthetic(true),None,crate::bigpicture::screen_saver::ShotView::default());
        // Unknown screenshot preference grants no writer or implied None.
        assert_eq!(rows.iter().filter(|r|matches!(r,Row::Toggle{..})).count(),1);
        assert!(!rows.iter().any(|r|matches!(r,Row::Choice{..})));
        assert!(rows.iter().any(|r|matches!(r,Row::Toggle{key,on:true,enabled:true,..} if key==&recent_key)));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value } if
            label == &loc("#Settings_Customization_CurrentScreensaver", "Current Screensaver") &&
            value == &loc("#Settings_Customization_ScreensaverGameSlideshow", "Game Slideshow"))));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value } if
            label == &loc("#Settings_Customization_Screensaver_Screenshots", "Include my recent screenshots") &&
            value == t!("Unavailable"))));
        let keys = rows.iter().filter_map(|r| match r { Row::Button { key, .. } => Some(key.clone()), _ => None }).collect::<Vec<_>>();
        assert_eq!(keys, vec![scope.key(Id::new("screen-saver"), "saver-preview"), scope.key(Id::new("screen-saver"), "power")]);
        rows.clear();
        append_saver_rows(&mut rows, None, false, None, RecentArtView::default(),None,crate::bigpicture::screen_saver::ShotView::default());
        assert!(!rows.iter().any(|r|matches!(r,Row::Toggle{..})));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { value, .. } if value == saver_note(crate::bigpicture::screen_saver::PreviewStatus::NotAllowed))));
        assert_eq!(rows.iter().filter(|r| matches!(r, Row::Button { .. })).count(), 1);
        rows.clear();
        let mut pending=RecentArtView::synthetic(true);pending.busy=true;pending.saving=true;
        append_saver_rows(&mut rows,Some(scope),true,Some(owner),pending,None,crate::bigpicture::screen_saver::ShotView::default());
        assert!(rows.iter().any(|r|matches!(r,Row::Toggle{key,on:true,enabled:false,..} if key==&recent_key)));
        rows.clear();
        let mut failed=RecentArtView::synthetic(false);failed.failed=true;
        append_saver_rows(&mut rows,Some(scope),true,Some(owner),failed,None,crate::bigpicture::screen_saver::ShotView::default());
        assert!(rows.iter().any(|r|matches!(r,Row::Toggle{key,on:false,enabled:true,note,..}
            if key==&recent_key && note==t!("Could not save settings."))));
    }

    #[test]
    fn w52_saver_shots_listed_three_modes_and_readback_only(){
        use crate::bigpicture::screen_saver::{ShotOwner,ShotView,ShotMode,RecentArtView};
        let scope=Scope{owner:11,epoch:2,visit:3,since:4};
        let owner=ShotOwner::synthetic(scope.owner,scope.epoch);
        let mut rows=Vec::new();
        for mode in ShotMode::ALL{
            rows.clear();
            append_saver_rows(&mut rows,Some(scope),true,None,RecentArtView::default(),Some(owner),ShotView::synthetic(mode));
            let (key,value,step)=rows.iter().find_map(|r|match r{
                Row::Choice{key,value,step,..}=>Some((key,value,step)),_=>None,
            }).unwrap();
            assert_eq!(*value,shot_mode_label(mode));
            assert_eq!(step.menu.as_ref().unwrap().entries.len(),3);
            assert_eq!(step.menu.as_ref().unwrap().selected,ShotMode::ALL.iter().position(|m|*m==mode));
            let id=Id::unique(("bp-set-row",APPEARANCE,key.as_str()));
            assert_eq!(super::super::resolve_row_focus(Some(id),&[id],Some(0)),Some(id));
        }
        rows.clear();
        let mut view=ShotView::synthetic(ShotMode::All);
        view.busy=true;view.saving=true;
        append_saver_rows(&mut rows,Some(scope),true,None,RecentArtView::default(),Some(owner),view);
        assert!(rows.iter().any(|r|matches!(r,Row::Choice{key,at_start:true,at_end:true,step,..}
            if key==&scope.key(Id::new("screen-saver"),"saver-shots") && step.menu.is_none())));
    }

    #[test]
    fn w52_saver_preview_selection_requires_same_confirmed_owner_and_no_pending_write() {
        use crate::bigpicture::screen_saver::{RecentArtOwner, RecentArtView, ShotOwner, ShotView, ShotMode};
        let art = Some(RecentArtOwner::synthetic(11, 2));
        let owner = Some(ShotOwner::synthetic(11, 2));
        let recent = RecentArtView::synthetic(true);
        let all = ShotView::synthetic(ShotMode::All);
        let original = (art, recent, owner, all);
        assert!(saver_preview_choices_current(original, original));
        assert!(!saver_preview_choices_current(original, (art, recent, owner, ShotView::synthetic(ShotMode::General))));
        assert!(!saver_preview_choices_current(original, (art, recent, Some(ShotOwner::synthetic(12,2)), all)));
        let mut write = all;
        write.saving = true;
        assert!(!saver_preview_choices_current((art, recent, owner, write), (art, recent, owner, write)));
        assert!(!saver_preview_choices_current(original, (art, recent, owner, ShotView::default())));
    }

    #[test]
    fn w52_saver_recent_checkbox_shared_geometry_and_return_focus_at_three_scales() {
        use crate::bigpicture::screen_saver::{RecentArtOwner,RecentArtView};
        use crate::bigpicture::steam_skin_settings::{settings_toggle_geometry,MIN_TOUCH_TARGET_PX};
        let scope=Scope{owner:11,epoch:2,visit:3,since:4};
        let owner=RecentArtOwner::synthetic(scope.owner,scope.epoch);
        let mut rows=Vec::new();
        append_saver_rows(&mut rows,Some(scope),true,Some(owner),RecentArtView::synthetic(true),None,crate::bigpicture::screen_saver::ShotView::default());
        let (key,label,note)=rows.iter().find_map(|r|match r{
            Row::Toggle{key,label,note,enabled:true,..}=>Some((key.clone(),label.clone(),note.clone())),
            _=>None,
        }).unwrap();
        assert!(note.is_empty()); // official healthy checkbox has no extra line
        let id=Id::unique(("bp-set-row",APPEARANCE,key.as_str()));
        let preview=scope.key(Id::new("screen-saver"),"saver-preview");
        let preview_id=Id::unique(("bp-set-row",APPEARANCE,preview.as_str()));
        assert_eq!(super::super::resolve_row_focus(Some(id),&[preview_id,id],Some(0)),Some(id));
        assert_ne!(scope.key(Id::new("screen-saver"),"saver-recent-art"),
            Scope{visit:7,..scope}.key(Id::new("screen-saver"),"saver-recent-art"));
        let context=egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out=context.run_ui(Default::default(),|ui|{
            for scale in [1.0f32,1.25,1.5] {
                let bounds=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(400.0,44.0));
                let short=settings_toggle_geometry(bounds,scale,false);
                let g=super::super::layout_wrapped(ui.painter(),&label,egui::FontId::proportional(22.0*scale),
                    egui::Color32::WHITE,short.label.width().max(1.0),2);
                let height=super::super::steam_field_height(g.size().y,0.0,false,scale);
                let row=egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(400.0,height));
                let geom=settings_toggle_geometry(row,scale,false);
                assert!(row.height()>=MIN_TOUCH_TARGET_PX);
                assert!(row.contains_rect(geom.track) && row.contains_rect(geom.label));
                assert!(geom.label.right()<geom.track.left());
                assert!(row.contains(geom.track.center())); // actual shared pointer target
            }
        });
        textures.finish(&mut out);
    }

    fn entry(id: u64, app: u32, url: &str) -> ProfileItemChoice {
        ProfileItemChoice {
            id,
            app_id: app,
            name: "Synthetic startup movie".into(),
            movie: url.into(),
            ..Default::default()
        }
    }

    fn synthetic_catalog() -> Catalog {
        // Use the exact pure UI policy on synthetic identities; the C05
        // source independently tests the genuine URL normalizer.
        Catalog {
            available: true,
            rows: vec![OwnedRow {
                id: 9,
                name: "Synthetic".into(),
                thumbnail: None,
                playable: Some(MovieIdentity {
                    id: 9,
                    app: 2,
                    url: "https://fixture.invalid/movie.mp4".into(),
                }),
            }],
        }
    }

    #[test]
    fn w52_switches_preserve_a_missing_choice_without_authorizing_it() {
        let mut catalog = synthetic_catalog();
        let saved = Selection { owner: 11, id: 8, shuffle: false, resume: false };
        let shuffled = saved.next(11, &catalog, &Change::Shuffle(true)).unwrap();
        let resumed = shuffled.next(11, &catalog, &Change::Resume(true)).unwrap();
        assert_eq!(resumed.id, 8);
        assert_eq!(resumed.effective(11, &catalog).id, 0);
        assert_eq!(resumed.next(11, &catalog, &Change::Choose(None)).unwrap().id, 0);
        assert_eq!(resumed.next(12, &catalog, &Change::Shuffle(true)).unwrap().id, 0);
        let mut restored = catalog.rows[0].clone();
        restored.id = 8;
        restored.playable.as_mut().unwrap().id = 8;
        catalog.rows.insert(0, restored);
        assert_eq!(resumed.effective(11, &catalog), resumed);
    }

    #[test]
    fn w52_movie_wake_preference_survives_shuffle_off_while_saved_movie_is_missing() {
        let missing = synthetic_catalog(); // only movie 9 is currently playable
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let mut restored = missing.clone();
        let mut original = missing.rows[0].clone();
        original.id = 8;
        original.playable.as_mut().unwrap().id = 8;
        original.playable.as_mut().unwrap().url = "https://fixture.invalid/remembered.mp4".into();
        restored.rows.insert(0, original);
        let checked = |saved: Selection, catalog: &Catalog| {
            let mut rows = Vec::new();
            append_movie_cards(&mut rows, scope, catalog.stamp(), saved,
                saved.effective(scope.owner, catalog), catalog);
            rows.into_iter().filter_map(|row| match row {
                Row::Button { key, checked: true, .. } => Some(key),
                Row::Button { .. } => None,
                _ => panic!("unexpected movie row"),
            }).collect::<Vec<_>>()
        };

        for resume in [true, false] {
            let saved = Selection { owner: 11, id: 8, shuffle: true, resume };
            assert_eq!(saved.effective(11, &missing), Selection {
                owner: 11, id: 0, shuffle: true, resume
            });
            let fixed = saved.next(11, &missing, &Change::Shuffle(false)).unwrap();
            assert_eq!(fixed, Selection { shuffle: false, ..saved });
            let effective = fixed.effective(11, &missing);
            assert_eq!(effective, Selection { owner: 11, ..Selection::default() });
            assert_eq!(fixed.launch_mode(effective, true), LaunchMode::Fallback);
            assert_eq!(fixed.launch_mode(fixed.effective(11, &Catalog::default()), false),
                LaunchMode::Pending);
            assert!(missing.needs_available_refresh(fixed, 11));
            assert!(checked(fixed, &missing).is_empty(), "movie 9 must not become the checked fixed choice");
            assert!(fixed.next(11, &missing, &Change::Resume(!resume)).is_none(),
                "saved wake preference is not live playback authority");

            // The very same owner's fixed item returns, not the other
            // playable choice. Only now may the saved wake preference apply.
            assert_eq!(fixed.effective(11, &restored), fixed);
            assert_eq!(fixed.launch_mode(fixed.effective(11, &restored), true), LaunchMode::Fixed(8));
            assert_eq!(checked(fixed, &restored), vec![restored.rows[0].key(scope, "select")]);
            assert_eq!(fixed.next(11, &restored, &Change::Resume(!resume)),
                Some(Selection { resume: !resume, ..fixed }));

            assert_eq!(saved.next(11, &missing, &Change::Resume(!resume)),
                Some(Selection { resume: !resume, ..saved }));
            assert_eq!(fixed.next(11, &missing, &Change::Shuffle(true)), Some(saved));
            assert_eq!(saved.next(11, &missing, &Change::Choose(None)),
                Some(Selection { owner: 11, ..Selection::default() }));
            assert_eq!(saved.next(12, &missing, &Change::Shuffle(false)),
                Some(Selection { owner: 12, ..Selection::default() }));
            assert_eq!(fixed.effective(12, &restored), Selection {
                owner: 12, ..Selection::default()
            });
            assert!(saved.next(0, &missing, &Change::Shuffle(false)).is_none());
        }
        let shuffled_default = Selection { owner: 11, id: 0, shuffle: true, resume: true };
        assert_eq!(shuffled_default.next(11, &missing, &Change::Shuffle(false)),
            Some(Selection { owner: 11, ..Selection::default() }));
    }

    #[test]
    fn w52_preview_follows_its_checked_card_and_retires_on_inventory_change() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, shuffle: false, resume: false };
        let mut catalog = synthetic_catalog();
        let mut other = catalog.rows[0].clone();
        other.id = 10;
        other.playable.as_mut().unwrap().id = 10;
        catalog.rows.push(other);
        let keys = |catalog: &Catalog| {
            let mut out = Vec::new();
            append_movie_cards(&mut out, scope, catalog.stamp(), saved,
                saved.effective(scope.owner, catalog), catalog);
            out.into_iter().map(|row| match row {
                Row::Button { key, checked, .. } => (key, checked),
                _ => panic!("unexpected movie row"),
            }).collect::<Vec<_>>()
        };
        let stamp = catalog.stamp();
        let old_rows = keys(&catalog);
        assert_eq!(old_rows, vec![
            (catalog.rows[0].key(scope, "select"), true),
            (catalog.rows[0].key(scope, "preview"), false),
            (catalog.rows[1].key(scope, "select"), false),
            (catalog.rows[1].key(scope, "preview"), false),
        ]);
        catalog.rows[0].playable = None;
        assert_ne!(catalog.stamp(), stamp);
        let new_rows = keys(&catalog);
        assert_eq!(new_rows, vec![
            (catalog.rows[0].key(scope, "unavailable"), false),
            (catalog.rows[1].key(scope, "select"), false),
            (catalog.rows[1].key(scope, "preview"), false),
        ]);
        assert_ne!(new_rows[0].0, old_rows[0].0);
        assert!(!new_rows.iter().any(|(key, _)| key == &old_rows[1].0));
        assert_eq!(&new_rows[1..], &old_rows[2..]);
    }

    #[test]
    fn w52_home_startup_keeps_preview_focus_across_unrelated_catalog_refresh() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, ..Selection::default() };
        let rows = |catalog: &Catalog, scope: Scope, saved: Selection| {
            let mut out = Vec::new();
            append_movie_cards(&mut out, scope, catalog.stamp(), saved,
                saved.effective(scope.owner, catalog), catalog);
            out.into_iter().map(|row| match row {
                Row::Button { key, checked, .. } => (key, checked),
                _ => panic!("unexpected movie row"),
            }).collect::<Vec<_>>()
        };
        let original = synthetic_catalog();
        let before = rows(&original, scope, saved);
        let mut refreshed = original.clone();
        let mut lower = refreshed.rows[0].clone();
        lower.id = 7;
        lower.playable.as_mut().unwrap().id = 7;
        refreshed.rows.insert(0, lower);
        assert_ne!(original.stamp(), refreshed.stamp());
        let shifted = rows(&refreshed, scope, saved);
        assert_eq!(&shifted[2..], before.as_slice());
        assert!(!shifted[0].1, "a preceding card must not inherit the check");
        assert_eq!(shifted[1],(refreshed.rows[0].key(scope,"preview"),false));
        let switched = saved.next(scope.owner, &refreshed,
            &Change::Choose(refreshed.identity(7).cloned())).unwrap();
        assert_eq!(rows(&refreshed, scope, switched), vec![
            (refreshed.rows[0].key(scope, "select"), true),
            (refreshed.rows[0].key(scope, "preview"), false),
            (refreshed.rows[1].key(scope, "select"), false),
            (refreshed.rows[1].key(scope, "preview"), false),
        ]);

        let replacement = refreshed.rows[1].playable.as_mut().unwrap();
        replacement.url = "https://fixture.invalid/replaced.mp4".into();
        let replaced = rows(&refreshed, scope, saved);
        assert_ne!(replaced[2].0, before[0].0);
        assert_ne!(replaced[3].0, before[1].0);
        assert_eq!(&replaced[..2], &shifted[..2]);
        assert_ne!(rows(&original, Scope { visit: 6, ..scope }, saved)[1].0, before[1].0);
    }

    #[test]
    fn m28g_movie_title_arrival_preserves_focus_but_not_stale_action_stamp() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let original = synthetic_catalog();
        let mut refreshed = original.clone();
        refreshed.rows[0].name = "Localized fixture title arrived".into();
        let old = &original.rows[0];
        let new = &refreshed.rows[0];
        assert_ne!(original.stamp(), refreshed.stamp());
        assert_eq!(old.key(scope, "select"), new.key(scope, "select"));
        assert_eq!(old.key(scope, "preview"), new.key(scope, "preview"));
        refreshed.rows[0].playable = None;
        assert_ne!(old.key(scope, "select"), refreshed.rows[0].key(scope, "unavailable"));
        assert_ne!(old.key(scope, "select"),
            old.key(Scope { epoch: scope.epoch + 1, ..scope }, "select"));
    }

    #[test]
    fn w52_startup_poster_refresh_keeps_only_the_exact_preview_opener() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, ..Selection::default() };
        let keys = |catalog: &Catalog, scope| {
            let mut rows = Vec::new();
            append_movie_cards(&mut rows, scope, catalog.stamp(), saved,
                saved.effective(scope.owner, catalog), catalog);
            rows.into_iter().map(|row| match row {
                Row::Button { key, .. } => {
                    Id::unique(("bp-set-row", APPEARANCE, key.as_str()))
                }
                _ => panic!("unexpected movie row"),
            }).collect::<Vec<_>>()
        };
        let original = synthetic_catalog();
        let before = keys(&original, scope);
        let mut refreshed = original.clone();
        refreshed.rows[0].thumbnail = Some("new local poster witness".into());
        assert_ne!(original.stamp(), refreshed.stamp());
        let after = keys(&refreshed, scope);
        assert_ne!(after[0], before[0], "selection keeps the art witness");
        assert_eq!(after[1], before[1], "the cover restores the same semantic opener");

        let mut other = refreshed.rows[0].clone();
        other.id = 7;
        other.playable.as_mut().unwrap().id = 7;
        refreshed.rows.insert(0, other);
        let shifted = keys(&refreshed, scope);
        assert_eq!(shifted[3], before[1]);
        assert_ne!(shifted[1], before[1], "never restore by row index");
        assert_ne!(keys(&refreshed, Scope { visit: 6, ..scope })[3], before[1]);
        refreshed.rows[1].playable.as_mut().unwrap().url = "replacement fixture".into();
        assert_ne!(keys(&refreshed, scope)[3], before[1], "same item ID, replaced video");
        refreshed.rows[1].playable = None;
        assert!(!keys(&refreshed, scope).contains(&before[1]));
    }

    #[test]
    fn m26j_preview_follows_source_through_delayed_metadata_not_replacement() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let original = synthetic_catalog();
        let wanted = original.identity(9).unwrap().clone();
        let saved = Selection { owner: 11, id: 9, shuffle: true, resume: true };
        let opener = original.rows[0].key(scope, "preview");
        let mut refreshed = original.clone();
        refreshed.rows[0].name = "Late title for the same source".into();
        refreshed.rows[0].thumbnail = Some("late poster".into());
        assert_ne!(refreshed.stamp(), original.stamp());
        assert_eq!(refreshed.rows[0].key(scope, "preview"), opener);
        assert_ne!(refreshed.rows[0].key(scope, "select"), original.rows[0].key(scope, "select"));
        assert!(preview_admitted(saved, saved, &refreshed, &wanted));
        assert!(!preview_admitted(saved, Selection { id: 10, ..saved }, &refreshed, &wanted));

        // Explicit selection disables shuffle and still keeps the wake preference.
        let fixed = saved.next(scope.owner, &refreshed, &Change::Choose(Some(wanted.clone()))).unwrap();
        assert_eq!(fixed, Selection { shuffle: false, ..saved });
        assert_eq!(fixed.launch_mode(fixed.effective(scope.owner, &refreshed), true), LaunchMode::Fixed(9));

        // The same raw ID with a replaced path cannot inherit the preview ticket.
        refreshed.rows[0].playable.as_mut().unwrap().url = "https://fixture.invalid/replaced.mp4".into();
        assert_ne!(refreshed.rows[0].key(scope, "preview"), opener);
        assert!(!preview_admitted(saved, saved, &refreshed, &wanted));
        assert!(saved.next(scope.owner, &refreshed, &Change::Choose(Some(wanted.clone()))).is_none());
        refreshed.rows[0].playable = None;
        assert!(!preview_admitted(saved, saved, &refreshed, &wanted));
        assert!(refreshed.needs_available_refresh(fixed, scope.owner));
        assert_eq!(fixed.launch_mode(fixed.effective(scope.owner, &refreshed), true), LaunchMode::Fallback);
        assert_eq!(fixed.launch_mode(fixed.effective(scope.owner, &original), true), LaunchMode::Fixed(9));
    }

    #[test]
    fn m26j_saved_shuffle_can_turn_off_after_the_last_playable_item_is_removed() {
        let saved = Selection { owner: 11, id: 9, shuffle: true, resume: true };
        let available = synthetic_catalog();
        let mut missing = available.clone();
        missing.rows[0].playable = None;
        let empty = Catalog::from_inventory(Some(&[]));
        for catalog in [&Catalog::default(), &empty, &missing] {
            assert!(saved.shuffle_preference(11));
            assert!(!saved.effective(11, catalog).shuffle, "not playable");
            assert!(saved.can_set_shuffle(11, catalog, false));
            assert!(!saved.can_set_shuffle(11, catalog, true));
            assert!(!saved.shuffle_preference(22));
            assert!(!saved.can_set_shuffle(22, catalog, false));
            let off = saved.next(11, catalog, &Change::Shuffle(false)).unwrap();
            assert_eq!(off, Selection { shuffle: false, ..saved });
            assert!(off.next(11, catalog, &Change::Shuffle(true)).is_none());
            assert!(off.next(11, catalog, &Change::Resume(false)).is_none());
            assert_eq!(off.effective(11, &available), off, "same fixed choice becomes playable again");
        }
        let only_shuffle = Selection { id: 0, ..saved };
        assert_eq!(only_shuffle.next(11, &missing, &Change::Shuffle(false)),
            Some(Selection { owner: 11, ..Selection::default() }));
    }

    #[test]
    fn w52_startup_mode_distinguishes_default_shuffle_and_unavailable_receipts() {
        let verified = synthetic_catalog();
        let pending = Catalog::default();
        let empty = Catalog::from_inventory(Some(&[]));
        let fixed = Selection { owner: 11, id: 9, shuffle: false, resume: true };
        let shuffled = Selection { shuffle: true, ..fixed };
        let missing = Selection { id: 8, ..fixed };
        let default = Selection { owner: 11, ..Selection::default() };
        let mode = |saved: Selection, owner, catalog: &Catalog| {
            saved.launch_mode(saved.effective(owner, catalog), catalog.available)
        };
        assert_eq!(mode(fixed, 11, &verified), LaunchMode::Fixed(9));
        assert_eq!(mode(shuffled, 11, &verified), LaunchMode::Shuffle);
        assert_eq!(mode(Selection { id: 0, ..shuffled }, 11, &verified), LaunchMode::Shuffle);
        assert_eq!(mode(missing, 11, &verified), LaunchMode::Fallback);
        assert_eq!(mode(fixed, 11, &empty), LaunchMode::Fallback);
        assert_eq!(mode(shuffled, 11, &empty), LaunchMode::Fallback);
        assert_eq!(mode(fixed, 11, &pending), LaunchMode::Pending);
        assert_eq!(mode(default, 11, &pending), LaunchMode::Default);
        assert_eq!(mode(fixed, 12, &verified), LaunchMode::Default);
        assert_eq!(mode(fixed, 11, &verified), LaunchMode::Fixed(9));

        // Replacing an unavailable choice does not erase this owner's wake
        // preference. A change of owner or choosing Default never restores it.
        let choose = Change::Choose(verified.identity(9).cloned());
        assert!(missing.next(11, &verified, &choose).unwrap().resume);
        assert!(missing.next(11, &verified, &Change::Shuffle(true)).unwrap().resume);
        assert!(!missing.next(12, &verified, &choose).unwrap().resume);
        assert!(!missing.next(11, &verified, &Change::Choose(None)).unwrap().resume);
    }

    #[test]
    fn w52_shuffle_keeps_the_verified_remembered_check_but_not_a_fixed_launch() {
        let scope = Scope { owner: 11, epoch: 1, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, shuffle: true, resume: true };
        let catalog = synthetic_catalog();
        let stamp = catalog.stamp();
        let current = saved.effective(scope.owner, &catalog);
        assert_eq!(saved.launch_mode(current, catalog.available), LaunchMode::Shuffle);
        let mut out = Vec::new();
        append_movie_cards(&mut out, scope, stamp, saved, current, &catalog);
        let keys = out.into_iter().map(|row| match row {
            Row::Button { key, checked, .. } => (key, checked),
            _ => panic!("unexpected movie row"),
        }).collect::<Vec<_>>();
        assert_eq!(keys, [
            (catalog.rows[0].key(scope, "select"), true),
            (catalog.rows[0].key(scope, "preview"), false),
        ]);
    }

    #[test]
    fn w52_owned_previews_never_inherit_the_remembered_check() {
        let scope=Scope{owner:11,epoch:2,visit:8,since:0};
        let mut catalog=synthetic_catalog();
        let mut second=catalog.rows[0].clone();
        second.id=18;
        second.playable.as_mut().unwrap().id=18;
        second.name="Distinct synthetic movie".into();
        catalog.rows.push(second);
        for (saved, remembered_checked) in [
            (Selection{owner:11,..Selection::default()}, false),
            (Selection{owner:11,id:9,shuffle:true,resume:true}, true),
            (Selection{owner:11,id:18,shuffle:true,resume:false}, true),
            (Selection{owner:11,id:77,shuffle:true,resume:true}, false),
            (Selection{owner:99,id:9,shuffle:true,resume:true}, false),
        ] {
            let mut rows=Vec::new();
            append_movie_cards(&mut rows,scope,catalog.stamp(),saved,saved.effective(scope.owner,&catalog),&catalog);
            let entries=rows.into_iter().map(|row|match row {
                Row::Button{key,label,checked,..}=>(key,label,checked),
                _=>panic!("expected real card/control"),
            }).collect::<Vec<_>>();
            assert_eq!(entries.len(),4);
            let checked = entries.iter().filter(|(_, _, checked)| *checked)
                .map(|(key, _, _)| key.clone()).collect::<Vec<_>>();
            let expected = if remembered_checked {
                vec![catalog.rows.iter().find(|row| row.id == saved.id).unwrap().key(scope, "select")]
            } else {
                Vec::new()
            };
            assert_eq!(checked, expected);
            assert_eq!(entries[1].0,catalog.rows[0].key(scope,"preview"));
            assert_eq!(entries[3].0,catalog.rows[1].key(scope,"preview"));
            assert!(entries[3].1.contains(catalog.rows[1].name.as_str()));
        }
    }

    #[test]
    fn w49_startup_movie_requests_once_per_live_epoch_and_retry_is_bounded() {
        let mut gate = LoadGate::default();
        gate.observe(None);
        assert!(!gate.may_retry(200.0));
        assert!(gate.request((11, 1), false, 1.0, false));
        assert!(!gate.request((11, 1), false, 100.0, false));
        assert!(!gate.request((11, 1), false, 2.0, true));
        assert!(gate.request((11, 1), false, 16.0, true));
        assert!(!gate.request((11, 1), true, 50.0, true));
        assert!(gate.request((11, 2), false, 51.0, false));
        assert!(gate.request((12, 2), false, 52.0, false));
        assert!(!gate.request((12, 2), false, 53.0, true));
    }

    #[test]
    fn w52_startup_catalog_intro_is_compact_and_never_treats_a_request_as_a_receipt() {
        let mut gate = LoadGate::default();
        let tag = Id::unique("old receipt");
        let changed = Id::unique("new receipt");
        assert!(gate.request((11, 1), false, 1.0, false));
        assert_eq!(catalog_intro_value(false, true, tag, gate, 2.0), t!("Loading…"));
        assert_eq!(catalog_intro_value(false, true, tag, gate, 16.0),
            t!("Startup movie list is unavailable."));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.0),
            t!("You don't own any yet. They're in the Points Shop."));
        assert!(gate.refresh((11, 1), 16.0, tag));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.1), t!("Checking…"));
        assert_eq!(catalog_intro_value(true, false, changed, gate, 16.2),
            t!("Choose an owned startup movie for this device."));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 31.0),
            t!("You don't own any yet. They're in the Points Shop."));
        gate.observe_reply((11, 1), true, changed, MovieReply::None);
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.2),
            t!("You don't own any yet. They're in the Points Shop."));
        gate.observe(Some((12, 2)));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.2),
            t!("You don't own any yet. They're in the Points Shop."));
    }

    #[test]
    fn w52_m27i_movie_help_survives_loading_failure_and_current_catalog() {
        let help = movie_intro_copy(None);
        assert!(!help.is_empty());
        for status in [t!("Loading…"), t!("Startup movie list is unavailable."), t!("Checking…")] {
            assert_eq!(movie_intro_copy(Some(status)), format!("{help}\n{status}"));
        }
        for shuffle in [false, true] {
            let permanent = movie_toggle_note(shuffle, None);
            let unavailable = t!("No verified playable startup movie.");
            assert!(!permanent.is_empty());
            assert_eq!(movie_toggle_note(shuffle, Some(unavailable)),
                format!("{permanent}\n{unavailable}"));
        }
        let scope = Scope { owner: 11, epoch: 1, visit: 3, since: 0 };
        let missing = Catalog::default();
        let available = synthetic_catalog();
        assert_ne!(missing.stamp(), available.stamp());
        for control in ["shuffle", "resume", "default"] {
            let key = fixed_movie_control_key(scope, control);
            assert_ne!(key, fixed_movie_control_key(Scope { visit: 4, ..scope }, control));
            assert_ne!(key, fixed_movie_control_key(Scope { epoch: 2, ..scope }, control));
        }
        let saved = Selection { owner: 11, id: 9, resume: true, shuffle: true };
        assert!(saved.resume);
        assert!(!saved.effective(11, &missing).resume);
        assert!(saved.effective(11, &available).resume);
        assert!(!saved.effective(12, &available).resume);
    }

    #[test]
    fn w52_startup_available_but_missing_media_can_recheck_only_current_catalog() {
        let mut catalog = synthetic_catalog();
        let saved = Selection { owner:11,id:9,resume:true,..Selection::default() };
        assert!(!catalog.needs_available_refresh(saved,11));
        // A remembered movie can disappear while another genuine owned
        // candidate keeps Shuffle effective. Recheck, but never change
        // that owner's remembered selection just to enable a preview.
        assert!(catalog.needs_available_refresh(Selection{id:7,shuffle:true,..saved},11));
        assert!(!catalog.needs_available_refresh(Selection{id:7,shuffle:true,..saved},12));
        assert!(!Catalog::default().needs_available_refresh(saved,11));
        assert!(!Catalog::from_inventory(Some(&[])).needs_available_refresh(saved,12));
        assert!(Catalog::from_inventory(Some(&[])).needs_available_refresh(saved,11));
        catalog.rows[0].playable=None;
        assert!(catalog.needs_available_refresh(saved,11));
        let mut gate=LoadGate::default();
        assert!(!gate.refresh((11,1),0.0,Id::NULL));
        assert!(!gate.request((11,1),true,1.0,false));
        assert!(gate.may_refresh(1.0));
        assert!(gate.refresh((11,1),1.0,Id::NULL));
        assert!(!gate.refresh((11,1),1.0,Id::NULL));
        assert!(!gate.refresh((11,1),15.9,Id::NULL));
        assert!(!gate.refresh((12,2),16.0,Id::NULL));
        assert!(!gate.refresh((11,1),f64::NAN,Id::NULL));
        assert!(gate.refresh((11,1),16.0,Id::NULL));
        assert_eq!(saved.id,9);
        assert!(saved.resume);
        assert!(!gate.request((12,2),true,17.0,false));
        assert!(!gate.refresh((11,1),40.0,Id::NULL));
        assert!(gate.refresh((12,2),17.0,Id::NULL));
    }

    #[test]
    fn w49_startup_movie_owner_changes_do_not_carry_selection_shuffle_or_resume() {
        let catalog = synthetic_catalog();
        let item = catalog.identity(9).unwrap().clone();
        let original = Selection {
            owner: 11,
            id: 9,
            shuffle: true,
            resume: true,
        };
        assert_eq!(
            original.effective(12, &catalog),
            Selection {
                owner: 12,
                ..Default::default()
            }
        );
        assert_eq!(
            original.effective(11, &Catalog::default()),
            Selection {
                owner: 11,
                ..Default::default()
            }
        );
        let next = original
            .next(12, &catalog, &Change::Choose(Some(item.clone())))
            .unwrap();
        assert_eq!(
            next,
            Selection {
                owner: 12,
                id: 9,
                shuffle: false,
                resume: false
            }
        );
        assert!(
            original
                .next(0, &catalog, &Change::Choose(Some(item.clone())))
                .is_none()
        );
        assert!(
            original
                .next(11, &Catalog::default(), &Change::Choose(Some(item.clone())))
                .is_none()
        );
        assert_eq!(
            original.next(11, &catalog, &Change::Choose(None)),
            Some(Selection { owner: 11, ..Default::default() })
        );
        assert_eq!(
            original.next(11, &catalog, &Change::Choose(Some(item.clone()))),
            Some(Selection { shuffle: false, ..original })
        );
        let updated = MovieIdentity {
            url: "https://fixture.invalid/replacement.mp4".into(),
            ..item
        };
        assert!(
            original
                .next(11, &catalog, &Change::Choose(Some(updated)))
                .is_none()
        );
        let fixed = Selection {
            owner: 11,
            id: 9,
            shuffle: false,
            resume: true,
        };
        assert_eq!(
            fixed.next(11, &catalog, &Change::Choose(None)),
            Some(Selection {
                owner: 11,
                ..Default::default()
            })
        );
        assert!(
            fixed
                .next(11, &Catalog::default(), &Change::Shuffle(true))
                .is_none()
        );
    }

    #[test]
    fn w49_startup_movie_invalid_resources_are_not_clickable_and_keys_bind_view() {
        let items = [
            entry(1, 2, "https://fixture.invalid/secret.mp4"),
            entry(1, 2, "ignored"),
            entry(0, 2, ""),
            entry(3, 2, ""),
            entry(4, 2, "javascript:bad"),
        ];
        let catalog = Catalog::from_inventory(Some(&items));
        assert!(catalog.available && !catalog.has_playable());
        assert_eq!(
            catalog.rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            [1, 3, 4]
        );
        assert!(catalog.rows.iter().all(|row| row.thumbnail.is_none()));
        assert!(!Catalog::from_inventory(None).available);
        assert!(Catalog::from_inventory(Some(&[])).available);
        let first = Scope {
            owner: 11,
            epoch: 1,
            visit: 5,
            since: 0,
        };
        let next = Scope { epoch: 2, ..first };
        let current = synthetic_catalog();
        let stamp = current.stamp();
        assert_ne!(first.key(stamp, "select-9"), next.key(stamp, "select-9"));
        assert_ne!(current.rows[0].key(first, "select"), current.rows[0].key(next, "select"));
        assert_ne!(
            first.key(stamp, "select-9"),
            first.key(catalog.stamp(), "select-9")
        );
        assert_eq!(
            first.key(stamp, "preview-9"),
            first.key(current.stamp(), "preview-9")
        );
        let original_row_key = current.rows[0].key(first, "select");
        let mut changed_art = current;
        changed_art.rows[0].thumbnail = Some("changed thumbnail".into());
        assert_ne!(first.key(stamp, "select-9"), first.key(changed_art.stamp(), "select-9"));
        assert_ne!(original_row_key, changed_art.rows[0].key(first, "select"));
    }

    #[test]
    fn m29l_catalog_load_distinguishes_loading_empty_failure_cache_return_and_retry() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 11, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 11, epoch: 2 });
        state.apply(&client::Event::Link(client::Link::Online));
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let playable = |id| ProfileItemChoice {
            id,
            app_id: 42,
            name: format!("Playable {id}"),
            movie: format!("items/42/movie_{id}.mp4"),
            image: format!("items/42/poster_{id}.png"),
            ..Default::default()
        };
        let unavail = |id| ProfileItemChoice {
            id,
            app_id: 42,
            name: format!("Unavailable {id}"),
            image: format!("items/42/poster_{id}.png"),
            ..Default::default()
        };

        let ticket = |generation| model::StartupMovieTicket { owner: 11, epoch: 2, generation };
        let finish = |state: &mut client::State, generation, result| {
            state.apply(&client::Event::StartupMoviesFinished { ticket: ticket(generation), result });
        };
        let begin = |state: &mut client::State, generation| {
            state.apply(&client::Event::StartupMoviesStarted { ticket: ticket(generation) });
        };
        let inventory = |items: Vec<ProfileItemChoice>| {
            let count = items.len();
            let entries = items.into_iter().map(|item| {
                let mp4 = item.movie.clone();
                model::StartupMovieEntry::from_owned(item, &mp4, "").unwrap()
            }).collect();
            model::StartupMovieInventory::from_entries(entries, count).unwrap()
        };

        let mut gate = LoadGate::default();
        // 1. First arrival with no cached receipt dispatches once and enters Loading.
        let catalog = Catalog::current(&state);
        assert!(!catalog.available);
        let stamp = catalog.stamp();
        let reply = MovieReply::observe(&state);
        assert_eq!(reply, MovieReply::None);
        assert!(gate.drive_visit(scope, 10, catalog.available, stamp, reply, 1.0));
        assert_eq!(catalog_intro_status(&catalog, stamp, gate, 1.0), Some(t!("Loading…")));
        assert!(!gate.may_retry(1.0));
        // Same-frame pass 2 and UIW116 5.574s mark keep waiting without resending.
        assert!(!gate.drive_visit(scope, 10, catalog.available, stamp, reply, 1.0));
        assert!(!gate.drive_visit(scope, 11, catalog.available, stamp, reply, 5.574));
        let wait = gate.remaining_wait(catalog.available, stamp, 5.574).unwrap();
        assert!(wait.as_secs_f64() > 10.0 && wait.as_secs_f64() < 11.0);

        // 2. Leaving and returning while the exact ticket is pending must not duplicate it.
        begin(&mut state, 1);
        let pending = MovieReply::observe(&state);
        assert_eq!(pending, MovieReply::Pending(ticket(1)));
        let returned = Scope { visit: scope.visit + 1, ..scope };
        assert!(!gate.drive_visit(returned, 15, catalog.available, stamp, pending, 5.8));
        let mut joining = LoadGate::default();
        assert!(!joining.drive_visit(returned, 15, false, stamp, pending, 5.8));
        assert!(joining.remaining_wait(false, stamp, 5.8).is_some());
        assert_eq!(catalog_intro_status(&catalog, stamp, gate, 5.8), Some(t!("Loading…")));

        // 3. A real movie-ticket failure terminates loading before 15s.
        finish(&mut state, 1, Err(model::StartupMovieFailure::RequestFailed));
        let catalog = Catalog::current(&state);
        assert!(!catalog.available);
        let err_reply = MovieReply::observe(&state);
        assert_eq!(err_reply, MovieReply::Failed(ticket(1)));
        assert!(!gate.drive_visit(returned, 16, catalog.available, stamp, err_reply, 6.0));
        assert!(gate.may_retry(6.0));
        assert_eq!(
            catalog_intro_status(&catalog, stamp, gate, 6.0),
            Some(t!("Startup movie list is unavailable.")),
        );
        assert!(gate.remaining_wait(catalog.available, stamp, 6.0).is_none());

        // 4. Explicit Retry re-arms Loading once and blocks immediate double-tap.
        assert!(gate.request_with_reply(returned.login(), false, 6.5, true, err_reply));
        assert!(!gate.request_with_reply(returned.login(), false, 6.6, true, err_reply));
        assert!(!gate.drive_visit(returned, 17, false, stamp, err_reply, 6.7));
        assert_eq!(catalog_intro_status(&catalog, stamp, gate, 6.7), Some(t!("Loading…")));
        assert!(!gate.may_retry(6.7));

        // 5. An unrelated profile success, even with matching identity, cannot
        // authorize a catalog or terminate the second read. Repeated errors
        // of the same kind still settle when they have a new movie ticket.
        begin(&mut state, 2);
        state.apply(&client::Event::ProfileEdit(Ok(model::ProfileEdit {
            persona_name: "synthetic profile only".into(),
            startup_movies_owner: 11,
            startup_movies_epoch: 2,
            startup_movies: vec![playable(99)],
            ..Default::default()
        })));
        let catalog = Catalog::current(&state);
        assert!(!catalog.available);
        let pending = MovieReply::observe(&state);
        assert_eq!(pending, MovieReply::Pending(ticket(2)));
        assert!(!gate.drive_visit(returned, 18, false, stamp, pending, 6.9));
        assert!(!gate.may_retry(6.9));
        finish(&mut state, 1, Ok(inventory(vec![playable(100)])));
        assert_eq!(MovieReply::observe(&state), pending, "late old ticket must not settle retry");
        finish(&mut state, 2, Err(model::StartupMovieFailure::RequestFailed));
        let retry_failed = MovieReply::observe(&state);
        assert_eq!(retry_failed, MovieReply::Failed(ticket(2)));
        assert!(!gate.drive_visit(returned, 19, false, stamp, retry_failed, 7.0));
        assert!(gate.may_retry(7.0));
        assert_eq!(
            catalog_intro_status(&catalog, stamp, gate, 7.0),
            Some(t!("Startup movie list is unavailable.")),
        );

        // 6. Returning after failure launches exactly one new read.
        let revisit = Scope { visit: scope.visit + 2, ..scope };
        assert!(gate.drive_visit(revisit, 25, false, stamp, retry_failed, 8.0));
        assert_eq!(catalog_intro_status(&catalog, stamp, gate, 8.0), Some(t!("Loading…")));
        assert!(!gate.drive_visit(revisit, 26, false, stamp, retry_failed, 8.1));

        // 7. Independently verified empty owned catalog is cached across returns.
        begin(&mut state, 3);
        finish(&mut state, 3, Ok(inventory(vec![])));
        let empty = Catalog::current(&state);
        assert!(empty.available && empty.rows.is_empty());
        let empty_stamp = empty.stamp();
        let empty_reply = MovieReply::observe(&state);
        assert!(!gate.drive_visit(revisit, 27, empty.available, empty_stamp, empty_reply, 9.0));
        assert_eq!(
            catalog_intro_status(&empty, empty_stamp, gate, 9.0),
            Some(t!("You don't own any yet. They're in the Points Shop.")),
        );
        assert!(gate.remaining_wait(empty.available, empty_stamp, 9.0).is_none());
        let cached_return = Scope { visit: scope.visit + 3, ..scope };
        assert!(!gate.drive_visit(cached_return, 40, empty.available, empty_stamp, empty_reply, 30.0));

        // 8. Owned mixed catalog groups playable items before unavailable ones and stays cached.
        begin(&mut state, 4);
        let mixed_inventory = inventory(vec![unavail(3), playable(9), unavail(1), playable(5)]);
        finish(&mut state, 4, Ok(mixed_inventory.clone()));
        let mixed = Catalog::current(&state);
        assert!(mixed.available);
        assert_eq!(
            mixed.rows.iter().map(|r| (r.id, r.playable.is_some())).collect::<Vec<_>>(),
            vec![(5, true), (9, true), (1, false), (3, false)],
        );
        let mixed_stamp = mixed.stamp();
        let mixed_reply = MovieReply::observe(&state);
        assert!(!gate.drive_visit(cached_return, 41, mixed.available, mixed_stamp, mixed_reply, 31.0));
        assert_eq!(catalog_intro_status(&mixed, mixed_stamp, gate, 31.0), None);
        assert!(!gate.drive_visit(Scope { visit: scope.visit + 4, ..scope }, 50,
            mixed.available, mixed_stamp, mixed_reply, 35.0));

        // 9. Explicit refresh on available catalog that then fails retires Checking immediately.
        assert!(gate.refresh((11, 2), 35.0, mixed_stamp));
        assert_eq!(catalog_intro_status(&mixed, mixed_stamp, gate, 35.2), Some(t!("Checking…")));
        assert!(gate.remaining_wait(mixed.available, mixed_stamp, 35.2).is_some());
        begin(&mut state, 5);
        // An equivalent fresh inventory still ends Checking when its generation advances.
        finish(&mut state, 5, Ok(mixed_inventory));
        assert_eq!(Catalog::current(&state).stamp(), mixed_stamp);
        assert!(!gate.drive_visit(Scope { visit: scope.visit + 4, ..scope }, 51,
            true, mixed_stamp, MovieReply::observe(&state), 36.0));
        assert_eq!(catalog_intro_status(&mixed, mixed_stamp, gate, 36.0), None);
        assert!(gate.remaining_wait(true, mixed_stamp, 36.0).is_none());

        assert!(gate.refresh((11, 2), 50.0, mixed_stamp));
        begin(&mut state, 6);
        finish(&mut state, 6, Err(model::StartupMovieFailure::RequestFailed));
        let dropped = Catalog::current(&state);
        assert!(!dropped.available);
        let drop_reply = MovieReply::observe(&state);
        assert!(!gate.drive_visit(Scope { visit: scope.visit + 4, ..scope }, 52,
            dropped.available, dropped.stamp(), drop_reply, 51.0));
        assert!(gate.may_retry(51.0));
        assert_eq!(
            catalog_intro_status(&dropped, dropped.stamp(), gate, 51.0),
            Some(t!("Startup movie list is unavailable.")),
        );

        // 10. Link drop retires ownership and new epoch cleanly starts a first-arrival read.
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!Catalog::current(&state).available);
        gate.observe(None);
        state.apply(&client::Event::LaunchEpoch { owner: 11, epoch: 3 });
        state.apply(&client::Event::Link(client::Link::Online));
        let fresh_scope = Scope { owner: 11, epoch: 3, visit: 9, since: 1 };
        let fresh_cat = Catalog::current(&state);
        let fresh_reply = MovieReply::observe(&state);
        assert!(gate.drive_visit(fresh_scope, 60, fresh_cat.available, fresh_cat.stamp(), fresh_reply, 60.0));
    }

    #[test]
    fn m29l_two_line_toggles_never_repeat_loading_or_squeeze_cards_across_states_and_scales() {
        use crate::bigpicture::steam_skin_settings::{settings_toggle_geometry, MIN_TOUCH_TARGET_PX};

        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let heading = loc("#Settings_Customization_StartupVideo", "Startup Movie");
        let shuffle_help = movie_toggle_note(true, None);
        let resume_help = movie_toggle_note(false, None);
        let playable_item = ProfileItemChoice {
            id: 5,
            app_id: 42,
            name: "Synthetic Playable".into(),
            movie: "items/42/movie_5.mp4".into(),
            image: "items/42/poster_5.png".into(),
            ..Default::default()
        };
        let unavail_item = ProfileItemChoice {
            id: 3,
            app_id: 42,
            name: "Synthetic Unavailable".into(),
            image: "items/42/poster_3.png".into(),
            ..Default::default()
        };

        let mut loading_gate = LoadGate::default();
        assert!(loading_gate.request((11, 2), false, 1.0, false));
        let mut failed_gate = loading_gate;
        failed_gate.observe_reply(
            (11, 2),
            false,
            Catalog::default().stamp(),
            MovieReply::Failed(model::StartupMovieTicket { owner: 11, epoch: 2, generation: 1 }),
        );
        let mut ready_gate = LoadGate::default();
        ready_gate.observe(Some((11, 2)));

        let empty_cat = Catalog::from_inventory(Some(&[]));
        let unavail_only = Catalog::from_inventory(Some(&[unavail_item.clone()]));
        let mixed_cat = Catalog::from_inventory(Some(&[unavail_item, playable_item]));
        let default_sel = Selection { owner: 11, ..Selection::default() };
        let fixed_sel = Selection { owner: 11, id: 5, shuffle: false, resume: true };

        let cases = [
            ("loading", Catalog::default(), loading_gate, default_sel, 5.574, Some(t!("Loading…")), false),
            ("failed", Catalog::default(), failed_gate, default_sel, 5.574, Some(t!("Startup movie list is unavailable.")), true),
            ("empty", empty_cat, ready_gate, default_sel, 6.0, Some(t!("You don't own any yet. They're in the Points Shop.")), false),
            ("unavail-only", unavail_only, ready_gate, default_sel, 6.0, Some(t!("No verified playable startup movie.")), true),
            ("mixed-default", mixed_cat.clone(), ready_gate, default_sel, 6.0, None, true),
            ("mixed-selected", mixed_cat, ready_gate, fixed_sel, 6.0, None, true),
        ];

        let mut recorded_notes: Vec<(String, String)> = Vec::new();
        for (name, catalog, gate, saved, now, expected_status, expect_retry) in cases {
            let mut rows = Vec::new();
            let stamp = catalog.stamp();
            append_online_movie_rows(
                &mut rows,
                heading.clone(),
                scope,
                &catalog,
                stamp,
                gate,
                saved,
                now,
                None,
                false,
            );
            // Row 0: single authoritative intro carries status once.
            let Row::Info { value: intro_value, .. } = &rows[0] else {
                panic!("{name}: expected intro Info row");
            };
            assert_eq!(intro_value, &movie_intro_copy(expected_status), "{name}");

            // Rows 1 & 2: official two-line toggles never stack Loading or status text.
            let Row::Toggle { key: sk, note: sn, .. } = &rows[1] else {
                panic!("{name}: expected shuffle toggle");
            };
            let Row::Toggle { key: rk, note: rn, .. } = &rows[2] else {
                panic!("{name}: expected resume toggle");
            };
            assert_eq!(sk, &fixed_movie_control_key(scope, "shuffle"));
            assert_eq!(rk, &fixed_movie_control_key(scope, "resume"));
            assert_eq!(sn, &shuffle_help, "{name}: shuffle note must stay two-line");
            assert_eq!(rn, &resume_help, "{name}: resume note must stay two-line");
            for note in [sn, rn] {
                assert!(!note.contains('\n'), "{name}: toggle note must not stack lines");
                assert!(!note.contains(t!("Loading…")), "{name}: toggle must not repeat Loading");
                assert!(!note.contains(t!("Startup movie list is unavailable.")));
                assert!(!note.contains(t!("No verified playable startup movie.")));
            }
            recorded_notes.push((sn.clone(), rn.clone()));

            // Row 3: Default card immediately follows the two switches without extra rows between.
            let Row::Button { key: dk, .. } = &rows[3] else {
                panic!("{name}: expected Default card at index 3");
            };
            assert_eq!(dk, &fixed_movie_control_key(scope, "default"));

            // Loading text appears at most once across the entire section.
            let loading_mentions = rows.iter().filter(|row| match row {
                Row::Info { label, value } => label.contains(t!("Loading…")) || value.contains(t!("Loading…")),
                Row::Toggle { label, note, .. } => label.contains(t!("Loading…")) || note.contains(t!("Loading…")),
                Row::Button { label, .. } => label.contains(t!("Loading…")),
                _ => false,
            }).count();
            assert_eq!(loading_mentions, usize::from(name == "loading"), "{name}");

            let has_retry = rows.iter().any(|row| matches!(
                row,
                Row::Button { key, .. } if key == &scope.key(stamp, "retry")
            ));
            assert_eq!(has_retry, expect_retry, "{name}");

            if name == "mixed-selected" {
                let card_keys = rows.iter().filter_map(|row| match row {
                    Row::Button { key, .. } if key != &fixed_movie_control_key(scope, "default")
                        && key != &scope.key(stamp, "retry") => Some(key.clone()),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(card_keys, vec![
                    catalog.rows[0].key(scope, "select"),
                    catalog.rows[0].key(scope, "preview"),
                    catalog.rows[1].key(scope, "unavailable"),
                ]);
            }
        }

        // Measured toggle heights stay identical across Loading/Failed/Empty/Ready states.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for scale in [1.0f32, 1.25, 1.42, 1.5] {
                for width in [400.0f32, 1007.0] {
                    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 64.0 * scale));
                    let room = settings_toggle_geometry(bounds, scale, true).label.width().max(1.0);
                    let measure = |title: &str, note: &str| {
                        let lg = super::super::layout_wrapped(
                            ui.painter(), title, egui::FontId::proportional(16.0 * scale),
                            egui::Color32::WHITE, room, 2,
                        );
                        let ng = super::super::layout_wrapped(
                            ui.painter(), note, egui::FontId::proportional(12.0 * scale),
                            egui::Color32::GRAY, room, 3,
                        );
                        let h = super::super::steam_field_height(lg.size().y, ng.size().y, true, scale);
                        let row = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, h));
                        let geom = settings_toggle_geometry(row, scale, true);
                        assert!(h >= MIN_TOUCH_TARGET_PX);
                        assert!(row.contains_rect(geom.track) && row.contains_rect(geom.label));
                        assert!(geom.label.right() < geom.track.left());
                        h
                    };
                    let s_title = loc("#Settings_Customization_StartupVideo_Shuffle", "Shuffle Startup Movie");
                    let r_title = loc("#Settings_Customization_StartupVideo_Resume", "Use as Wake Movie");
                    let first_pair = (
                        measure(&s_title, &recorded_notes[0].0),
                        measure(&r_title, &recorded_notes[0].1),
                    );
                    for (sn, rn) in &recorded_notes[1..] {
                        assert_eq!(measure(&s_title, sn), first_pair.0);
                        assert_eq!(measure(&r_title, rn), first_pair.1);
                    }
                }
            }
        });
        textures.finish(&mut out);
    }
}
