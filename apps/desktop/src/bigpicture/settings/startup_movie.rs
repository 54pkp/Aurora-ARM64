//! Settings-side startup movie controls. Authority comes strictly from the
//! current authenticated inventory (or this owner's verified local cache while
//! offline) and the shared preview handoff; on-demand caching delegates to the
//! managed `startup_movie::owned_cache` module.

use super::*;
use crate::bigpicture::startup_movie::owned_cache::{
    self, AssetSpec, CacheStatus, LoginScope, OfflineStatus, VerifiedClip,
};
use model::ProfileItemChoice;
use std::cell::Cell;
use std::collections::HashMap;

const REQUEST_WAIT: f64 = 15.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    owner: u64,
    epoch: u64,
    visit: u64,
    since: u64,
}

impl Scope {
    fn capture_authenticated(bp: &BigPicture, f: &Frame<'_>) -> Option<(Self, bool)> {
        let state = &f.app.state;
        (listed_dropdown_root(bp)
            && bp.settings.section == APPEARANCE
            && !bp.settings.steam_theme_nav.is_open()
            && !bp.in_game()
            && !f.app.demo
            && !f.app.exiting
            && state.account != "demo"
            && state.phase == client::state::Phase::LoggedIn
            && state.steam_id != 0
            && state.launch_epoch != 0)
            .then_some((
                Self {
                    owner: state.steam_id,
                    epoch: state.launch_epoch,
                    visit: bp.page_focus_epoch,
                    since: bp.page_since.to_bits(),
                },
                state.online(),
            ))
    }

    fn login(self) -> (u64, u64) {
        (self.owner, self.epoch)
    }

    fn login_scope(self) -> LoginScope {
        LoginScope {
            owner: self.owner,
            epoch: self.epoch,
        }
    }

    fn key(self, witness: Id, control: &str) -> String {
        format!(
            "startup-movie-{:016x}-{control}",
            Id::new((self, witness)).value()
        )
    }

    fn current(self, bp: &BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
        self.current_for(true, bp, f, ctx)
    }

    fn current_for(
        self,
        online_required: bool,
        bp: &BigPicture,
        f: &Frame<'_>,
        ctx: &egui::Context,
    ) -> bool {
        !ctx.will_discard()
            && super::super::super::handoff::focused(ctx)
            && Self::capture_authenticated(bp, f)
                .is_some_and(|(now, online)| now == self && online == online_required)
    }
}

// Actual accepted CM ticket, never a hash of generic profile content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MovieReply {
    #[default]
    None,
    Pending(model::StartupMovieTicket),
    Ready(model::StartupMovieTicket),
    Failed(model::StartupMovieTicket),
}
impl MovieReply {
    fn observe(state: &client::State) -> Self {
        let Some(receipt) = state.startup_movies_receipt() else { return Self::None; };
        match &receipt.status {
            model::StartupMovieStatus::Pending => Self::Pending(receipt.ticket),
            model::StartupMovieStatus::Ready(_) => Self::Ready(receipt.ticket),
            model::StartupMovieStatus::Failed(_) => Self::Failed(receipt.ticket),
        }
    }
    fn ticket(self) -> Option<model::StartupMovieTicket> {
        match self {
            Self::None => None,
            Self::Pending(ticket) | Self::Ready(ticket) | Self::Failed(ticket) => Some(ticket),
        }
    }
}

const RETRY_MIN: f64 = 0.25;
#[derive(Clone, Copy, Debug, Default)]
struct LoadGate {
    login: Option<(u64, u64)>,
    requested_at: Option<f64>,
    refreshing: bool,
    waiting: bool,
    last_visit: Option<(u64, u64)>,
    last_frame: Option<u64>,
    // New read must advance the last observed actor generation. A retry
    // cannot be completed by a late result from the previous generation.
    floor: u64,
    generation: u64,
    // A timed-out command with no accepted ticket is ambiguous. Consume
    // possible earlier acknowledgments conservatively, never bless one as
    // the newer retry. A further explicit retry can recover if one was lost.
    unacknowledged: u8,
    failed: bool,
}
impl LoadGate {
    fn observe(&mut self, login: Option<(u64, u64)>) {
        if self.login != login { *self = Self { login, ..Self::default() }; }
    }
    fn observe_reply(&mut self, login: (u64, u64), reply: MovieReply, now: f64) {
        self.observe(Some(login));
        let Some(ticket) = reply.ticket() else { return; };
        if (ticket.owner, ticket.epoch) != login || ticket.generation == 0
            || ticket.generation <= self.floor || ticket.generation < self.generation
        { return; }
        let fresh = ticket.generation > self.generation;
        self.generation = ticket.generation;
        if fresh && self.unacknowledged != 0 {
            self.unacknowledged -= 1;
            self.floor = ticket.generation;
            return;
        }
        match reply {
            MovieReply::Pending(_) => {
                if fresh && !self.waiting {
                    // Adopt an existing accepted startup read rather than duplicate it.
                    self.requested_at = Some(now);
                    self.waiting = true;
                    self.failed = false;
                }
            }
            MovieReply::Ready(_) | MovieReply::Failed(_) => {
                self.waiting = false;
                self.refreshing = false;
                self.failed = matches!(reply, MovieReply::Failed(_));
                if self.failed && fresh && self.requested_at.is_none() { self.requested_at = Some(now); }
            }
            MovieReply::None => {}
        }
    }
    fn timed_out(self, now: f64) -> bool {
        self.waiting && now.is_finite()
            && self.requested_at.is_some_and(|at| now - at >= REQUEST_WAIT)
    }
    fn may_retry(self, now: f64) -> bool {
        self.login.is_some() && now.is_finite()
            && self.requested_at.is_some_and(|at| now - at >= RETRY_MIN)
            && (self.failed || self.timed_out(now))
    }
    fn may_refresh(self, now: f64) -> bool {
        self.login.is_some() && now.is_finite()
            && (!self.waiting || self.timed_out(now))
            && self.requested_at.is_none_or(|at| now - at >= REQUEST_WAIT)
    }
    fn start(&mut self, now: f64, refreshing: bool) {
        if self.waiting && self.generation == self.floor {
            self.unacknowledged = self.unacknowledged.saturating_add(1);
        }
        self.floor = self.generation;
        self.requested_at = Some(now);
        self.refreshing = refreshing;
        self.waiting = true;
        self.failed = false;
    }
    fn refresh(&mut self, login: (u64, u64), now: f64, reply: MovieReply) -> bool {
        if self.login != Some(login) { return false; }
        self.observe_reply(login, reply, now);
        if !self.may_refresh(now) { return false; }
        self.start(now, true);
        true
    }
    #[cfg(test)]
    fn request(&mut self, login: (u64, u64), available: bool, now: f64, retry: bool) -> bool {
        self.request_with_reply(login, available, now, retry, MovieReply::None)
    }
    fn request_with_reply(&mut self, login: (u64, u64), available: bool, now: f64,
        retry: bool, reply: MovieReply) -> bool
    {
        self.observe_reply(login, reply, now);
        if !now.is_finite() || available
            || (self.requested_at.is_some() && !(retry && self.may_retry(now)))
        { return false; }
        self.start(now, false);
        true
    }
    fn drive_visit(&mut self, scope: Scope, frame: u64, available: bool, _stamp: Id,
        reply: MovieReply, now: f64) -> bool
    {
        let login = scope.login();
        self.observe_reply(login, reply, now);
        let visit = (scope.visit, scope.since);
        let returned = self.last_visit.is_some_and(|prev| prev != visit)
            || self.last_frame.is_some_and(|prev| frame > prev.saturating_add(1));
        self.last_visit = Some(visit);
        self.last_frame = Some(frame);
        if available { return false; }
        self.request_with_reply(login, false, now, returned && self.may_retry(now), reply)
    }
    fn remaining_wait(self, _available: bool, _stamp: Id, now: f64) -> Option<std::time::Duration> {
        if !now.is_finite() { return None; }
        let at = self.requested_at?;
        let limit = if self.waiting { REQUEST_WAIT } else if self.failed { RETRY_MIN } else { return None; };
        let elapsed = now - at;
        (elapsed >= 0.0 && elapsed < limit)
            .then(|| std::time::Duration::from_secs_f64(limit - elapsed))
    }
}
thread_local! {
    static LOAD: Cell<LoadGate> = const { Cell::new(LoadGate {
        login: None, requested_at: None, refreshing: false, waiting: false,
        last_visit: None, last_frame: None, floor: 0, generation: 0, unacknowledged: 0, failed: false,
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
    generation: u64,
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
            generation: 0,
            rows,
        }
    }

    fn from_offline_clips(clips: &[VerifiedClip]) -> Self {
        let mut rows: Vec<OwnedRow> = Vec::new();
        for clip in clips {
            if clip.item_id == 0 || rows.iter().any(|r| r.id == clip.item_id) {
                continue;
            }
            let playable = clip.format.local_player_supported().then(|| MovieIdentity {
                id: clip.item_id,
                app: clip.app_id,
                url: clip.source_url.clone(),
            });
            rows.push(OwnedRow {
                id: clip.item_id,
                name: clip.name.clone(),
                playable,
                thumbnail: clip.thumbnail.clone(),
            });
        }
        rows.sort_by_key(|row| (row.playable.is_none(), row.id));
        Self {
            available: true,
            generation: 0,
            rows,
        }
    }

    fn current(state: &client::State) -> Self {
        // C05's real owner/epoch/armed/online receipt. The generic cached
        // ProfileEdit may contain unrelated data and is not a freshness proof.
        let mut catalog = Self::from_inventory(state.owned_startup_movies());
        catalog.generation = state.startup_movies_receipt().map_or(0, |receipt| receipt.ticket.generation);
        catalog
    }

    fn for_gate(mut self, gate: LoadGate, login: (u64, u64)) -> Self {
        if gate.login == Some(login) && gate.waiting && self.generation <= gate.floor {
            self.available = false;
            self.rows.clear();
        }
        self
    }

    fn offline_for(scope: Scope) -> Self {
        let login = scope.login_scope();
        let clips = owned_cache::offline_catalog(login);
        // Zero queries the current login's receipt without probing any item.
        if clips.is_empty() && owned_cache::offline_status(login, 0) == OfflineStatus::Unconfirmed {
            return Self::default();
        }
        Self::from_offline_clips(&clips)
    }

    fn current_for(scope: Scope, online: bool, state: &client::State) -> Self {
        if online {
            Self::current(state).for_gate(LOAD.with(Cell::get), scope.login())
        } else {
            Self::offline_for(scope)
        }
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

    fn resume_preference(self, owner: u64) -> bool {
        owner != 0 && self.owner == owner && self.resume
    }

    fn can_set_resume(self, current: Self, wanted: bool) -> bool {
        current.id != 0 || current.shuffle || (!wanted && self.resume_preference(current.owner))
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
            Change::Resume(value) if self.can_set_resume(next, *value) => next.resume = *value,
            _ => return None,
        }
        // A temporary inventory gap invalidates playback, not the owner's
        // stored choice. Restore that choice before judging the saved wake
        // preference: disabling shuffle must not mistake an unavailable fixed
        // movie for an explicit Default selection. Turning wake off is a
        // preference-only action, not permission to play an unverified item.
        if self.owner == owner && !matches!(intent, Change::Choose(_)) {
            next.id = self.id;
            if matches!(intent, Change::Resume(_)) {
                next.shuffle = self.shuffle;
            }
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

fn still_current_catalog(
    scope: Scope,
    expected: Id,
    online: bool,
    bp: &BigPicture,
    f: &Frame<'_>,
    ctx: &egui::Context,
) -> Option<Catalog> {
    if !scope.current_for(online, bp, f, ctx) {
        return None;
    }
    let catalog = Catalog::current_for(scope, online, &f.app.state);
    (catalog.stamp() == expected).then_some(catalog)
}

fn still_current(
    scope: Scope,
    expected: Id,
    bp: &BigPicture,
    f: &Frame<'_>,
    ctx: &egui::Context,
) -> Option<Catalog> {
    still_current_catalog(scope, expected, true, bp, f, ctx)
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

fn change_act_for(
    scope: Scope,
    stamp: Id,
    observed: Selection,
    online: bool,
    change: Change,
) -> Act {
    act(move |bp, f, ctx| {
        let Some(catalog) = still_current_catalog(scope, stamp, online, bp, f, ctx) else {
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

fn row_asset_spec(owner: u64, item: &MovieIdentity, name: &str, thumbnail: Option<&str>) -> Option<AssetSpec> {
    AssetSpec::from_parts(owner, item.id, item.app, &item.url, name, thumbnail)
}

fn select_movie_act(
    scope: Scope,
    stamp: Id,
    observed: Selection,
    item: MovieIdentity,
    online: bool,
) -> Act {
    act(move |bp, f, ctx| {
        let Some(catalog) = still_current_catalog(scope, stamp, online, bp, f, ctx) else {
            changed_notice(f);
            return;
        };
        if Selection::read(f) != observed {
            changed_notice(f);
            return;
        }
        if let Some(next) = observed.next(scope.owner, &catalog, &Change::Choose(Some(item.clone()))) {
            next.apply(f);
            ctx.request_repaint();
        } else {
            changed_notice(f);
        }
    })
}

/// Only the real same-request capacity rejection gets this passive message.
/// Translation is local to the settings surface, matching the project's
/// five-language inline guidance pattern without a new preference or action.
fn movie_download_room_notice(result: Result<(), owned_cache::DownloadRejection>) -> Option<&'static str> {
    if result != Err(owned_cache::DownloadRejection::NoSlot) { return None; }
    Some(match i18n::language() {
        i18n::Lang::English => "Both download slots are busy. Wait for one to finish or cancel one, then choose Download or Retry again.",
        i18n::Lang::French => "Deux téléchargements sont en cours. Attendez la fin de l’un d’eux ou annulez-en un, puis choisissez à nouveau Télécharger ou Réessayer.",
        i18n::Lang::Spanish => "Hay dos descargas en curso. Espera a que termine una o cancela una y vuelve a elegir Descargar o Reintentar.",
        i18n::Lang::Russian => "Уже идут две загрузки. Дождитесь завершения одной или отмените её, затем снова выберите «Загрузить» или «Повторить».",
        i18n::Lang::SimplifiedChinese => "两个下载槽位已满。等待一项完成或取消一项，再按下载或重试。",
    })
}


fn emit_movie_download_feedback(actions: &mut Vec<Action>, result: Result<(), owned_cache::DownloadRejection>) {
    if let Some(notice) = movie_download_room_notice(result) {
        actions.push(Action::Toast(notice.into()));
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheCta {
    Download,
    Cancel,
    Retry,
}

impl CacheCta {
    fn admits(self, status: Option<CacheStatus>) -> bool {
        Self::for_status(status) == Some(self)
    }

    fn for_status(status: Option<CacheStatus>) -> Option<Self> {
        match status {
            Some(CacheStatus::NotDownloaded) => Some(Self::Download),
            Some(CacheStatus::Downloading) => Some(Self::Cancel),
            Some(CacheStatus::Failed) => Some(Self::Retry),
            Some(CacheStatus::Downloaded | CacheStatus::CachedOnly) | None => None,
        }
    }
}

fn cache_cta_act(
    scope: Scope,
    stamp: Id,
    item: MovieIdentity,
    name: String,
    thumbnail: Option<String>,
    rendered: CacheCta,
) -> Act {
    act(move |bp, f, ctx| {
        if !still_current(scope, stamp, bp, f, ctx).is_some_and(|catalog| catalog.admits(&item)) {
            changed_notice(f);
            return;
        }
        let Some(spec) = row_asset_spec(scope.owner, &item, &name, thumbnail.as_deref()) else {
            return;
        };
        let login = scope.login_scope();
        // A worker receipt can change this control without moving the CM
        // catalog stamp. An old Download/Retry/Cancel must not act as the
        // control in its place. Leave the new control for a fresh input.
        if !rendered.admits(owned_cache::status_of(login, &spec)) {
            ctx.request_repaint();
            return;
        }
        match rendered {
            CacheCta::Download | CacheCta::Retry => {
                let result = owned_cache::request_download(f.app._rt.handle(), ctx, login, spec);
                emit_movie_download_feedback(f.actions, result);
            }
            CacheCta::Cancel => {
                owned_cache::cancel_download(login, &spec.key());
            }
        }
        ctx.request_repaint();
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
            let send = gate.refresh(scope.login(), f.now, MovieReply::observe(&f.app.state));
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

#[cfg(test)]
fn append_movie_cards(
    out: &mut Vec<Row>, scope: Scope, stamp: Id, observed: Selection, current: Selection,
    catalog: &Catalog,
) {
    append_movie_cards_with_cache(
        out,
        scope,
        stamp,
        observed,
        current,
        catalog,
        true,
        &HashMap::new(),
    );
}

fn append_movie_cards_with_cache(
    out: &mut Vec<Row>,
    scope: Scope,
    stamp: Id,
    observed: Selection,
    current: Selection,
    catalog: &Catalog,
    online: bool,
    cache_statuses: &HashMap<u64, CacheStatus>,
) {
    // The official group is a download receipt, not an inference from the
    // availability of a remote source or a poster. Keep unknown and offline
    // cards in their ordinary order; partition only explicit NotDownloaded.
    let not_downloaded = |row: &OwnedRow| online
        && row.playable.is_some()
        && cache_statuses.get(&row.id) == Some(&CacheStatus::NotDownloaded);
    let ordered = catalog.rows.iter().filter(|row| !not_downloaded(row))
        .chain(catalog.rows.iter().filter(|row| not_downloaded(row)));
    let mut group_started = false;
    // Selection actions keep the full original catalog fence. Preview actions
    // instead recheck the actual movie, not the whole inventory snapshot.
    for row in ordered {
        if !group_started && not_downloaded(row) {
            out.push(info(
                loc("#Settings_Customization_StartupVideo_NotDownloaded", "Not Downloaded"), "",
            ));
            group_started = true;
        }
        if let Some(item) = &row.playable {
            let select_key = row.key(scope, "select");
            let status = cache_statuses.get(&row.id).copied();
            if let Some(status) = status {
                let offline_thumb = (!online && status == CacheStatus::Downloaded)
                    .then(|| row.thumbnail.clone())
                    .flatten();
                owned_cache::publish_card_readout(select_key.clone(), row.id, status, offline_thumb);
            }
            out.push(row_button(
                select_key,
                icons::PLAY,
                row.name.clone(),
                // The verified remembered choice stays checked while the
                // separate Shuffle toggle controls playback. A missing item
                // or a different login never receives a check.
                current.id == row.id,
                select_movie_act(
                    scope,
                    stamp,
                    observed,
                    item.clone(),
                    online,
                ),
            ));
            // Preserve the separate scoped Act and focus ID. The Steam
            // Settings renderer lays this adjacent action inside the same card.
            // Preview does not select the movie or change launch/shuffle/wake.
            {
                let item = item.clone();
                let opener = Id::unique(("bp-set-row", APPEARANCE, row.key(scope, "preview").as_str()));
                out.push(row_button(
                    row.key(scope, "preview"),
                    icons::EYE,
                    format!("{} · {}", t!("Preview startup movie"), row.name),
                    false,
                    act(move |bp, f, ctx| {
                        if !scope.current_for(online, bp, f, ctx)
                            || !preview_admitted(
                                observed,
                                Selection::read(f),
                                &Catalog::current_for(scope, online, &f.app.state),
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
            if online {
                match CacheCta::for_status(status) {
                    Some(CacheCta::Download) => {
                        out.push(row_button(
                            row.key(scope, "cache-download"),
                            icons::DOWNLOAD,
                            format!("{} · {}", t!("Download"), row.name),
                            false,
                            cache_cta_act(
                                scope,
                                stamp,
                                item.clone(),
                                row.name.clone(),
                                row.thumbnail.clone(),
                                CacheCta::Download,
                            ),
                        ));
                    }
                    Some(CacheCta::Cancel) => {
                        out.push(row_button(
                            row.key(scope, "cache-cancel"),
                            icons::X,
                            format!("{} · {}", t!("Cancel"), row.name),
                            false,
                            cache_cta_act(
                                scope,
                                stamp,
                                item.clone(),
                                row.name.clone(),
                                row.thumbnail.clone(),
                                CacheCta::Cancel,
                            ),
                        ));
                    }
                    Some(CacheCta::Retry) => {
                        out.push(row_button(
                            row.key(scope, "cache-retry"),
                            icons::REFRESH,
                            format!("{} · {}", t!("Retry"), row.name),
                            false,
                            cache_cta_act(
                                scope,
                                stamp,
                                item.clone(),
                                row.name.clone(),
                                row.thumbnail.clone(),
                                CacheCta::Retry,
                            ),
                        ));
                    }
                    None => {}
                }
            }
        } else {
            // No local decoder: keep the verified poster cache-only and
            // the card passive, with neither selection nor preview action.
            let key = row.key(scope, "unavailable");
            if cache_statuses.get(&row.id) == Some(&CacheStatus::CachedOnly) {
                owned_cache::publish_card_readout(
                    key.clone(), row.id, CacheStatus::CachedOnly,
                    if online { None } else { row.thumbnail.clone() },
                );
            }
            out.push(row_button(
                key,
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
fn catalog_intro_value(available: bool, empty: bool, _stamp: Id, gate: LoadGate, now: f64) -> &'static str {
    if gate.refreshing && gate.waiting && !gate.timed_out(now) {
        t!("Checking…")
    } else if !available {
        if gate.failed || gate.timed_out(now) { t!("Startup movie list is unavailable.") }
        else { t!("Loading…") }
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

fn offline_intro_status(catalog: &Catalog, active: bool) -> &'static str {
    if !catalog.available {
        t!("Offline: Steam hasn't confirmed your startup movie list yet.")
    } else if catalog.has_playable() {
        if active {
            t!("Offline: your startup movie selection is available from cache.")
        } else {
            t!("Offline: cached startup movies are available.")
        }
    } else if catalog.rows.is_empty() {
        t!("Offline: no verified startup movies are cached.")
    } else {
        t!("Offline: this device can't play the cached movie formats.")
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
        t!("Choose a random movie at startup and on wake if Use as Wake Movie is on.").into()
    } else {
        loc("#Settings_Customization_StartupVideo_Resume_Desc",
            "Play the selected movie when resuming from sleep")
    };
    match unavailable {
        Some(reason) => format!("{help}\n{reason}"),
        None => help,
    }
}

fn wake_toggle_note(mode: LaunchMode, saved: bool) -> String {
    match mode {
        LaunchMode::Shuffle => t!("Play a random movie when resuming from sleep.").into(),
        LaunchMode::Fixed(_) => movie_toggle_note(false, None),
        _ if saved => t!("Saved, but no movie is playable.").into(),
        _ => t!("Choose a playable movie first.").into(),
    }
}

impl SettingsPageLayout {
    /// Reserve the tallest current-language wake note so a catalog update
    /// cannot shift the controls below this toggle. The renderer supplies the
    /// same wrapping, font and width as for the visible note. This method only
    /// reserves height; it never replaces or shortens any visible text.
    pub(in crate::bigpicture::settings) fn startup_movie_wake_note_height(
        rendered_height: f32,
        mut measure: impl FnMut(&str) -> f32,
    ) -> f32 {
        [
            movie_toggle_note(false, None),
            wake_toggle_note(LaunchMode::Shuffle, false),
            wake_toggle_note(LaunchMode::Fallback, true),
            wake_toggle_note(LaunchMode::Default, false),
        ]
            .into_iter()
            .map(|note| measure(&note))
            .fold(rendered_height, f32::max)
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
    online: bool,
    cache_statuses: &HashMap<u64, CacheStatus>,
) {
    let current = observed.effective(scope.owner, catalog);
    let mode = observed.launch_mode(current, catalog.available);
    out.push(info(
        heading,
        movie_intro_copy(if online {
            catalog_intro_status(catalog, stamp, gate, now)
        } else {
            let active = retry_wait.is_none() && matches!(mode, LaunchMode::Fixed(_) | LaunchMode::Shuffle);
            Some(offline_intro_status(catalog, active))
        }),
    ));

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
    let resume_on = observed.resume_preference(scope.owner);
    let can_toggle_resume = observed.can_set_resume(current, !resume_on);
    // Keep the official title + description geometry without a third line.
    let shuffle_note = movie_toggle_note(true, None);
    let resume_note = wake_toggle_note(mode, resume_on);
    out.push(toggle_enabled(
        fixed_movie_control_key(scope, "shuffle"),
        &shuffle_title,
        &shuffle_note,
        shuffle_on,
        can_toggle_shuffle,
        change_act_for(scope, stamp, observed, online, Change::Shuffle(!shuffle_on)),
    ));
    out.push(toggle_enabled(
        fixed_movie_control_key(scope, "resume"),
        &resume_title,
        &resume_note,
        resume_on,
        can_toggle_resume,
        change_act_for(scope, stamp, observed, online, Change::Resume(!resume_on)),
    ));

    let default_title = loc("#Settings_Customization_StartupVideo_Default", "Startup");
    // Default clears only the current owner's explicit local preference;
    // it never admits a missing clip, starts playback or borrows another
    // account's choice. Keep this recovery action even when the owner's
    // offline catalog is empty or unconfirmed.
    let can_clear_saved = scope.owner != 0 && observed.owner == scope.owner
        && (observed.id != 0 || observed.shuffle || observed.resume);
    if online || !catalog.rows.is_empty() || can_clear_saved {
        out.push(row_button(
            fixed_movie_control_key(scope, "default"),
            icons::PLAY,
            default_title,
            mode == LaunchMode::Default,
            change_act_for(scope, stamp, observed, online, Change::Choose(None)),
        ));
    } else {
        // No new owned-resource selection or foreign-owner preference reset
        // while the offline catalog has no entries.
        out.push(info(default_title, t!("Default")));
    }
    if mode == LaunchMode::Fallback || retry_wait.is_some() {
        out.push(info(
            t!("Startup movie"),
            t!("Your saved startup movie is unavailable. Using the default for now."),
        ));
    }
    if online && !catalog.available && gate.may_retry(now) {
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
    append_movie_cards_with_cache(out, scope, stamp, observed, current, catalog, online, cache_statuses);
    if online && catalog.needs_available_refresh(observed, scope.owner) {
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
    owned_cache::clear_card_readouts();
    if bp.settings.steam_theme_nav.is_open() {
        return Vec::new();
    }
    let heading = loc("#Settings_Customization_StartupVideo", "Startup Movie");
    let Some((scope, online)) = Scope::capture_authenticated(bp, f) else {
        reset_load_if_logged_out(f);
        let status = t!("Connect to Steam to confirm your startup movie list.");
        let mut out = vec![info(heading, movie_intro_copy(Some(status)))];
        // No owner receipt: keep official help without inventing switch values
        // or duplicating the connection notice on every row.
        out.push(info(loc("#Settings_Customization_StartupVideo_Shuffle", "Shuffle Startup Movie"),
            movie_toggle_note(true, None)));
        out.push(info(loc("#Settings_Customization_StartupVideo_Resume", "Use as Wake Movie"),
            movie_toggle_note(false, None)));
        out.push(info(t!("Startup"), t!("Default")));
        if bp.is_steam_skin() && !bp.in_game() {
            append_theme_points_rows(&mut out, ThemePointsKind::StartupMovie, bp, f, ctx);
        }
        append_saver_rows(&mut out, None, crate::bigpicture::screen_saver::native_source_available(),
            None, crate::bigpicture::screen_saver::RecentArtView::default(),
            None,crate::bigpicture::screen_saver::ShotView::default());
        return out;
    };
    let (catalog, gate) = if !online {
        let catalog = Catalog::offline_for(scope);
        if catalog.rows.is_empty() {
            reset_load_if_logged_out(f);
        }
        (catalog, LoadGate::default())
    } else {
        let received = Catalog::current(&f.app.state);
        let gate = drive_catalog_load(scope, ctx.cumulative_frame_nr(), received.available,
            received.stamp(), MovieReply::observe(&f.app.state), f, ctx);
        (received.for_gate(gate, scope.login()), gate)
    };
    let mut cache_statuses = HashMap::new();
    if catalog.available {
        for row in &catalog.rows {
            if !online {
                // Offline rows already carry verification and current-login
                // admission. The playable field adds local decoder evidence.
                let status = if row.playable.is_some() {
                    CacheStatus::Downloaded
                } else {
                    CacheStatus::CachedOnly
                };
                cache_statuses.insert(row.id, status);
            } else if let Some(item) = &row.playable
                && let Some(spec) = row_asset_spec(scope.owner, item, &row.name, row.thumbnail.as_deref())
                && let Some(status) = owned_cache::status_of(scope.login_scope(), &spec)
            {
                cache_statuses.insert(row.id, status);
            }
        }
    }
    let stamp = catalog.stamp();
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
        online, &cache_statuses,
    );
    if online || (bp.is_steam_skin() && !bp.in_game()) {
        append_theme_points_rows(&mut out, ThemePointsKind::StartupMovie, bp, f, ctx);
    }

    if online {
        let recent_owner = crate::bigpicture::screen_saver::RecentArtOwner::current(&f.app.state);
        let shot_owner = crate::bigpicture::screen_saver::ShotOwner::current(&f.app.state);
        append_saver_rows(
            &mut out,
            Some(scope),
            crate::bigpicture::screen_saver::native_source_available(),
            recent_owner,
            crate::bigpicture::screen_saver::recent_art_view(recent_owner),
            shot_owner,
            crate::bigpicture::screen_saver::shot_view(shot_owner),
        );
    } else {
        append_saver_rows(
            &mut out,
            None,
            crate::bigpicture::screen_saver::native_source_available(),
            None,
            crate::bigpicture::screen_saver::RecentArtView::default(),
            None,
            crate::bigpicture::screen_saver::ShotView::default(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w53_movie_capacity_feedback_is_localized_passive_and_exactly_rejection_scoped() {
        use owned_cache::DownloadRejection::*;
        for lang in i18n::Lang::ALL {
            crate::builtin::with_language(lang, || {
                let mut actions = Vec::new();
                for result in [Ok(()),Err(NotCurrent),Err(AlreadyDownloading),Err(AlreadyCached)] {
                    emit_movie_download_feedback(&mut actions,result);
                }
                assert!(actions.is_empty(),"other denials and accepted work never get capacity notice");
                emit_movie_download_feedback(&mut actions,Err(NoSlot));
                assert_eq!(actions.len(),1);
                assert!(matches!(actions.as_slice(),[Action::Toast(message)]
                    if Some(message.as_str()) == movie_download_room_notice(Err(NoSlot))));
                let text = movie_download_room_notice(Err(NoSlot)).unwrap();
                match lang {
                    i18n::Lang::English => assert!(text.contains("finish") && text.contains("cancel") && text.contains("again") && !text.contains("queue")),
                    i18n::Lang::SimplifiedChinese => assert!(text.contains("完成") && text.contains("取消") && text.contains("再按") && !text.contains("排队")),
                    _ => assert!(!text.is_empty()),
                }
                // The existing CTAs for each of three distinct identities
                // remain in place; capacity is passive feedback, not a new
                // card state, selected item, queue, or synthetic focus row.
                let scope = Scope { owner: 11,epoch:2,visit:5,since:0 };
                let mut catalog = synthetic_catalog();
                let old = catalog.rows[0].clone();
                for id in [10,11] {
                    let mut row = old.clone();
                    row.id=id;
                    row.playable.as_mut().unwrap().id=id;
                    row.playable.as_mut().unwrap().url=format!("https://fixture.invalid/{id}.mp4");
                    catalog.rows.push(row);
                }
                let saved=Selection { owner:11,id:9,shuffle:false,resume:true };
                let current=saved.effective(scope.owner,&catalog);
                for candidate in [CacheStatus::NotDownloaded,CacheStatus::Failed] {
                    let statuses=HashMap::from([(9,CacheStatus::Downloading),(10,CacheStatus::Downloading),(11,candidate)]);
                    let collect=|scope,online| {
                        let mut rows=Vec::new();
                        append_movie_cards_with_cache(&mut rows,scope,catalog.stamp(),saved,current,
                            &catalog,online,&statuses);
                        rows.into_iter().filter_map(|r| if let Row::Button{key,..}=r {Some(key)} else {None}).collect::<Vec<_>>()
                    };
                    owned_cache::clear_card_readouts();
                    let keys=collect(scope,true);
                    assert!(keys.contains(&catalog.rows[0].key(scope,"cache-cancel")));
                    assert!(keys.contains(&catalog.rows[1].key(scope,"cache-cancel")));
                    let control=if candidate==CacheStatus::Failed {"cache-retry"} else {"cache-download"};
                    let cta=catalog.rows[2].key(scope,control);
                    assert!(keys.contains(&cta));
                    assert_eq!(keys,collect(scope,true),"rejection does not modify card identities");
                    let returned=Scope{visit:6,..scope};
                    assert!(!collect(returned,true).contains(&cta));
                    let replaced=Scope{owner:22,epoch:3,..scope};
                    assert!(!collect(replaced,true).contains(&cta));
                    assert!(!collect(scope,false).contains(&cta));
                    owned_cache::clear_card_readouts();
                }
            });
        }
    }


    #[test]
    fn w52_m27q_cards_emit_real_cache_actions_and_preserve_preview_and_unavailable_rows() {
        owned_cache::clear_card_readouts();
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, shuffle: false, resume: true };
        let mut catalog = synthetic_catalog();
        catalog.rows.push(OwnedRow {
            id: 14,
            name: "Missing Source".into(),
            playable: None,
            thumbnail: None,
        });
        let stamp = catalog.stamp();
        let current = saved.effective(scope.owner, &catalog);
        let select_key = catalog.rows[0].key(scope, "select");
        let preview_key = catalog.rows[0].key(scope, "preview");
        let unavailable_key = catalog.rows[1].key(scope, "unavailable");

        let collect = |online: bool, status: Option<CacheStatus>| {
            owned_cache::clear_card_readouts();
            let mut statuses = HashMap::new();
            if let Some(status) = status {
                statuses.insert(9, status);
            }
            let mut out = Vec::new();
            append_movie_cards_with_cache(
                &mut out, scope, stamp, saved, current, &catalog, online, &statuses,
            );
            out.into_iter()
                .map(|row| match row {
                    Row::Button { key, checked, .. } => (key, checked),
                    Row::Info { label, value } if value.is_empty()
                        && label == loc("#Settings_Customization_StartupVideo_NotDownloaded", "Not Downloaded") =>
                        ("not-downloaded-heading".to_owned(), false),
                    _ => panic!("unexpected row kind"),
                })
                .collect::<Vec<_>>()
        };

        // The passive/unknown card remains in the first group; explicit
        // NotDownloaded alone receives the official heading and real actions.
        let not_dl = collect(true, Some(CacheStatus::NotDownloaded));
        assert_eq!(
            not_dl,
            vec![
                (unavailable_key.clone(), false),
                ("not-downloaded-heading".to_owned(), false),
                (select_key.clone(), true),
                (preview_key.clone(), false),
                (catalog.rows[0].key(scope, "cache-download"), false),
            ]
        );
        assert_eq!(
            owned_cache::lookup_card_status(&select_key).map(|(s, _)| s),
            Some(CacheStatus::NotDownloaded)
        );

        // Downloading -> select + preview + cache-cancel + passive unavailable; select/preview IDs unchanged
        let downloading = collect(true, Some(CacheStatus::Downloading));
        assert_eq!(
            downloading,
            vec![
                (select_key.clone(), true),
                (preview_key.clone(), false),
                (catalog.rows[0].key(scope, "cache-cancel"), false),
                (unavailable_key.clone(), false),
            ]
        );
        assert_eq!(
            owned_cache::lookup_card_status(&select_key).map(|(s, _)| s),
            Some(CacheStatus::Downloading)
        );

        // Failed -> select + preview + cache-retry + passive unavailable; select/preview IDs unchanged
        let failed = collect(true, Some(CacheStatus::Failed));
        assert_eq!(
            failed,
            vec![
                (select_key.clone(), true),
                (preview_key.clone(), false),
                (catalog.rows[0].key(scope, "cache-retry"), false),
                (unavailable_key.clone(), false),
            ]
        );
        assert_eq!(
            owned_cache::lookup_card_status(&select_key).map(|(s, _)| s),
            Some(CacheStatus::Failed)
        );

        // Downloaded -> select + preview + passive unavailable (no extra cache action row)
        let downloaded = collect(true, Some(CacheStatus::Downloaded));
        assert_eq!(
            downloaded,
            vec![
                (select_key.clone(), true),
                (preview_key.clone(), false),
                (unavailable_key.clone(), false),
            ]
        );
        assert_eq!(
            owned_cache::lookup_card_status(&select_key).map(|(s, _)| s),
            Some(CacheStatus::Downloaded)
        );

        // Offline mode emits zero download/retry/cancel rows even if status were non-downloaded.
        let offline = collect(false, Some(CacheStatus::NotDownloaded));
        assert_eq!(
            offline,
            vec![
                (select_key.clone(), true),
                (preview_key.clone(), false),
                (unavailable_key, false),
            ]
        );
        owned_cache::clear_card_readouts();
    }

    #[test]
    fn m42d_movie_grid_keeps_exact_preview_and_retires_stale_cache_cta() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let saved = Selection { owner: scope.owner, id: 9, ..Selection::default() };
        let mut catalog = synthetic_catalog();
        let mut other = catalog.rows[0].clone();
        other.id = 12;
        other.playable.as_mut().unwrap().id = 12;
        catalog.rows.push(other);

        let row_keys = |catalog: &Catalog, scope: Scope, status: Option<CacheStatus>| {
            owned_cache::clear_card_readouts();
            let statuses = status.map_or_else(HashMap::new, |s| HashMap::from([(9, s)]));
            let mut rows = Vec::new();
            append_movie_cards_with_cache(
                &mut rows, scope, catalog.stamp(), saved, saved.effective(scope.owner, catalog),
                catalog, true, &statuses,
            );
            rows.into_iter().filter_map(|r| match r {
                Row::Button { key, checked, .. } => Some((key, checked)),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let movie = &catalog.rows[0];
        let preview = (movie.key(scope, "preview"), false);
        let select = (movie.key(scope, "select"), true);
        let other_preview = (catalog.rows[1].key(scope, "preview"), false);
        let download = row_keys(&catalog, scope, Some(CacheStatus::NotDownloaded));
        assert_eq!(download[1], other_preview, "confirmed Not Downloaded moves the exact card");
        assert_eq!(&download[2..4], &[select.clone(), preview.clone()]);
        assert!(download.contains(&(movie.key(scope, "cache-download"), false)));

        let cases = [
            (None, None),
            (Some(CacheStatus::NotDownloaded), Some((CacheCta::Download, "cache-download"))),
            (Some(CacheStatus::Downloading), Some((CacheCta::Cancel, "cache-cancel"))),
            (Some(CacheStatus::Failed), Some((CacheCta::Retry, "cache-retry"))),
            (Some(CacheStatus::Downloaded), None),
            (Some(CacheStatus::CachedOnly), None),
        ];
        for (status, expected) in cases {
            let rows = row_keys(&catalog, scope, status);
            assert!(rows.contains(&preview));
            assert!(rows.contains(&select));
            assert!(rows.contains(&other_preview));
            assert_eq!(owned_cache::lookup_card_status(&select.0).map(|(s, _)| s), status);
            let cache = rows.iter().filter(|(key, _)| key.contains("-cache-")).collect::<Vec<_>>();
            assert_eq!(cache.len(), usize::from(expected.is_some()));
            if let Some((_, verb)) = expected {
                assert_eq!(cache[0], &(movie.key(scope, verb), false));
            }
            for rendered in [CacheCta::Download, CacheCta::Cancel, CacheCta::Retry] {
                assert_eq!(rendered.admits(status), expected.is_some_and(|(cta, _)| cta == rendered));
            }
        }

        let retired = Catalog { rows: vec![catalog.rows[1].clone()], ..catalog.clone() };
        let rows = row_keys(&retired, scope, Some(CacheStatus::Downloading));
        assert!(!rows.contains(&preview));
        assert!(!rows.iter().any(|(_, checked)| *checked));
        assert!(!preview_admitted(saved, saved, &retired, movie.playable.as_ref().unwrap()));
        let reopened = row_keys(&catalog, Scope { visit: scope.visit + 1, ..scope }, None);
        assert!(!reopened.contains(&preview));
        assert!(!reopened.contains(&other_preview));
        assert!(reopened.iter().any(|(_, checked)| *checked), "the saved choice survives a visit");
        owned_cache::clear_card_readouts();
    }

    #[test]
    fn w52_m27q_offline_catalog_builds_from_verified_owner_clips_only() {
        let dir = tempfile::tempdir().unwrap();
        let alice = LoginScope::new(11, 1).unwrap();
        let bob = LoginScope::new(22, 1).unwrap();
        let spec = AssetSpec::from_parts(
            11,
            9,
            42,
            "items/42/offline_clip.mp4",
            "Offline Intro",
            Some("items/42/poster.png"),
        )
        .unwrap();
        owned_cache::commit_verified_bytes(dir.path(), &spec, &owned_cache::synthetic_mp4(0x66))
            .unwrap();

        let alice_clips = owned_cache::scan_offline_clips(dir.path(), alice.owner);
        let bob_clips = owned_cache::scan_offline_clips(dir.path(), bob.owner);
        assert_eq!(alice_clips.len(), 1);
        assert!(bob_clips.is_empty());

        let catalog = Catalog::from_offline_clips(&alice_clips);
        assert!(catalog.available);
        assert_eq!(catalog.rows.len(), 1);
        assert_eq!(catalog.rows[0].id, 9);
        assert_eq!(catalog.rows[0].name, "Offline Intro");
        assert_eq!(
            catalog.rows[0].playable.is_some(),
            alice_clips[0].format.local_player_supported()
        );
        assert!(catalog.rows[0].thumbnail.as_deref().is_some_and(|u| u.ends_with("/items/42/poster.png")));
    }

    #[test]
    fn m32i_offline_rows_distinguish_receipt_cache_decoder_and_playable() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let playable = synthetic_catalog();
        let mut cached_only = playable.clone();
        cached_only.rows[0].playable = None;
        let id = cached_only.rows[0].id;
        let unavailable_key = cached_only.rows[0].key(scope, "unavailable");
        let saved = Selection { owner: scope.owner, id, shuffle: true, resume: true };

        let cases = [
            (Catalog::default(), None,
                t!("Offline: Steam hasn't confirmed your startup movie list yet.")),
            (Catalog::from_offline_clips(&[]), None,
                t!("Offline: no verified startup movies are cached.")),
            (cached_only, Some(CacheStatus::CachedOnly),
                t!("Offline: this device can't play the cached movie formats.")),
            (playable, Some(CacheStatus::Downloaded),
                t!("Offline: your startup movie selection is available from cache.")),
        ];
        assert_eq!(offline_intro_status(&cases[3].0, false),
            t!("Offline: cached startup movies are available."));
        for (catalog, status, expected_intro) in cases {
            owned_cache::clear_card_readouts();
            let cache_statuses = status.into_iter().map(|status| (id, status)).collect();
            let mut rows = Vec::new();
            append_online_movie_rows(&mut rows, "Fixture startup movie".into(), scope,
                &catalog, catalog.stamp(), LoadGate::default(), saved, 0.0, None, false,
                false, &cache_statuses);
            assert!(matches!(&rows[0], Row::Info { value, .. }
                if value == &movie_intro_copy(Some(expected_intro))));
            assert!(matches!(&rows[2], Row::Toggle {
                on: true, enabled: true, note, ..
            } if note == &wake_toggle_note(
                saved.launch_mode(saved.effective(scope.owner, &catalog), catalog.available),
                true,
            )));
            let preview_present = rows.iter().any(|r| matches!(r,
                Row::Button { key, .. } if key.ends_with(&format!("-preview-{id}"))));
            assert_eq!(preview_present, catalog.has_playable());
            if status == Some(CacheStatus::CachedOnly) {
                assert!(rows.iter().any(|r| matches!(r, Row::Button { key, checked: false, .. }
                    if key == &unavailable_key)));
                assert_eq!(owned_cache::lookup_card_status(&unavailable_key).map(|(s, _)| s),
                    Some(CacheStatus::CachedOnly));
            }
            assert!(!rows.iter().any(|r| matches!(r, Row::Button { key, .. }
                if key.contains("-cache-") || key.ends_with("-retry"))));
        }
        owned_cache::clear_card_readouts();
    }


    #[test]
    fn m52t_current_owner_can_deliberately_clear_unavailable_saved_startup_choice_offline() {
        let scope=Scope {owner:11,epoch:2,visit:5,since:0};
        let available=synthetic_catalog();
        let restored=Selection{owner:11,id:9,shuffle:false,resume:true};
        for catalog in [&Catalog::default(),&Catalog::from_inventory(Some(&[]))] {
            for (saved,can_clear) in [
                (restored,true),
                (Selection{shuffle:true,..restored},true),
                (Selection{id:0,shuffle:true,..restored},true),
                (Selection{id:0,resume:true,..restored},true),
                (Selection{owner:11,..Default::default()},false),
                (Selection{owner:99,..restored},false),
                (Selection::default(),false),
            ] {
                let mut rows=Vec::new();
                append_online_movie_rows(&mut rows,"Fixture startup movie".into(),
                    scope,catalog,catalog.stamp(),LoadGate::default(),saved,0.0,None,false,false,&HashMap::new());
                let default_key=fixed_movie_control_key(scope,"default");
                let resets=rows.iter().filter(|r| matches!(r,Row::Button{key,..} if *key==default_key)).count();
                assert_eq!(resets,usize::from(can_clear),"offline empty, saved {saved:?}");
                assert!(!rows.iter().any(|r|matches!(r,Row::Button{key,..}
                    if key.contains("-select-")||key.contains("-preview-")||key.contains("-cache-")||key.ends_with("-retry"))));
                if can_clear{
                    // The only admitted button is this owner's explicit
                    // local Default preference, never a media selection.
                    let cleared=saved.next(scope.owner,catalog,&Change::Choose(None)).unwrap();
                    assert_eq!(cleared,Selection{owner:11,..Default::default()});
                    assert_eq!(cleared.launch_mode(cleared.effective(11,&available),true),LaunchMode::Default);
                    assert!(!cleared.resume&&!cleared.shuffle);
                    assert!(saved.next(scope.owner,catalog,&Change::Choose(available.identity(9).cloned())).is_none());
                    // Read/preview/cancel and recovery themselves are not writes.
                    assert_eq!(saved.effective(11,&available).id,saved.id);
                }
            }
        }
    }

    #[test]
    fn m52t_long_catalog_preview_keys_and_explicit_shuffle_fixed_recovery_do_not_mutate_intent() {
        let scope=Scope {owner:11,epoch:2,visit:5,since:0};
        let mut catalog=Catalog{available:true,generation:7,rows:Vec::new()};
        for id in 1..=96u64 {
            catalog.rows.push(OwnedRow{id,name:format!("Synthetic resource {id}"),thumbnail:None,
                playable:Some(MovieIdentity{id,app:2,url:format!("https://fixture.invalid/{id}.mp4")})});
        }
        let original=Selection{owner:11,id:40,shuffle:false,resume:true};
        let saved=original.next(11,&catalog,&Change::Shuffle(true)).unwrap();
        let preview=catalog.identity(80).unwrap().clone();
        let opener=catalog.rows[79].key(scope,"preview");
        let kept=catalog.rows[69].key(scope,"select");
        assert!(preview_admitted(saved,saved,&catalog,&preview));
        assert_eq!(saved,Selection{shuffle:true,..original});
        // A long list refresh moves the same opener's ordinal and changes
        // unrelated metadata. The logical return key stays exact.
        let mut refreshed=catalog.clone();
        refreshed.generation=8;
        refreshed.rows.remove(0);
        refreshed.rows[78].name="Renamed synthetic item".into();
        assert_eq!(refreshed.rows[78].key(scope,"preview"),opener);
        assert_eq!(refreshed.rows[68].key(scope,"select"),kept);
        assert!(preview_admitted(saved,saved,&refreshed,&preview));
        let fixed=saved.next(11,&refreshed,&Change::Choose(Some(preview.clone()))).unwrap();
        assert_eq!(fixed,Selection{owner:11,id:80,shuffle:false,resume:true});
        assert!(!preview_admitted(saved,fixed,&refreshed,&preview));
        // Replacing the source after return must not make the old preview
        // ticket usable. A vanished selected resource retains the original
        // saved choice until the user explicitly chooses another or Default.
        refreshed.rows[78].playable.as_mut().unwrap().url="https://fixture.invalid/replaced.mp4".into();
        assert_ne!(refreshed.rows[78].key(scope,"preview"),opener);
        assert!(!preview_admitted(fixed,fixed,&refreshed,&preview));
        assert!(fixed.next(11,&refreshed,&Change::Choose(Some(preview))).is_none());
        refreshed.rows[78].playable=None;
        assert_eq!(fixed.launch_mode(fixed.effective(11,&refreshed),true),LaunchMode::Fallback);
        assert_eq!(fixed,Selection{owner:11,id:80,shuffle:false,resume:true});
        assert_eq!(fixed.effective(11,&catalog),fixed);
        let cleared=fixed.next(11,&Catalog::default(),&Change::Choose(None)).unwrap();
        assert_eq!(cleared.launch_mode(cleared.effective(11,&catalog),true),LaunchMode::Default);
    }

    #[test]
    fn m32i_wake_offline_disable_keeps_shuffle_and_cannot_enable_without_movie() {
        let owner = 11;
        let unknown = Catalog::default();
        let confirmed = Catalog::from_offline_clips(&[]);
        let saved = Selection { owner, id: 9, shuffle: true, resume: true };
        let off = Selection { resume: false, ..saved };
        for catalog in [&unknown, &confirmed] {
            let effective = saved.effective(owner, catalog);
            assert!(!effective.resume);
            assert!(saved.resume_preference(owner));
            assert!(saved.can_set_resume(effective, false));
            assert_eq!(saved.next(owner, catalog, &Change::Resume(false)), Some(off));
            assert_eq!(off.next(owner, catalog, &Change::Resume(true)), None);
            assert_eq!(saved.next(owner + 1, catalog, &Change::Resume(false)), None);
        }
        assert_eq!(off.next(owner, &synthetic_catalog(), &Change::Resume(true)), Some(saved));
        let default = Selection { owner, ..Selection::default() };
        let catalog = synthetic_catalog();
        assert_eq!(default.next(owner, &catalog, &Change::Resume(true)), None);
        let mut rows = Vec::new();
        let scope = Scope { owner, epoch: 2, visit: 5, since: 0 };
        append_online_movie_rows(&mut rows, "Fixture startup movie".into(), scope,
            &catalog, catalog.stamp(), LoadGate::default(), default, 0.0, None, false,
            true, &HashMap::new());
        assert!(matches!(&rows[2], Row::Toggle { on: false, enabled: false, note, .. }
            if note == &wake_toggle_note(LaunchMode::Default, false)));
    }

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
            generation: 0,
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
            assert_eq!(
                fixed.next(11, &missing, &Change::Resume(!resume)),
                resume.then_some(Selection { resume: false, ..fixed }),
                "only disabling saved wake is allowed without a playable selection"
            );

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
    fn m49b_removed_preview_source_cannot_latch_a_sibling_across_refresh() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let saved = Selection { owner: 11, id: 9, resume: true, ..Selection::default() };
        let ticket = |generation| model::StartupMovieTicket {
            owner: scope.owner, epoch: scope.epoch, generation,
        };
        let mut original = synthetic_catalog();
        original.generation = 7;
        let wanted = original.identity(9).unwrap().clone();
        let opener = original.rows[0].key(scope, "preview");
        let mut sibling = original.rows[0].clone();
        sibling.id = 10;
        sibling.playable.as_mut().unwrap().id = 10;
        original.rows.insert(0, sibling.clone());
        assert_eq!(saved.effective(scope.owner, &original), saved);
        assert!(preview_admitted(saved, saved, &original, &wanted));
        assert_ne!(opener, sibling.key(scope, "preview"));

        let mut gate = LoadGate::default();
        gate.observe_reply(scope.login(), MovieReply::Ready(ticket(7)), 1.0);
        assert!(gate.refresh(scope.login(), 2.0, MovieReply::Ready(ticket(7))));
        gate.observe_reply(scope.login(), MovieReply::Ready(ticket(7)), 2.1);
        let masked = original.clone().for_gate(gate, scope.login());
        assert!(masked.rows.is_empty() && !masked.available);
        assert_eq!(saved.launch_mode(saved.effective(scope.owner, &masked), masked.available),
            LaunchMode::Pending);
        assert!(!preview_admitted(saved, saved, &masked, &wanted));

        gate.observe_reply(scope.login(), MovieReply::Ready(ticket(8)), 3.0);
        let removed = Catalog { generation: 8, rows: vec![sibling.clone()], ..original.clone() }
            .for_gate(gate, scope.login());
        assert!(removed.available && !gate.waiting);
        assert_eq!(saved.launch_mode(saved.effective(scope.owner, &removed), removed.available),
            LaunchMode::Fallback);
        assert!(removed.needs_available_refresh(saved, scope.owner));
        assert!(!preview_admitted(saved, saved, &removed, &wanted));
        assert_eq!(saved.next(scope.owner, &removed, &Change::Choose(Some(wanted.clone()))), None);
        let explicitly_chosen = saved.next(scope.owner, &removed,
            &Change::Choose(removed.identity(10).cloned())).unwrap();
        assert_eq!(explicitly_chosen.launch_mode(explicitly_chosen.effective(scope.owner, &removed),
            removed.available), LaunchMode::Fixed(10));
        assert!(explicitly_chosen.resume);

        let mut refreshed = original;
        refreshed.generation = 9;
        refreshed.rows.swap(0, 1);
        refreshed.rows[0].name = "Updated synthetic title".into();
        refreshed.rows[0].thumbnail = Some("updated synthetic poster witness".into());
        gate.observe_reply(scope.login(), MovieReply::Ready(ticket(9)), 4.0);
        let refreshed = refreshed.for_gate(gate, scope.login());
        assert_eq!(refreshed.rows[0].key(scope, "preview"), opener);
        assert_eq!(saved.effective(scope.owner, &refreshed), saved);
        assert!(preview_admitted(saved, saved, &refreshed, &wanted));
        assert!(!preview_admitted(saved, explicitly_chosen, &refreshed, &wanted));
        assert_ne!(refreshed.rows[0].key(Scope { visit: 6, ..scope }, "preview"), opener);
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
            assert_eq!(off.next(11, catalog, &Change::Resume(true)), None);
            let wake_off = Selection { resume: false, ..off };
            assert_eq!(
                off.next(11, catalog, &Change::Resume(false)),
                Some(wake_off),
                "the owner can disable saved wake without granting playback"
            );
            assert_eq!(wake_off.next(11, catalog, &Change::Resume(false)), None);
            assert_eq!(wake_off.next(11, catalog, &Change::Resume(true)), None);
            assert_eq!(off.next(22, catalog, &Change::Resume(false)), None);
            assert_eq!(off.effective(11, catalog).resume, false);
            assert_eq!(off.effective(11, &available), off, "same fixed choice becomes playable again");
            assert_eq!(
                wake_off.effective(11, &available),
                wake_off,
                "return of the verified clip cannot re-enable explicitly disabled wake"
            );

            let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
            for (saved, on, enabled) in [(off, true, true), (wake_off, false, false)] {
                let mut rows = Vec::new();
                append_online_movie_rows(
                    &mut rows, "Fixture startup movie".into(), scope, catalog,
                    catalog.stamp(), LoadGate::default(), saved, 0.0, None,
                    false, true, &HashMap::new(),
                );
                assert!(matches!(&rows[2], Row::Toggle {
                    key, on: actual_on, enabled: actual_enabled, ..
                } if key == &fixed_movie_control_key(scope, "resume")
                    && *actual_on == on && *actual_enabled == enabled));
            }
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
    fn m35w_movie_rows_explain_shuffle_wake_without_rechecking_preview_or_default() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let mut verified = synthetic_catalog();
        let mut second = verified.rows[0].clone();
        second.id = 18;
        second.name = "Synthetic B".into();
        let second_identity = second.playable.as_mut().unwrap();
        second_identity.id = 18;
        second_identity.url = "https://fixture.invalid/movie_b.mp4".into();
        verified.rows.push(second);
        let pending = Catalog::default();
        let missing = Catalog::from_inventory(Some(&[]));

        let selected = Selection { owner: scope.owner, id: 9, ..Selection::default() };
        let shuffled = selected.next(scope.owner, &verified, &Change::Shuffle(true)).unwrap();
        let waking = shuffled.next(scope.owner, &verified, &Change::Resume(true)).unwrap();
        let fixed = waking.next(scope.owner, &verified, &Change::Shuffle(false)).unwrap();
        let default = waking.next(scope.owner, &verified, &Change::Choose(None)).unwrap();
        assert_eq!((fixed.id, fixed.resume, fixed.shuffle), (9, true, false));
        assert_eq!((default.id, default.resume, default.shuffle), (0, false, false));

        let random_note = t!("Play a random movie when resuming from sleep.").to_owned();
        let fixed_note = movie_toggle_note(false, None);
        let saved_unavailable = t!("Saved, but no movie is playable.").to_owned();
        let choose_first = t!("Choose a playable movie first.").to_owned();
        for online in [false, true] {
            for (selection, catalog, expected, wake_on, wake_enabled, checked) in [
                (shuffled, &verified, &random_note, false, true, Some(9)),
                (waking, &verified, &random_note, true, true, Some(9)),
                (Selection { id: 77, ..waking }, &verified, &random_note, true, true, None),
                (fixed, &verified, &fixed_note, true, true, Some(9)),
                (Selection { id: 77, ..fixed }, &verified, &saved_unavailable, true, true, None),
                (default, &verified, &choose_first, false, false, Some(0)),
                (waking, &pending, &saved_unavailable, true, true, None),
                (waking, &missing, &saved_unavailable, true, true, None),
                (Selection { owner: 99, ..waking }, &verified, &choose_first, false, false, Some(0)),
            ] {
                let mut rows = Vec::new();
                append_online_movie_rows(&mut rows, "Fixture startup movie".into(), scope,
                    catalog, catalog.stamp(), LoadGate::default(), selection, 0.0, None,
                    false, online, &HashMap::new());
                assert!(matches!(&rows[1], Row::Toggle { key, note, .. }
                    if key == &fixed_movie_control_key(scope, "shuffle")
                        && note == t!("Choose a random movie at startup and on wake if Use as Wake Movie is on.")));
                assert!(matches!(&rows[2], Row::Toggle { key, on, enabled, note, .. }
                    if key == &fixed_movie_control_key(scope, "resume")
                        && (*on, *enabled) == (wake_on, wake_enabled) && note == expected));
                let checked_keys = rows.iter().filter_map(|row| match row {
                    Row::Button { checked: true, key, .. } => Some(key.clone()),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(checked_keys, match checked {
                    Some(0) => vec![fixed_movie_control_key(scope, "default")],
                    Some(9) => vec![verified.rows[0].key(scope, "select")],
                    _ => vec![],
                });
                if std::ptr::eq(catalog, &verified) {
                    assert!(rows.iter().any(|row| matches!(row, Row::Button { checked: false, key, .. }
                        if key == &verified.rows[1].key(scope, "preview"))));
                }
            }
        }
        assert!(preview_admitted(waking, waking, &verified, verified.identity(18).unwrap()));
        assert_eq!((waking.id, waking.shuffle, waking.resume), (9, true, true));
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
        gate.observe_reply((11, 1), MovieReply::Pending(ticket(11, 1, 1)), 1.1);
        assert_eq!(catalog_intro_value(false, true, tag, gate, 2.0), t!("Loading…"));
        assert_eq!(catalog_intro_value(false, true, tag, gate, 16.0),
            t!("Startup movie list is unavailable."));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.0),
            t!("You don't own any yet. They're in the Points Shop."));
        assert!(gate.refresh((11, 1), 16.0, MovieReply::None));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 16.1), t!("Checking…"));
        assert_eq!(catalog_intro_value(true, false, changed, gate, 16.2),
            t!("Checking…"));
        assert_eq!(catalog_intro_value(true, true, tag, gate, 31.0),
            t!("You don't own any yet. They're in the Points Shop."));
        gate.observe_reply((11, 1), MovieReply::Ready(ticket(11, 1, 2)), 16.2);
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
        assert!(!gate.refresh((11,1),0.0,MovieReply::None));
        assert!(!gate.request((11,1),true,1.0,false));
        assert!(gate.may_refresh(1.0));
        assert!(gate.refresh((11,1),1.0,MovieReply::None));
        assert!(!gate.refresh((11,1),1.0,MovieReply::None));
        assert!(!gate.refresh((11,1),15.9,MovieReply::None));
        assert!(!gate.refresh((12,2),16.0,MovieReply::None));
        assert!(!gate.refresh((11,1),f64::NAN,MovieReply::None));
        assert!(gate.refresh((11,1),16.0,MovieReply::None));
        assert_eq!(saved.id,9);
        assert!(saved.resume);
        assert!(!gate.request((12,2),true,17.0,false));
        assert!(!gate.refresh((11,1),40.0,MovieReply::None));
        assert!(gate.refresh((12,2),17.0,MovieReply::None));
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

    fn ticket(owner: u64, epoch: u64, generation: u64) -> model::StartupMovieTicket {
        model::StartupMovieTicket { owner, epoch, generation }
    }
    fn ready(state: &mut client::State, ticket: model::StartupMovieTicket, items: Vec<ProfileItemChoice>) {
        let count = items.len();
        let entries = items.into_iter().map(|item| {
            let movie = item.movie.clone();
            model::StartupMovieEntry::from_owned(item, &movie, "").expect("valid synthetic entry")
        }).collect();
        state.apply(&client::Event::StartupMoviesFinished {
            ticket, result: model::StartupMovieInventory::from_entries(entries, count),
        });
    }
    fn start(state: &mut client::State, ticket: model::StartupMovieTicket) {
        state.apply(&client::Event::StartupMoviesStarted { ticket });
    }
    fn fail(state: &mut client::State, ticket: model::StartupMovieTicket) {
        state.apply(&client::Event::StartupMoviesFinished {
            ticket, result: Err(model::StartupMovieFailure::RequestFailed),
        });
    }
    fn login(state: &mut client::State, owner: u64, epoch: u64) {
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner, epoch });
        state.apply(&client::Event::Link(client::Link::Online));
    }
    fn observe_visit(state: &client::State, gate: &mut LoadGate, scope: Scope, frame: u64, now: f64) -> (bool, Catalog) {
        let catalog = Catalog::current(state);
        let send = gate.drive_visit(scope, frame, catalog.available, catalog.stamp(), MovieReply::observe(state), now);
        (send, catalog.for_gate(*gate, scope.login()))
    }

    #[test]
    fn m29l_catalog_load_distinguishes_loading_empty_failure_cache_return_and_retry() {
        let mut state = client::State::default();
        login(&mut state, 11, 2);
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let mut gate = LoadGate::default();
        assert_eq!(MovieReply::observe(&state), MovieReply::None);
        let (send, cat) = observe_visit(&state, &mut gate, scope, 10, 1.0);
        assert!(!gate.may_retry(1.0));
        assert!(send && !cat.available);
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 1.0), Some(t!("Loading…")));
        assert!(!observe_visit(&state, &mut gate, scope, 10, 1.0).0);
        let a = ticket(11, 2, 1);
        start(&mut state, a);
        assert!(!observe_visit(&state, &mut gate, scope, 11, 5.574).0);
        let wait = gate.remaining_wait(false, cat.stamp(), 5.574).unwrap();
        assert!(wait.as_secs_f64() > 10.0 && wait.as_secs_f64() < 11.0);
        let returned = Scope { visit: 6, ..scope };
        assert!(!observe_visit(&state, &mut gate, returned, 15, 5.8).0);
        assert_eq!(MovieReply::observe(&state), MovieReply::Pending(a));
        // A second settings view adopts the running request, without reissuing it.
        let mut joining = LoadGate::default();
        assert!(!observe_visit(&state, &mut joining, returned, 15, 5.8).0);
        assert!(joining.remaining_wait(false, cat.stamp(), 5.8).is_some());
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 5.8), Some(t!("Loading…")));
        // Unrelated profile changes do not resolve the actual CM operation.
        state.apply(&client::Event::ProfileEdit(Err("synthetic web unavailable".into())));
        assert!(!observe_visit(&state, &mut gate, returned, 16, 5.9).0);
        assert!(gate.waiting && !gate.failed);
        fail(&mut state, a);
        assert_eq!(MovieReply::observe(&state), MovieReply::Failed(a));
        let (send, cat) = observe_visit(&state, &mut gate, returned, 17, 6.0);
        assert!(!send && !cat.available && gate.may_retry(6.0));
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 6.0), Some(t!("Startup movie list is unavailable.")));
        assert!(gate.remaining_wait(false, cat.stamp(), 6.0).is_none());
        assert!(gate.request_with_reply(returned.login(), false, 6.5, true, MovieReply::observe(&state)));
        assert!(!gate.request_with_reply(returned.login(), false, 6.6, true, MovieReply::observe(&state)));
        assert!(!observe_visit(&state, &mut gate, returned, 17, 6.7).0);
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 6.7), Some(t!("Loading…")));
        assert!(!gate.may_retry(6.7));
        let b = ticket(11, 2, 2);
        start(&mut state, b);
        assert_eq!(MovieReply::observe(&state), MovieReply::Pending(b));
        // Same error is a new accepted terminal, not an unchanged hash.
        fail(&mut state, a);
        assert_eq!(MovieReply::observe(&state), MovieReply::Pending(b), "late old ticket must not settle retry");
        assert!(!observe_visit(&state, &mut gate, returned, 18, 6.9).0);
        assert!(!gate.may_retry(6.9));
        assert!(gate.waiting);
        fail(&mut state, b);
        assert!(!observe_visit(&state, &mut gate, returned, 19, 7.0).0);
        assert!(gate.may_retry(7.0));
        assert_eq!(MovieReply::observe(&state), MovieReply::Failed(b));
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 7.0), Some(t!("Startup movie list is unavailable.")));
        let revisit = Scope { visit: 7, ..scope };
        assert!(observe_visit(&state, &mut gate, revisit, 25, 8.0).0);
        assert_eq!(catalog_intro_status(&cat, cat.stamp(), gate, 8.0), Some(t!("Loading…")));
        assert!(!observe_visit(&state, &mut gate, revisit, 26, 8.1).0);
        let c = ticket(11, 2, 3);
        start(&mut state, c);
        ready(&mut state, c, vec![]);
        let (send, empty) = observe_visit(&state, &mut gate, revisit, 27, 9.0);
        assert!(!send && gate.remaining_wait(empty.available, empty.stamp(), 9.0).is_none());
        assert!(empty.available && empty.rows.is_empty() && !gate.waiting);
        assert_eq!(catalog_intro_status(&empty, empty.stamp(), gate, 9.0), Some(t!("You don't own any yet. They're in the Points Shop.")));
        let cached_return = Scope { visit: 8, ..scope };
        assert!(!observe_visit(&state, &mut gate, cached_return, 40, 30.0).0);
        let playable = |id| ProfileItemChoice { id, app_id: 42, name: format!("Playable {id}"),
            movie: format!("items/42/movie_{id}.mp4"), image: format!("items/42/poster_{id}.png"), ..Default::default() };
        let unavailable = |id| ProfileItemChoice { id, app_id: 42, name: format!("Unavailable {id}"),
            image: format!("items/42/poster_{id}.png"), ..Default::default() };
        let rows = vec![unavailable(3), playable(9), unavailable(1), playable(5)];
        let d = ticket(11, 2, 4);
        start(&mut state, d);
        ready(&mut state, d, rows.clone());
        let (send, mixed) = observe_visit(&state, &mut gate, cached_return, 41, 31.0);
        assert!(!send && mixed.available);
        assert_eq!(mixed.rows.iter().map(|r| (r.id, r.playable.is_some())).collect::<Vec<_>>(),
            vec![(5,true),(9,true),(1,false),(3,false)]);
        assert_eq!(catalog_intro_status(&mixed, mixed.stamp(), gate, 31.0), None);
        assert!(gate.refresh(scope.login(), 35.0, MovieReply::observe(&state)));
        assert_eq!(catalog_intro_status(&mixed, mixed.stamp(), gate, 35.1), Some(t!("Checking…")));
        let e = ticket(11, 2, 5);
        start(&mut state, e);
        ready(&mut state, d, rows.clone()); // old success cannot retire checking
        let (_, pending) = observe_visit(&state, &mut gate, cached_return, 42, 35.2);
        assert!(!pending.available && gate.waiting);
        ready(&mut state, e, rows);
        let (_, same) = observe_visit(&state, &mut gate, cached_return, 43, 35.3);
        assert!(same.available && !gate.waiting && !gate.refreshing);
        assert_eq!(same.rows, mixed.rows);
        assert_ne!(same.stamp(), mixed.stamp());
        assert_eq!(catalog_intro_status(&same, same.stamp(), gate, 35.3), None);
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(!Catalog::current(&state).available);
        gate.observe(None);
        login(&mut state, 11, 3);
        let fresh = Scope { epoch:3, visit:9, ..scope };
        assert!(observe_visit(&state, &mut gate, fresh, 60, 40.0).0);
    }

    #[test]
    fn m29yn_catalog_retry_masks_late_old_success_and_cross_account_reply() {
        let mut state = client::State::default();
        login(&mut state, 11, 2);
        let a = ticket(11, 2, 1);
        start(&mut state, a);
        let scope = Scope { owner:11, epoch:2, visit:1, since:0 };
        let mut gate = LoadGate::default();
        // An already pending startup read is adopted, not resent.
        assert!(!observe_visit(&state, &mut gate, scope, 1, 1.0).0);
        assert!(gate.waiting);
        assert!(gate.request_with_reply(scope.login(), false, 16.0, true, MovieReply::observe(&state)));
        ready(&mut state, a, vec![]); // old terminal races before actor accepts retry
        let (_, stale) = observe_visit(&state, &mut gate, scope, 2, 16.1);
        assert!(!stale.available && gate.waiting);
        let b = ticket(11, 2, 2);
        start(&mut state, b);
        ready(&mut state, b, vec![]);
        let (_, fresh) = observe_visit(&state, &mut gate, scope, 3, 16.2);
        assert!(fresh.available && !gate.waiting);
        state.apply(&client::Event::Link(client::Link::Offline));
        login(&mut state, 12, 3);
        let other = Scope { owner:12, epoch:3, ..scope };
        assert!(observe_visit(&state, &mut gate, other, 4, 17.0).0);
        ready(&mut state, b, vec![]);
        assert!(!observe_visit(&state, &mut gate, other, 5, 17.1).1.available);
        state.apply(&client::Event::Link(client::Link::Offline));
        login(&mut state, 11, 4);
        let again = Scope { epoch:4, ..scope };
        assert!(observe_visit(&state, &mut gate, again, 6, 18.0).0);
        start(&mut state, b);
        ready(&mut state, b, vec![]);
        assert!(!observe_visit(&state, &mut gate, again, 7, 18.1).1.available);
        let c = ticket(11,4,3);
        start(&mut state,c);
        fail(&mut state,c);
        assert!(!observe_visit(&state,&mut gate,again,8,18.2).1.available);
        assert!(gate.failed && !gate.waiting);
    }

    #[test]
    fn m29yn_retry_before_start_receipt_does_not_guess_which_command_won() {
        let mut state = client::State::default();
        login(&mut state, 11, 2);
        let scope = Scope { owner:11, epoch:2, visit:1, since:0 };
        let mut gate = LoadGate::default();
        assert!(observe_visit(&state, &mut gate, scope, 1, 1.0).0);
        assert!(gate.request_with_reply(scope.login(), false, 16.0, true, MovieReply::None));
        let a = ticket(11,2,1);
        start(&mut state, a);
        ready(&mut state, a, vec![]);
        let (_, stale) = observe_visit(&state, &mut gate, scope, 2, 16.1);
        assert!(!stale.available && gate.waiting);
        let b = ticket(11,2,2);
        start(&mut state, b);
        ready(&mut state, b, vec![]);
        let (_, fresh) = observe_visit(&state, &mut gate, scope, 3, 16.2);
        assert!(fresh.available && !gate.waiting);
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
            MovieReply::Failed(ticket(11, 2, 1)),
            1.3,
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
            ("mixed-selected", mixed_cat.clone(), ready_gate, fixed_sel, 6.0, None, true),
            ("mixed-shuffled", mixed_cat, ready_gate, Selection { shuffle: true, ..fixed_sel },
                6.0, None, true),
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
                true, &HashMap::new(),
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
            let expected_wake = match name {
                "mixed-selected" => resume_help.clone(),
                "mixed-shuffled" => t!("Play a random movie when resuming from sleep.").into(),
                _ => wake_toggle_note(LaunchMode::Default, false),
            };
            assert_eq!(rn, &expected_wake, "{name}: resume note must stay two-line");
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

        // Use the same reservation helper intended for the production field,
        // with real font measurement for every localized variant. The current
        // note's text and state assertions above remain unchanged.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut samples = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for scale in [1.0f32, 1.25, 1.42, 1.5] {
                for width in [400.0f32, 1007.0] {
                    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 64.0 * scale));
                    let room = settings_toggle_geometry(bounds, scale, true).label.width().max(1.0);
                    let measure_note = |note: &str| {
                        super::super::layout_wrapped(
                            ui.painter(), note, egui::FontId::proportional(12.0 * scale),
                            egui::Color32::GRAY, room, 3,
                        ).size().y
                    };
                    let expected_wake_note_height = [
                        measure_note(&resume_help),
                        measure_note(&wake_toggle_note(LaunchMode::Shuffle, true)),
                        measure_note(&wake_toggle_note(LaunchMode::Fallback, true)),
                        measure_note(&wake_toggle_note(LaunchMode::Default, false)),
                    ].into_iter().fold(0.0, f32::max);
                    let measure = |title: &str, note: &str, reserve_wake: bool| {
                        let lg = super::super::layout_wrapped(
                            ui.painter(), title, egui::FontId::proportional(16.0 * scale),
                            egui::Color32::WHITE, room, 2,
                        );
                        let rendered = measure_note(note);
                        let reserved = if reserve_wake {
                            SettingsPageLayout::startup_movie_wake_note_height(rendered, &measure_note)
                        } else {
                            rendered
                        };
                        let h = super::super::steam_field_height(lg.size().y, reserved, true, scale);
                        let row = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, h));
                        let geom = settings_toggle_geometry(row, scale, true);
                        let fits = h >= MIN_TOUCH_TARGET_PX
                            && row.contains_rect(geom.track) && row.contains_rect(geom.label)
                            && geom.label.right() < geom.track.left();
                        (h, rendered, reserved, fits)
                    };
                    let s_title = loc("#Settings_Customization_StartupVideo_Shuffle", "Shuffle Startup Movie");
                    let r_title = loc("#Settings_Customization_StartupVideo_Resume", "Use as Wake Movie");
                    let pairs = recorded_notes.iter().map(|(sn, rn)| (
                        measure(&s_title, sn, false),
                        measure(&r_title, rn, true),
                    )).collect::<Vec<_>>();
                    let saved = measure(&r_title, &wake_toggle_note(LaunchMode::Fallback, true), true);
                    samples.push((scale, width, expected_wake_note_height, pairs, saved));
                }
            }
        });
        textures.finish(&mut out);

        assert_eq!(samples.len(), 8);
        for (scale, width, expected_wake_note_height, pairs, saved) in samples {
            let first_pair = pairs[0];
            assert_eq!(saved.0, first_pair.1.0, "{scale}, {width}");
            assert_eq!(saved.2, expected_wake_note_height);
            assert!(saved.1 <= saved.2 && saved.3);
            for (shuffle, wake) in pairs {
                assert_eq!(shuffle.0, first_pair.0.0, "{scale}, {width}");
                assert_eq!(wake.0, first_pair.1.0, "{scale}, {width}");
                assert_eq!(shuffle.1, shuffle.2, "only Wake reserves other states' notes");
                assert_eq!(wake.2, expected_wake_note_height);
                assert!(wake.1 <= wake.2 && shuffle.3 && wake.3);
            }
        }
        assert_eq!(
            SettingsPageLayout::startup_movie_wake_note_height(48.0, |_| 24.0),
            48.0,
            "a longer current note must never be measured smaller"
        );
    }

    #[test]
    fn m54m_movie_fallback_does_not_replace_saved_choice_or_reuse_old_source() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let a = entry(9, 42, "items/42/first_movie.mp4");
        let b = entry(18, 42, "items/42/second_movie.mp4");
        let unavailable = entry(27, 42, "");
        let original = Catalog::from_inventory(Some(&[a.clone(), b.clone(), unavailable.clone()]));
        let wanted = original.identity(9).unwrap().clone();
        let other = original.identity(18).unwrap().clone();
        let default = Selection { owner: 11, ..Selection::default() };
        let selected = default.next(scope.owner, &original, &Change::Choose(Some(wanted.clone()))).unwrap();
        let saved = selected.next(scope.owner, &original, &Change::Resume(true)).unwrap();
        assert_eq!(saved, Selection { owner: 11, id: 9, shuffle: false, resume: true });
        let opener = original.rows[0].key(scope, "preview");

        // A runtime readback saying all automatic sources just failed is
        // not evidence that the user selected Default. Show fallback,
        // retain the remembered check and leave the manual Preview distinct.
        let project = |catalog: &Catalog, selected: Selection, online, retry_wait| {
            let statuses = if online {
                HashMap::from([(9, CacheStatus::Failed), (18, CacheStatus::Downloaded)])
            } else {
                HashMap::new()
            };
            let mut rows = Vec::new();
            append_online_movie_rows(
                &mut rows, "Synthetic startup movie".into(), scope, catalog, catalog.stamp(),
                LoadGate::default(), selected, 1.0, retry_wait, false, online, &statuses,
            );
            let checked = rows.iter().filter_map(|row| match row {
                Row::Button { checked: true, key, .. } => Some(key.clone()),
                _ => None,
            }).collect::<Vec<_>>();
            let buttons = rows.iter().filter_map(|row| match row {
                Row::Button { key, .. } => Some(key.clone()),
                _ => None,
            }).collect::<Vec<_>>();
            let fallback = rows.iter().filter(|row| matches!(row, Row::Info { value, .. }
                if value == t!("Your saved startup movie is unavailable. Using the default for now."))).count();
            let wake_on = matches!(&rows[2], Row::Toggle { on: true, enabled: true, .. });
            (checked, buttons, fallback, wake_on)
        };
        for online in [true, false] {
            let (checked, buttons, fallback, wake_on) =
                project(&original, saved, online, Some(std::time::Duration::from_secs(3)));
            assert_eq!(checked, vec![original.rows[0].key(scope, "select")]);
            assert!(buttons.contains(&opener) && wake_on);
            assert_eq!(fallback, 1);
            assert!(!buttons.contains(&original.rows[2].key(scope, "preview")));
            assert_eq!(project(&original, saved, online, None).2, 0);
        }

        // The source can disappear while preview is returning. Preserve the
        // saved id/wake but do not carry the old admission or focus to sibling.
        let missing = Catalog::from_inventory(Some(&[b.clone(), unavailable.clone()]));
        assert_eq!(saved.launch_mode(saved.effective(scope.owner, &missing), true), LaunchMode::Fallback);
        assert!(!preview_admitted(saved, saved, &missing, &wanted));
        assert_eq!(saved.next(scope.owner, &missing, &Change::Choose(Some(wanted.clone()))), None);
        let (checked, buttons, fallback, wake_on) = project(&missing, saved, false, None);
        assert!(checked.is_empty() && !buttons.contains(&opener) && wake_on);
        assert_eq!(fallback, 1);
        assert!(buttons.contains(&missing.rows[0].key(scope, "preview")));

        // Explicit selection of a different valid source recovers the fixed
        // intent, then a returning original cannot steal that choice.
        let switched = saved.next(scope.owner, &missing, &Change::Choose(Some(other.clone()))).unwrap();
        assert_eq!(switched, Selection { id: 18, ..saved });
        let mut replacement = a;
        replacement.movie = "items/42/replaced_movie.mp4".into();
        let returned = Catalog::from_inventory(Some(&[replacement, b, unavailable]));
        assert_ne!(returned.rows[0].key(scope, "preview"), opener);
        assert!(!preview_admitted(saved, switched, &returned, &wanted));
        assert!(!preview_admitted(switched, switched, &returned, &wanted));
        assert!(preview_admitted(switched, switched, &returned, &other));
        assert_eq!(project(&returned, switched, true, None).0,
            vec![returned.rows[1].key(scope, "select")]);
        assert_eq!(project(&returned, switched, true, None).2, 0);

        // Default remains an explicit preference action, independent of
        // unavailable sources, not an implicit effect of fallback or preview.
        let reset = switched.next(scope.owner, &returned, &Change::Choose(None)).unwrap();
        assert_eq!(reset, default);
        assert_eq!(project(&returned, reset, true, None).0,
            vec![fixed_movie_control_key(scope, "default")]);
        assert!(!preview_admitted(switched, reset, &returned, &other));
    }

    #[test]
    fn m57m_preview_return_projection_cannot_overwrite_new_selection_or_new_scope() {
        let scope = Scope { owner: 11, epoch: 2, visit: 5, since: 0 };
        let a = entry(9, 42, "items/42/a.mp4");
        let b = entry(18, 42, "items/42/b.mp4");
        let original = Catalog::from_inventory(Some(&[a.clone(), b.clone()]));
        let source = original.identity(9).unwrap().clone();
        let saved = Selection { owner: 11, id: 9, shuffle: false, resume: true };
        let opener = Id::unique(("bp-set-row", APPEARANCE, original.rows[0].key(scope, "preview").as_str()));
        let project = |catalog: &Catalog, view: Scope, selection: Selection, failed: bool| {
            let mut rows = Vec::new();
            append_online_movie_rows(&mut rows, "Synthetic".into(), view, catalog,
                catalog.stamp(), LoadGate::default(), selection, 1.0,
                failed.then_some(std::time::Duration::from_secs(3)), false, true, &HashMap::new());
            let checked = rows.iter().filter_map(|row| match row {
                Row::Button { key, checked: true, .. } => Some(key.clone()), _ => None,
            }).collect::<Vec<_>>();
            let keys = rows.iter().filter_map(|row| match row {
                Row::Button { key, .. } => Some(Id::unique(("bp-set-row", APPEARANCE, key.as_str()))), _ => None,
            }).collect::<Vec<_>>();
            (checked, keys)
        };
        assert!(preview_admitted(saved, saved, &original, &source));
        let (checked, keys) = project(&original, scope, saved, true);
        assert_eq!(checked, vec![original.rows[0].key(scope, "select")]);
        assert!(keys.contains(&opener));
        // No selection change on failed preview; user explicitly picks B.
        let selected = saved.next(scope.owner, &original, &Change::Choose(original.identity(18).cloned())).unwrap();
        assert_eq!(selected, Selection { id: 18, ..saved });
        // An old preview confirmation must not reopen the previous choice.
        assert!(!preview_admitted(saved, selected, &original, &source));
        let (checked, keys) = project(&original, scope, selected, true);
        assert_eq!(checked, vec![original.rows[1].key(scope, "select")]);
        assert!(keys.contains(&opener), "unchanged source may still restore its own focus without selecting it");
        // Catalog generation changes by replacement, not just row order.
        let removed = Catalog::from_inventory(Some(&[b.clone()]));
        assert!(!preview_admitted(selected, selected, &removed, &source));
        assert!(!project(&removed, scope, selected, true).1.contains(&opener));
        let replaced = Catalog::from_inventory(Some(&[
            entry(9, 42, "items/42/new_a.mp4"), b.clone()]));
        assert!(!preview_admitted(selected, selected, &replaced, &source));
        assert!(!project(&replaced, scope, selected, false).1.contains(&opener));
        // Same raw item ID on the next account/relogin/visit is not the
        // semantic opener. A foreign saved choice is never displayed checked.
        for view in [Scope { owner: 12, ..scope }, Scope { epoch: 3, ..scope },
            Scope { visit: 6, ..scope }, Scope { since: 1, ..scope }] {
            let (checked, keys) = project(&original, view, selected, false);
            assert!(!keys.contains(&opener));
            if view.owner != scope.owner {
                assert_eq!(checked, vec![fixed_movie_control_key(view, "default")]);
                let next = selected.next(view.owner, &original,
                    &Change::Choose(original.identity(9).cloned())).unwrap();
                assert_eq!(next, Selection { owner: view.owner, id: 9, shuffle: false, resume: false });
                assert!(!preview_admitted(selected, next, &original, &source));
            } else {
                assert_eq!(checked, vec![original.rows[1].key(view, "select")]);
            }
        }
    }

}
