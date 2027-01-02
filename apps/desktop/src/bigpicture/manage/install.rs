//! First installs share the game detail page's picker. Never treat a lost
//! copy or a failed download as an invitation to choose a new destination.
use super::*;
use crate::builtin::library::{CurrentInstallEstimate, InstallDepotEstimate, MainAction};
#[cfg(test)]
use crate::builtin::library::install_depot_estimate;
use crate::builtin::library::install_storage::{self, Picker, Probe};
use crate::builtin::{is_soundtrack_app, is_soundtrack_entry};
use local::odin_storage::{Space, StorageError};
use model::DownloadPhase;
use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

const INSTALL_MIN_SAFETY_MARGIN: u64 = 64 * 1024 * 1024;
const INSTALL_MAX_SAFETY_MARGIN: u64 = 512 * 1024 * 1024;

fn install_safety_margin(estimated_bytes: u64) -> u64 {
    (estimated_bytes / 20).clamp(INSTALL_MIN_SAFETY_MARGIN, INSTALL_MAX_SAFETY_MARGIN)
}

fn install_required_bytes(estimated_bytes: u64) -> Result<u64, StorageError> {
    if estimated_bytes == 0 {
        return Ok(INSTALL_MIN_SAFETY_MARGIN);
    }
    estimated_bytes
        .checked_add(install_safety_margin(estimated_bytes))
        .ok_or(StorageError::SizeOverflow)
}

fn preflight_space(space: Space, estimated_bytes: u64) -> Result<u64, StorageError> {
    let required = install_required_bytes(estimated_bytes)?;
    space.require_peak(Some(required))?;
    Ok(space.available)
}

pub(in crate::bigpicture) fn capacity_bound(bytes: u64, upward: bool) -> String {
    install_storage::capacity_bound_for(bytes, upward, i18n::language())
}

fn preflight_target_status(incomplete: bool, probe: &Probe, estimated_bytes: u64) -> (bool, String) {
    if incomplete {
        return (false, t!("Scan incomplete").to_string());
    }
    match probe {
        Err(StorageError::Unavailable) => (false, t!("Target unavailable").to_string()),
        Err(error) => (false, install_storage::diagnostic(*error, i18n::language())),
        Ok((_, space)) => match preflight_space(*space, estimated_bytes) {
            Ok(free) => (true, t!("{free} free", free = capacity_bound(free, false))),
            Err(error) => (false, install_storage::diagnostic(error, i18n::language())),
        },
    }
}

/// QA identity is derived solely from the library role and row ordinal.
/// The visible destination still includes its user-facing path, but the
/// exported label can never carry a mount name, filesystem path or account data.
fn install_location_qa_label(path: &Path, main: &Path, index: usize) -> String {
    if path == main {
        t!("Main library").to_string()
    } else {
        format!("{} #{}", t!("Additional library"), index + 1)
    }
}

fn record_install_location_qa(
    hit: &crate::bigpicture::focus::Hit,
    key: Id,
    path: &Path,
    main: &Path,
    index: usize,
) {
    // Only a real, visible row response participates in QA focus lookup.
    // record_focus_label applies the existing opt-in and privacy sanitizer.
    if let Some(response) = &hit.response {
        crate::bigpicture::qa_state::record_focus_label(
            key, response.rect, &install_location_qa_label(path, main, index),
        );
    }
}

#[cfg(test)]
fn estimated_install_bytes(app: Option<&model::OwnedApp>, platform: &str) -> u64 {
    install_depot_estimate(app, platform).lower_bound
}

/// The host header and location rows must use the same current depot estimate,
/// exact selected volume approval and strict safety margin. No filesystem
/// access here: the only capacity evidence is the current Picker batch.
pub(crate) struct InstallLocationReadout {
    pub(crate) estimate: CurrentInstallEstimate,
    pub estimated_bytes: u64,
    pub required_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub ready: bool,
    pub issue: Option<String>,
}

#[cfg(test)]
thread_local! {
    static INSTALL_READBACK_FIXTURE: std::cell::RefCell<Option<(Instant, CurrentInstallEstimate)>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_install_probe_readback<R>(now: Instant, estimate: CurrentInstallEstimate, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { INSTALL_READBACK_FIXTURE.with(|slot| { slot.borrow_mut().take(); }); }
    }
    INSTALL_READBACK_FIXTURE.with(|slot| { assert!(slot.borrow_mut().replace((now, estimate)).is_none()); });
    let _reset = Reset;
    f()
}

fn install_probe_now() -> Instant {
    #[cfg(test)]
    if let Some(now) = INSTALL_READBACK_FIXTURE.with(|slot| slot.borrow().as_ref().map(|(at, _)| *at)) {
        return now;
    }
    Instant::now()
}

pub(crate) fn current_install_estimate(f: &mut Frame, id: AppId, platform: &str) -> CurrentInstallEstimate {
    #[cfg(test)]
    if let Some(estimate) = INSTALL_READBACK_FIXTURE.with(|slot| slot.borrow().as_ref().map(|(_, e)| e.clone())) {
        return estimate;
    }
    if f.app.demo || f.app.exiting { return CurrentInstallEstimate::default(); }
    super::super::screens::with_library(f.app, f.actions, |lib, cx|
        lib.current_install_estimate(cx, id, platform)).unwrap_or_default()
}

pub(crate) fn scoped_install_location_readout(
    estimate: CurrentInstallEstimate, picker: &Picker, chosen: &Path, incomplete: bool,
) -> InstallLocationReadout {
    let mut readout = install_location_readout_with(estimate.bytes(), picker, chosen, incomplete);
    readout.estimate = estimate;
    readout
}

#[cfg(test)]
fn install_location_readout(
    app: Option<&model::OwnedApp>, platform: &str, picker: &Picker,
    chosen: &Path, incomplete: bool,
) -> InstallLocationReadout {
    install_location_readout_with(install_depot_estimate(app, platform), picker, chosen, incomplete)
}

fn install_location_readout_with(
    estimate: InstallDepotEstimate, picker: &Picker, chosen: &Path, incomplete: bool,
) -> InstallLocationReadout {
    // Keep the conservative known subtotal for real shortfall warnings.
    // A sufficient subtotal is not evidence that the full request fits.
    let estimated_bytes = estimate.lower_bound;
    let mut readout = InstallLocationReadout {
        estimate: CurrentInstallEstimate::default(),
        estimated_bytes: estimate.total.unwrap_or(0),
        required_bytes: install_required_bytes(estimated_bytes).ok(),
        available_bytes: None, ready: false, issue: None,
    };
    if picker.launcher_waiting() {
        readout.issue = Some(t!("Busy").to_string());
    } else if chosen.as_os_str().is_empty() {
        readout.issue = Some(t!("Choose an install location").to_string());
    } else if incomplete {
        readout.issue = Some(t!("Scan incomplete").to_string());
    } else if let Some(rows) = picker.rows.get() {
        let count = rows.iter().filter(|(path, _)| path == chosen).count();
        if count > 1 {
            // A duplicated configured path is ambiguous, even if its first
            // asynchronous result happens to match an earlier approval.
            readout.issue = Some(install_storage::message(StorageError::IdentityUnknown).to_owned());
        } else if let Some((path, probe)) = unique_install_root(rows, chosen) {
            // A zero allocation unit fails preflight with SpaceUnknown; do not
            // pair an unverified free-space number with "Free space is unknown".
            readout.available_bytes = probe
                .as_ref()
                .ok()
                .filter(|(_, space)| space.allocation_unit != 0)
                .map(|(_, space)| space.available);
            let (usable, status, awaiting_reselect) = install_display_status(
                false, probe, estimated_bytes, true, picker.marks_selected(chosen, path, probe));
            readout.ready = usable && !awaiting_reselect && estimate.total.is_some();
            if !readout.ready {
                readout.issue = Some(if usable && !awaiting_reselect && estimate.total.is_none() {
                    t!("Unknown").to_string()
                } else { status });
            }
        } else {
            readout.issue = Some(t!("Target unavailable").to_string());
        }
    } else {
        readout.issue = Some(t!("Checking storage…").to_string());
    }
    readout
}

fn library_storage_counts(
    state: &client::State,
    installations: &[model::InstalledGame],
    path: &Path,
    canonical: &Path,
) -> local::ContentSummary {
    local::summarize_installed_with(
        installations
            .iter()
            .filter(|g| g.library == path || g.library == canonical),
        |g| {
            let owned = state.apps.as_ref().and_then(|apps| apps.get(&g.app_id));
            is_soundtrack_entry(owned, Some(g))
        },
    )
}

// Only counts and sizes are cached. The current language formats every label.
fn library_storage_breakdown(summary: local::ContentSummary) -> Option<String> {
    if summary.soundtracks == 0 {
        return None;
    }
    if summary.games > 0 {
        Some(t!(
            "{n} games · {m} soundtracks · {size}",
            n = summary.games,
            m = summary.soundtracks,
            size = ui::bytes(summary.bytes())
        ))
    } else {
        Some(t!(
            "{n} soundtracks · {size}",
            n = summary.soundtracks,
            size = ui::bytes(summary.soundtrack_bytes)
        ))
    }
}

#[derive(Clone, Copy)]
struct EntryCheck {
    demo: bool,
    exiting: bool,
    steam_id: model::SteamId,
    logged_in: bool,
    title_active: bool,
    soundtrack: bool,
    incomplete_scans: bool,
    slot_active: bool,
    transfer_active: bool,
    failed_download: bool,
    installable_app: bool,
    already_installed: bool,
}

impl EntryCheck {
    fn allows(&self) -> bool {
        !self.demo
            && !self.exiting
            && self.steam_id != 0
            && self.logged_in
            && !self.title_active
            && !self.soundtrack
            && !self.incomplete_scans
            && !self.slot_active
            && !self.transfer_active
            && !self.failed_download
            && self.installable_app
            && !self.already_installed
    }
}

fn accepts(bp: &BigPicture, ui: &Ui) -> bool {
    ui.is_enabled() && super::super::handoff::focused(ui.ctx())
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
}

pub(super) fn entry(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, y: &mut f32, width: f32) -> bool {
    let st = &f.app.state;
    let check = EntryCheck {
        demo: f.app.demo,
        exiting: f.app.exiting,
        steam_id: st.steam_id,
        logged_in: st.phase == client::state::Phase::LoggedIn,
        title_active: st.playing == Some(id) || st.launching == Some(id),
        soundtrack: is_soundtrack_app(st, &f.app.local, id),
        incomplete_scans: !f.app.local.incomplete_scans.is_empty(),
        slot_active: bp.slot.active(id),
        transfer_active: super::progress::worker_active(st, id)
            || st.moving.contains_key(&id)
            || st.backing_up.contains_key(&id)
            || st.restoring.as_ref().is_some_and(|r| r.app_id == id)
            || st.download_queue.contains(&id)
            || st.download_held(id),
        failed_download: st.downloads.get(&id).is_some_and(|d| d.phase == DownloadPhase::Failed),
        installable_app: st
            .apps
            .as_ref()
            .and_then(|a| a.get(&id))
            .is_some_and(|a| !a.is_dlc() && !local::is_music_kind(&a.kind)),
        already_installed: f.app.local.installations.iter().any(|g| g.app_id == id),
    };
    if !check.allows() {
        return false;
    }
    let key = Id::unique(("bp-manage-install", st.steam_id, id));
    let online = st.online();
    if with_library(f.app, f.actions, |lib, cx| lib.action_for_copy(cx, id, None)) != Some(MainAction::Install) {
        return false;
    }
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, (58.0 * f.s).max(44.0)));
    *y = rect.bottom() + 14.0 * f.s;
    if online {
        bp.preferred = Some(key);
    }
    let label = if online { t!("Choose an install location") } else { t!("Offline") };
    let hit = super::steam_or_aurora_row(bp, ui, f, key, rect, icons::DOWNLOAD, t!("Install"), label, false, false);
    if !hit.activated || !accepts(bp, ui) {
        return false;
    }
    if !online {
        f.actions.push(extensions::Action::Toast(t!("Go online to install this game.").into()));
        return false;
    }
    bp.focus.pause_frame();
    bp.install = None;
    bp.open(Page::Install(id), f.now);
    true
}

type Results = OnceLock<Vec<(PathBuf, Probe)>>;

// A replacement card can have the same path. Every refresh allocates a
// different result cell. Remember only its identity, not the user's paths.
#[derive(Clone)]
struct Seen {
    owner: model::SteamId,
    app: AppId,
    review: (u64, u64, &'static str, u64), // login epoch, visit, platform, estimated bytes
    estimate: CurrentInstallEstimate, // exact request, not just numeric size
    frame: u64,
    first: u64,
    batch: Weak<Results>,
    presented: Option<Id>,
    target_rows: Arc<[InstallTargetRow]>,
}

#[cfg(test)]
pub(crate) fn fixture_install_target_key(ctx: &egui::Context, owner: model::SteamId, app: AppId,
    path: &Path) -> Option<Id> {
    let seen_key = Id::unique(("bp-install-shown", ctx.viewport_id()));
    let seen = ctx.data(|data| data.get_temp::<Seen>(seen_key))?;
    (seen.owner == owner && seen.app == app)
        .then(|| Id::unique(("bp-install-lib", owner, app, seen.first, path)))
}

// Unlike fixture_install_target_key, this cannot synthesize an actionable row
// from an ID. It only reads the current probe's retained production geometry.
#[cfg(test)]
pub(crate) fn fixture_install_presented_target(
    ctx: &egui::Context, estimate: &CurrentInstallEstimate, visit: u64,
    picker: &Picker, path: &Path,
) -> Option<(Id, Rect, Rect, u64)> {
    let seen_key = Id::unique(("bp-install-shown", ctx.viewport_id()));
    let seen = ctx.data(|data| data.get_temp::<Seen>(seen_key))?;
    if seen.owner != estimate.owner || seen.app != estimate.app || seen.estimate != *estimate
        || seen.review.0 != estimate.login || seen.review.1 != visit
        || !seen.batch.ptr_eq(&Arc::downgrade(&picker.rows)) { return None; }
    let key = Id::unique(("bp-install-lib", seen.owner, seen.app, seen.first, path));
    let mut rows = seen.target_rows.iter().filter(|row| row.key == key);
    let row = rows.next()?;
    (rows.next().is_none() && row.usable && install_row_fully_visible(row.rect, row.clip))
        .then_some((key, row.rect, row.clip, seen.frame))
}

#[derive(Clone, Copy)]
struct InstallTargetRow {
    key: Id,
    rect: Rect,
    clip: Rect,
    usable: bool,
    contact: Option<super::super::RecordingContactDown>,
}

impl InstallTargetRow {
    fn same_presentation(self, other: Self) -> bool {
        self.key == other.key && self.rect == other.rect && self.clip == other.clip
            && self.usable == other.usable
    }

    // Called immediately before the real row is registered. Waiting until
    // after its painter returns is too late to reject Focus's click/sound.
    fn begin_contact(&mut self, ui: &Ui, focus: &mut Focus, prior: &[Self], eligible: bool) -> (bool, bool) {
        let previous = prior.iter().find(|old| self.same_presentation(**old));
        let continuous = eligible && previous.is_some() && install_row_fully_visible(self.rect, self.clip);
        let (down, released) = if continuous {
            ui.input(|i| super::super::recording_contact_edges(
                &i.events, self.rect, previous.and_then(|old| old.contact), true,
            ))
        } else { (None, false) };
        self.contact = down;
        focus.witness_next_pointer_click(self.key, released.then_some(self.rect));
        (continuous, released)
    }

    fn fully_revealed(self, hit: &super::super::focus::Hit) -> bool {
        install_row_fully_visible(self.rect, self.clip) && hit.response.as_ref().is_some_and(|r|
            r.enabled() && r.rect == self.rect && r.interact_rect == self.rect)
    }

    fn accepts(hit: &super::super::focus::Hit, can_select: bool, released: bool) -> bool {
        can_select && hit.activated && (!hit.response.as_ref().is_some_and(|r| r.clicked()) || released)
    }
}

fn install_input_allowed(active: bool, pass: usize, discarding: bool) -> bool {
    active && pass == 0 && !discarding
}

impl Seen {
    // Loan the preceding presentation to this paint. An early return or
    // a non-interactive pass must not retain an older ready footer.
    fn take_steam_presentation(&mut self) -> Option<Id> {
        self.presented.take()
    }

    fn finish_steam_presentation(
        &mut self, previous: Option<Id>, current: Option<Id>, painted: Option<Id>,
    ) {
        // Scrolling can hide a previously read line in this same layout.
        // A different (or missing) layout retires it even if the new layout
        // could not be read yet: A → B → A must not resurrect A's review.
        self.presented = current.filter(|key| painted == Some(*key) || previous == Some(*key));
    }

    fn follow(&mut self, old: &Self) {
        if self.owner == old.owner
            && self.app == old.app
            && self.review == old.review
            && self.estimate == old.estimate
            && self.batch.ptr_eq(&old.batch)
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
        {
            self.first = old.first;
            self.presented = old.presented;
            if old.frame.checked_add(1) == Some(self.frame) {
                self.target_rows = old.target_rows.clone();
            }
        }
    }
}

// A Picker result cell is immutable. The visible modal uses the existing
// asynchronous refresh route, not a second worker or synchronous disk call.
// A new batch/visit gets a new review; an old cell cannot renew its own age.
const INSTALL_PROBE_INTERVAL: Duration = Duration::from_secs(8);
const INSTALL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
// A manual replacement can be made while its retired worker drains, but
// another stalled replacement cannot build an unbounded chain of workers.
#[cfg(test)]
use install_storage::INSTALL_MAX_UNRETURNED;

#[derive(Clone)]
struct InstallProbeAge {
    visit: InstallVisit,
    batch: Weak<Results>,
    pending_since: Instant,
    settled_at: Option<Instant>,
    needs_refresh: bool,
    expired: bool,
    abandoned: Vec<Weak<Results>>,
}

impl InstallProbeAge {
    fn observe(old: Option<Self>, visit: InstallVisit, batch: &Arc<Results>, now: Instant) -> Self {
        let witness = Arc::downgrade(batch);
        let settled = batch.get().is_some();
        let mut abandoned = Vec::new();
        if let Some(mut old) = old {
            old.abandoned.retain(|cell| cell.strong_count() != 0);
            if old.batch.ptr_eq(&witness) {
                old.needs_refresh |= old.visit != visit;
                old.visit = visit;
                if settled { old.settled_at.get_or_insert(now); }
                return old;
            }
            // Carry only cell identity across batches, never a stale result
            // or a prior owner's path. A disappeared worker releases its weak entry.
            abandoned = old.abandoned;
            if old.batch.upgrade().is_some_and(|cell| cell.get().is_none())
                && !abandoned.iter().any(|cell| cell.ptr_eq(&old.batch))
            {
                abandoned.push(old.batch);
            }
        }
        Self { visit, batch: witness, pending_since: now, settled_at: settled.then_some(now),
            needs_refresh: false, expired: false, abandoned }
    }

    fn remaining(&self, now: Instant) -> Duration {
        if self.expired { return Duration::ZERO; }
        match self.settled_at {
            None => INSTALL_PROBE_TIMEOUT.saturating_sub(now.saturating_duration_since(self.pending_since)),
            Some(_) if self.needs_refresh => Duration::ZERO,
            Some(at) => INSTALL_PROBE_INTERVAL.saturating_sub(now.saturating_duration_since(at)),
        }
    }

    /// Atomically settle only the outstanding original cell. A genuine
    /// arriving result wins if published first; a late worker cannot replace
    /// the completed unavailable result or populate any newer batch.
    fn expire(&mut self, batch: &Arc<Results>, now: Instant,
        root: &Path, known: &[PathBuf], chosen: &Path) -> bool
    {
        if self.expired || self.settled_at.is_some() || !self.batch.ptr_eq(&Arc::downgrade(batch))
            || !self.remaining(now).is_zero()
        {
            return false;
        }
        let mut paths = Vec::new();
        for path in std::iter::once(root).chain(known.iter().map(PathBuf::as_path))
            .chain(std::iter::once(chosen))
        {
            if !path.as_os_str().is_empty() && !paths.iter().any(|old: &PathBuf| old == path) {
                // No observed mount identity/capacity: report unknown rather
                // than zero space, a removed drive or a new approval.
                paths.push(path.to_owned());
            }
        }
        let timed_out = batch.set(paths.into_iter().map(|path| (path, Err(StorageError::SpaceUnknown))).collect()).is_ok();
        if batch.get().is_some() {
            self.settled_at = Some(now);
        }
        if timed_out {
            self.expired = true;
            if !self.abandoned.iter().any(|cell| cell.ptr_eq(&self.batch)) {
                self.abandoned.push(self.batch.clone());
            }
        }
        timed_out
    }

    fn settled_cell(&self, batch: &Arc<Results>) -> bool {
        self.batch.ptr_eq(&Arc::downgrade(batch)) && batch.get().is_some()
    }

    // Preserve the existing synthetic result-cell timeout tests. For actual
    // launcher admission, do not confuse a retained UI cell with a thread.
    #[cfg(test)]
    fn can_recheck(&self, batch: &Arc<Results>) -> bool {
        self.settled_cell(batch)
            && self.abandoned.iter().filter(|cell| cell.strong_count() != 0).count()
                < INSTALL_MAX_UNRETURNED
    }

    #[cfg(test)]
    fn can_refresh_automatically(&self, batch: &Arc<Results>) -> bool {
        !self.expired && self.can_recheck(batch)
    }

    #[cfg(test)]
    fn permits_prepaint_recheck(&self, visit: InstallVisit, batch: &Arc<Results>,
        seen: Option<&Seen>, frame: u64) -> bool
    {
        self.can_recheck(batch) && self.matches_presented_recheck(visit,batch,seen,frame)
    }

    fn matches_presented_recheck(&self, visit: InstallVisit, batch: &Arc<Results>,
        seen: Option<&Seen>, frame: u64) -> bool
    {
        self.visit == visit && self.settled_cell(batch)
            && seen.is_some_and(|seen| {
                seen.owner == visit.0 && seen.app == visit.3
                    && seen.review.0 == visit.1 && seen.review.1 == visit.2
                    && seen.batch.ptr_eq(&self.batch)
                    && seen.frame.checked_add(1) == Some(frame)
            })
    }
}

/// All native launcher probe entry points use one exact owner/root/visit
/// identity and one Context-owned worker budget. Never spawn for a hidden,
/// replaced, logged-out or non-retained visit.
pub(crate) fn refresh_install_probe(bp: &mut BigPicture, ui: &Ui, f: &Frame,
    id: AppId, picker: &mut Picker, force: bool)
{
    let owner = f.app.state.steam_id;
    let valid = owner != 0 && f.app.state.launch_epoch != 0 && !f.app.demo && !f.app.exiting
        && f.app.state.phase == client::state::Phase::LoggedIn && bp.page() == Page::Install(id);
    let visit = valid.then_some((owner, f.app.state.launch_epoch, bp.page_focus_epoch, id));
    let ctx = ui.ctx();
    // On discarded/secondary passes do not retire or start a real probe.
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let admit = accepts(bp, ui) && ui.is_visible() && ctx.viewport_id() == egui::ViewportId::ROOT;
    // A verified direct Back from Storage Recovery creates a new Picker
    // visit, not a Cancel Install. Preserve only the pending path intent.
    let returning = visit.is_some() && bp.install_storage_return.as_ref().is_some_and(|origin|
        origin.matches_parent(bp, owner, f.app.state.launch_epoch, id));
    if let Some(choice) = bp.install.as_mut().filter(|choice| choice.0 == id) {
        refresh_install_probe_intent(picker, ui, visit, &f.app.local.steam_root,
            &f.app.local.libraries, &mut choice.1, force, admit, returning);
    }
}

fn refresh_install_probe_intent(picker: &mut Picker, ui: &Ui, visit: Option<InstallVisit>,
    root: &Path, known: &[PathBuf], choice: &mut PathBuf, force: bool, admit: bool,
    returning: bool)
{
    let intended = (returning && visit.is_some() && !root.as_os_str().is_empty()
        && !choice.as_os_str().is_empty()).then(|| choice.clone());
    picker.refresh_launcher(ui, visit, root, known, choice, force, admit);
    if choice.as_os_str().is_empty() && let Some(path) = intended {
        // Approval was retired by Picker. Only the missing path stays visible;
        // a fresh receipt and explicit selection remain necessary.
        *choice = path;
    }
}

/// Host's existing Y recheck must consult the same settled-cell/budget
/// witness before passing force=true to Picker::refresh, not create a
/// second unconditional refresh path. No IO or new authorization here.
pub(crate) fn install_probe_force_allowed(bp: &BigPicture, ui: &Ui, f: &Frame,
    id: AppId, picker: &Picker) -> bool
{
    let owner = f.app.state.steam_id;
    if owner == 0 || f.app.demo || f.app.exiting || bp.page() != Page::Install(id)
        || f.app.state.phase != client::state::Phase::LoggedIn || !accepts(bp, ui)
        || !ui.is_visible() || ui.ctx().will_discard() || ui.ctx().current_pass_index() != 0
    {
        return false;
    }
    let ctx = ui.ctx();
    if picker.launcher_waiting() || !picker.launcher_capacity(ctx) { return false; }
    let viewport = ctx.viewport_id();
    let age_key = Id::unique(("bp-install-probe-age", viewport));
    let seen_key = Id::unique(("bp-install-shown", viewport));
    let visit = (owner, f.app.state.launch_epoch, bp.page_focus_epoch, id);
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|data| {
        let age = data.get_temp::<InstallProbeAge>(age_key);
        let seen = data.get_temp::<Seen>(seen_key);
        age.is_some_and(|age| age.matches_presented_recheck(visit, &picker.rows, seen.as_ref(), frame))
    })
}

// One exact UTF-8 preference can guide focus only on a real admitted row.
// Missing, duplicated, non-round-trippable or unusable roots yield Recheck,
// never an ordinal or an approval token.
fn saved_root_index<P>(saved: &str, entries: &[(PathBuf, P)],
    usable: impl Fn(&PathBuf, &P) -> bool) -> Option<usize> {
    let mut found = entries.iter().enumerate().filter(|(_, (path, _))| path.to_str() == Some(saved));
    let (index, (path, probe)) = found.next()?;
    (found.next().is_none() && usable(path, probe)).then_some(index)
}

fn unique_install_root<'a, P>(entries: &'a [(PathBuf, P)], path: &Path) -> Option<&'a (PathBuf, P)> {
    let mut matching = entries.iter().filter(|(root, _)| root.as_path() == path);
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

fn preflight_space_if_observed(probe: &Probe, estimated_bytes: u64) -> bool {
    probe.as_ref().is_ok_and(|(_, space)| preflight_space(*space, estimated_bytes).is_ok())
}

fn automatic_root_index<P>(entries: &[(PathBuf, P)],
    usable: impl Fn(&PathBuf, &P) -> bool) -> Option<usize> {
    let mut found = entries.iter().enumerate().filter(|(_, (path, probe))|
        path.to_str().is_some() && usable(path, probe));
    let (index, (root, _)) = found.next()?;
    (found.next().is_none() && entries.iter().filter(|(path, _)| path == root).count() == 1)
        .then_some(index)
}

#[test]
fn w52_install_default_root_uses_only_one_exact_usable_candidate() {
    let a = PathBuf::from("/fixture/main");
    let b = PathBuf::from("/fixture/other");
    let wanted = a.to_str().unwrap();
    let usable = |_: &PathBuf, probe: &bool| *probe;
    assert_eq!(saved_root_index(wanted, &[(b.clone(), true), (a.clone(), true)], usable), Some(1));
    assert_eq!(saved_root_index(wanted, &[(a.clone(), false), (b.clone(), true)], usable), None);
    assert_eq!(saved_root_index(wanted, &[(b.clone(), true)], usable), None);
    assert_eq!(saved_root_index(wanted, &[(a.clone(), true), (a.clone(), true)], usable), None);
    assert_eq!(saved_root_index(wanted, &[(a.clone(), true), (b.clone(), true)], usable), Some(0));
    assert_eq!(automatic_root_index(&[(a.clone(), true), (b.clone(), true)], usable), None);
    assert_eq!(automatic_root_index(&[(a.clone(), false), (b.clone(), true)], usable), Some(1));
    assert_eq!(automatic_root_index(&[(a.clone(), true), (a.clone(), false)], usable), None);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let invalid = PathBuf::from(std::ffi::OsString::from_vec(b"/fixture/\xff".to_vec()));
        let replacement = invalid.to_string_lossy().into_owned();
        assert_eq!(saved_root_index(&replacement, &[(invalid,true)], usable), None);
    }
}

#[derive(Clone)]
struct DefaultRootFocus {
    visit: InstallVisit,
    settled: bool,
    root: Option<(PathBuf, local::odin_storage::LibraryId)>,
}

fn same_preferred_volume<T: PartialEq>(old: Option<&(PathBuf, T)>, current: Option<&(PathBuf, T)>) -> bool {
    old.zip(current).is_some_and(|(old, current)| old == current)
}

#[test]
fn w52_install_default_root_never_retargets_after_replacement() {
    let first = (PathBuf::from("/fixture/card"), 1u64);
    let same = first.clone();
    let replaced = (first.0.clone(), 2u64);
    let other = (PathBuf::from("/fixture/other"), 1u64);
    assert!(same_preferred_volume(Some(&first), Some(&same)));
    assert!(!same_preferred_volume(Some(&first), Some(&replaced)));
    assert!(!same_preferred_volume(Some(&first), Some(&other)));
    assert!(!same_preferred_volume(Some(&first), None));
    assert!(!same_preferred_volume(None, Some(&same)));
}

/// Navigation proof only: the last really painted controller-focused root
/// (main row, including partially clipped rows still scrolling in, or a
/// read-only continuation line) and its physical volume. A focus receipt never
/// becomes an install choice.
#[derive(Clone)]
struct InstallRowFocus<V> {
    visit: InstallVisit,
    frame: u64,
    batch: Weak<Results>,
    key: Id,
    row_key: Id,
    root: PathBuf,
    volume: V,
    read_line: Option<usize>,
    waiting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallFocusStep { Abandon, Keep, Wait, Restore(Id), RestoreReadLine(Id, usize), Recheck }

fn install_focus_follow<V>(
    old: &InstallRowFocus<V>, visit: InstallVisit, frame: u64, batch_changed: bool,
    new_row_key: Id, current: Option<Id>, refresh: Id, navigated: bool, exact: Option<bool>,
) -> InstallFocusStep {
    if old.visit != visit || old.frame.checked_add(1) != Some(frame) || navigated
        || current != Some(if old.waiting { refresh } else { old.key })
    { return InstallFocusStep::Abandon; }
    if !old.waiting && !batch_changed && new_row_key == old.row_key && exact == Some(true) {
        return InstallFocusStep::Keep;
    }
    match exact {
        None => InstallFocusStep::Wait,
        Some(true) => match old.read_line {
            Some(line) => InstallFocusStep::RestoreReadLine(new_row_key, line),
            None => InstallFocusStep::Restore(new_row_key),
        },
        Some(false) => InstallFocusStep::Recheck,
    }
}

#[test]
fn w52_install_focus_restores_only_actual_continuing_volume_not_default_index() {
    let cell=Arc::new(Results::new());
    let visit=(7,9,12,42);
    let before=Id::new("first actual other drive");
    let refresh=Id::new("recheck");
    let new=Id::new("same physical drive new probe");
    let mut old=InstallRowFocus{visit,frame:20,batch:Arc::downgrade(&cell),key:before,
        row_key:before,root:PathBuf::from("/fixture/old"),volume:2u64,read_line:None,waiting:false};
    let step=|old:&InstallRowFocus<u64>,visit,frame,changed,key,current,moved,exact|
        install_focus_follow(old,visit,frame,changed,key,current,refresh,moved,exact);
    assert_eq!(step(&old,visit,21,false,before,Some(before),false,Some(true)),InstallFocusStep::Keep);
    assert_eq!(step(&old,visit,21,true,new,Some(before),false,None),InstallFocusStep::Wait);
    assert_eq!(step(&old,visit,21,true,new,Some(before),false,Some(true)),InstallFocusStep::Restore(new));
    assert_eq!(step(&old,visit,21,true,new,Some(before),false,Some(false)),InstallFocusStep::Recheck);
    assert_eq!(step(&old,visit,21,true,new,Some(refresh),false,Some(true)),InstallFocusStep::Abandon);
    assert_eq!(step(&old,(7,9,13,42),21,true,new,Some(before),false,Some(true)),InstallFocusStep::Abandon);
    assert_eq!(step(&old,visit,22,true,new,Some(before),false,Some(true)),InstallFocusStep::Abandon);
    assert_eq!(step(&old,visit,21,true,new,Some(before),true,Some(true)),InstallFocusStep::Abandon);
    old.waiting=true;
    old.frame=21;
    assert_eq!(step(&old,visit,22,false,new,Some(refresh),false,None),InstallFocusStep::Wait);
    assert_eq!(step(&old,visit,22,false,new,Some(refresh),false,Some(true)),InstallFocusStep::Restore(new));
    assert_eq!(step(&old,visit,22,false,new,Some(refresh),false,Some(false)),InstallFocusStep::Recheck);
    let a=PathBuf::from("/fixture/same-name/first");
    let b=PathBuf::from("/fixture/same-name/second");
    let entries=[(b.clone(),9u64),(a.clone(),2u64)];
    assert_eq!(unique_install_root(&entries,&a).map(|(_,v)|*v),Some(2));
    assert_eq!(unique_install_root(&entries,&b).map(|(_,v)|*v),Some(9));
    assert!(unique_install_root(&[(a.clone(),2u64),(a,3)],&entries[1].0).is_none());

    // Read-only continuation line focus follows the same physical-volume proof.
    let read_id = before.with(("read-line", 1usize));
    let mut read_old = InstallRowFocus {
        visit, frame: 30, batch: Arc::downgrade(&cell), key: read_id, row_key: before,
        root: PathBuf::from("/fixture/old"), volume: 2u64, read_line: Some(1), waiting: false,
    };
    assert_eq!(step(&read_old, visit, 31, false, before, Some(read_id), false, Some(true)), InstallFocusStep::Keep);
    assert_eq!(step(&read_old, visit, 31, true, new, Some(read_id), false, None), InstallFocusStep::Wait);
    assert_eq!(step(&read_old, visit, 31, true, new, Some(read_id), false, Some(true)), InstallFocusStep::RestoreReadLine(new, 1));
    assert_eq!(step(&read_old, visit, 31, true, new, Some(read_id), false, Some(false)), InstallFocusStep::Recheck);
    assert_eq!(step(&read_old, visit, 31, true, new, Some(before), false, Some(true)), InstallFocusStep::Abandon);
    read_old.waiting = true;
    read_old.frame = 31;
    assert_eq!(step(&read_old, visit, 32, false, new, Some(refresh), false, Some(true)), InstallFocusStep::RestoreReadLine(new, 1));
    assert_eq!(step(&read_old, visit, 32, false, new, Some(refresh), false, Some(false)), InstallFocusStep::Recheck);
}

#[derive(Default)]
struct Targets {
    first: Option<Id>,
    usable: Option<Id>,
    chosen: Option<Id>,
    selected: Option<Id>,
}

impl Targets {
    fn add(&mut self, key: Id, usable: bool, chosen: bool) {
        self.first.get_or_insert(key);
        if usable { self.usable.get_or_insert(key); }
        if chosen {
            self.chosen = Some(key);
            if usable { self.selected = Some(key); }
        }
    }

    fn preferred(&self, had_choice: bool, refresh: Id) -> Id {
        if had_choice {
            // A missing choice is not permission to move to a different disk.
            self.chosen.unwrap_or(refresh)
        } else {
            self.usable.or(self.first).unwrap_or(refresh)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Detail {
    title: String,
    status: String,
    media: Option<String>,
    usable: bool,
    chosen: bool,
}

#[derive(Default)]
struct Details {
    focused: Option<Detail>,
    chosen: Option<Detail>,
    usable: Option<Detail>,
    first: Option<Detail>,
}

impl Details {
    fn observe(
        &mut self,
        title: &str,
        status: &str,
        media: Option<String>,
        usable: bool,
        chosen: bool,
        focused: bool,
    ) {
        let make = || Detail {
            title: title.to_owned(),
            status: status.to_owned(),
            media: media.clone(),
            usable,
            chosen,
        };
        if focused {
            self.focused = Some(make());
        }
        if chosen {
            self.chosen = Some(make());
        }
        if usable && self.usable.is_none() {
            self.usable = Some(make());
        }
        if self.first.is_none() {
            self.first = Some(make());
        }
    }

    fn resolve(self, had_choice: bool) -> Option<Detail> {
        if let Some(detail) = self.focused {
            return Some(detail);
        }
        if had_choice {
            return self.chosen;
        }
        self.usable.or(self.first)
    }
}

fn status_detail(usable: bool, status: &str) -> Option<String> {
    let text = status.trim();
    if usable {
        (!text.is_empty()).then(|| text.to_owned())
    } else if text.is_empty() {
        Some(t!("Target unavailable").to_string())
    } else {
        Some(t!("Unavailable: {reason}", reason = text).to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    Stable(Id),
    Review,
    Settings,
}

// A pointer-down on a disabled button, another drive, an older probe or
// a different set of options must not authorize this installation.
fn confirmation(selected: Option<Id>, ready: bool, shortcut: bool, platform: &str) -> Location {
    match selected {
        Some(key) if ready => Location::Stable(key.with(("bp-install-go", shortcut, platform))),
        _ => Location::Review,
    }
}

// Recheck and the Install footer can be visible at different offsets of the
// same compact scroll area. Recheck is not the destination review or the
// affirmative control. Only carry the exact already presented selection;
// the host still gates the actual Install hit and current storage readout.
fn reviewed_footer_target(
    selected: Option<Id>, presented: Option<Id>, outer_scroll: bool, recheck_visible: bool,
) -> Option<Id> {
    selected.filter(|&key| presented == Some(key) && (outer_scroll || recheck_visible))
}

// The readable-row witness must describe the exact bytes that were painted.
// The full catalog/request identity is independently retained by Seen::follow;
// equal-size changes must still retire the old selection there.
fn install_readable_presentation(
    key: Id, title: &str, status: &str, row_width: f32, ms: f32, pixels_per_point: f32,
    estimate: &CurrentInstallEstimate, long: bool,
) -> Id {
    let bytes = estimate.bytes();
    key.with(("install-readable", title, status,
        row_width.to_bits(), ms.to_bits(), pixels_per_point.to_bits(),
        bytes.lower_bound, bytes.total, long))
}

type InstallVisit = (model::SteamId, u64, u64, AppId);

#[derive(Clone, Copy)]
struct InstallConnection {
    visit: InstallVisit,
    needs_readback: bool,
}

impl InstallConnection {
    fn new(visit: InstallVisit) -> Self {
        Self { visit, needs_readback: false }
    }

    /// Wait out an already running read before requesting a fresh one. Its
    /// result can never be used directly as the post-reconnect readback.
    fn observe(&mut self, online: bool, settled: bool) -> bool {
        if !online {
            self.needs_readback = true;
            return false;
        }
        if settled {
            std::mem::take(&mut self.needs_readback)
        } else {
            false
        }
    }
}

// Local storage recovery only reads the device. A usable local read is
// never consent to install, including while reconnect is waiting to rescan.
fn install_location_actions(safe_view: bool, online: bool, pending: bool) -> (bool, bool) {
    (safe_view, safe_view && online && !pending)
}

fn withdraw_unavailable_approval(
    picker: &mut Picker, choice: &mut PathBuf, probe: Option<&Probe>, usable: bool,
) {
    let continuous = usable && probe.is_some_and(|probe| picker.marks_selected(choice, choice, probe));
    if !choice.as_os_str().is_empty() && !continuous {
        let intended = choice.clone();
        picker.select(choice, &intended, &Err(StorageError::ConfirmationRequired));
    }
}

use super::super::screens::steam_install_modal_metrics;

fn install_row_fully_visible(rect: Rect, clip: Rect) -> bool {
    rect.is_finite() && clip.is_finite() && rect.is_positive() && clip.contains_rect(rect)
}

// ScrollArea rounds the content origin to pixels. At rest that can place
// the first row just above the fractional list boundary, so its response is
// permanently clipped. Align only the unscrolled origin to the list itself.
// An ancestor clip or a real scroll must still be able to hide the row.
fn install_location_list(
    ui: &mut Ui,
    list_rect: Rect,
    salt: impl egui::AsIdSalt,
    mut draw_rows: impl FnMut(&mut Ui, &mut f32, f32),
) {
    let list_clip = ui.clip_rect().intersect(list_rect);
    ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
        ui.set_clip_rect(list_clip);
        let outer_width = ui.available_rect_before_wrap().width();
        egui::ScrollArea::vertical()
            .id_salt(salt)
            .max_height(list_rect.height())
            .min_scrolled_height(0.0)
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let origin = ui.min_rect().top();
                let top = if viewport.top() == 0.0 {
                    // The child UI also rounds its own clip to the egui grid.
                    let grid_top = egui::emath::GuiRounding::round_ui(list_rect).top();
                    origin.max(list_rect.top()).max(grid_top)
                } else {
                    origin
                };
                let mut bottom = top;
                // The child origin is pixel-rounded, but rows start at the
                // original list edge. Subtract just the scrollbar allocation
                // from that span. An ancestor clip must not resize a target.
                let reserved = (outer_width - viewport.width()).max(0.0);
                let right = list_rect.right() - reserved;
                let width = (right - list_rect.left()).min(ui.available_width()).max(1.0);
                draw_rows(ui, &mut bottom, width);
                ui.set_min_height((bottom - top).max(0.0));
            });
    });
}

fn steam_install_location_budget(bottom: f32, y: f32, caller_scale: f32) -> f32 {
    // screens::install_page lays out a shortcut row, then fixes the action
    // buttons at the bottom of the same D01 card. Neither belongs to the list.
    let footer_row = (46.0 * caller_scale).max(paint::MIN_HIT_TARGET_PX);
    (bottom - y - 2.0 * footer_row - 34.0 * caller_scale).max(0.0)
}

fn install_title_for_width(
    painter: &egui::Painter, title: &str, font: egui::FontId, width: f32,
) -> String {
    if paint::text_width(painter, title, font.clone()) <= width {
        return title.to_owned();
    }
    let chars: Vec<_> = title.char_indices().map(|(i, _)| i).chain([title.len()]).collect();
    let count = chars.len() - 1;
    let mut best = String::from("…");
    let (mut lo, mut hi) = (1, count.saturating_sub(1));
    while lo <= hi {
        let n = lo + (hi - lo) / 2;
        let prefix = n.div_ceil(3);
        let suffix = n - prefix;
        let candidate = format!("{}…{}", &title[..chars[prefix]], &title[chars[count - suffix]..]);
        if paint::text_width(painter, &candidate, font.clone()) <= width {
            best = candidate;
            lo = n + 1;
        } else {
            hi = n - 1;
        }
    }
    best
}

// Steam's action row reserves at most 42% for the single-line status.
/// Preserve the original compact shape when that fits; otherwise give the
/// actual status its own measured lines in the same (single) selectable row.
fn install_status_stack(p: &egui::Painter, width: f32, s: f32, status: &str)
    -> Option<std::sync::Arc<egui::Galley>> {
    use super::super::steam_ui::modals::zoo;
    let padding = 2.0 * zoo::CONTEXT_MENU_PAD_CSS * s;
    let font = w::font(15.0 * s);
    if paint::text_width(p, status, font.clone()) <= ((width - padding) * 0.42).max(1.0) {
        return None;
    }
    let body = (width - padding - 28.0 * s).max(1.0);
    let mut job = egui::text::LayoutJob::simple(status.to_owned(), font,
        egui::Color32::PLACEHOLDER, body);
    job.wrap.break_anywhere = true;
    Some(p.layout_job(job))
}

fn install_status_row_height(minimum: f32, s: f32, stack: Option<&egui::Galley>) -> f32 {
    stack.map_or(minimum, |status| minimum.max(36.0 * s + status.size().y))
}

// With a very short internal list viewport an oversized visual row can
// never become fully visible, so its real A/press gate could never open.
// Keep the compact hit target and its full reason as a noninteractive
// scrollable continuation. The fixed action footer still owns its own area.
fn install_stack_in_row(height: f32, budget: f32, outer_scroll: bool) -> bool {
    outer_scroll || height <= budget
}

#[allow(clippy::too_many_arguments)]
fn paint_install_stack(ui: &Ui, bp: &mut BigPicture, key: Id, row: Rect, clip: Rect,
    icon: &str, title: &str, status: &str, selected: bool, s: f32,
    galley: std::sync::Arc<egui::Galley>) -> super::super::focus::Hit {
    use super::super::steam_skin::SpPalette;
    use super::super::steam_ui::modals::zoo;
    let hit = zoo::zoo_action_row(ui, &mut bp.focus, key, row, clip, Some(icon),
        "", "", selected, false, s);
    let p = ui.painter().with_clip_rect(clip.intersect(row));
    let x = row.left() + (zoo::CONTEXT_MENU_PAD_CSS + 28.0) * s;
    let width = (row.right() - x - zoo::CONTEXT_MENU_PAD_CSS * s).max(1.0);
    let title_font = w::font_medium(16.0 * s);
    let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
    let sub = if hit.focused { SpPalette::FOCUS_INK }
        else if selected { SpPalette::BLUE_8 } else { zoo::CONTEXT_MENU_IDLE_INK };
    let top = row.center().y - (24.0 * s + galley.size().y) * 0.5;
    paint::line(&p, pos2(x, top + 10.0 * s), Align2::LEFT_CENTER,
        title, title_font, ink, width);
    paint::line_galley(&p, pos2(x, top + 24.0 * s), Align2::LEFT_TOP,
        status, galley, sub);
    hit
}

/// Keep human row numbers stable across a recheck and reshuffle during
/// this visit. These local IDs don't attest to storage or escape the UI.
#[derive(Clone, Default)]
struct InstallOrdinals(std::collections::HashMap<Id, usize>);

impl InstallOrdinals {
    fn number(&mut self, path: &Path) -> usize {
        let next = self.0.len() + 1;
        *self.0.entry(Id::unique(("install-path-number", path))).or_insert(next)
    }
}

fn install_target_title(path: &Path, main: &Path, probe: &Probe, number: usize) -> String {
    use std::fmt::Write as _;
    let mount = probe.as_ref().ok().map(|(volume, _)| volume.mount_point());
    let role = install_storage::location(path, main, mount);
    // Do not silently turn two different non-Unicode paths into U+FFFD,
    // or let a path newline replace the real status line in the review.
    let mut title = format!("{number} · {role}   ·   ");
    for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                title.extend(ch.escape_default());
            } else {
                title.push(ch);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(&mut title, "\\x{byte:02x}");
        }
    }
    title
}

fn install_compact_title_width(p: &egui::Painter, width: f32, s: f32, status: &str, stacked: bool) -> f32 {
    use super::super::steam_ui::modals::zoo;
    let padding = 2.0 * zoo::CONTEXT_MENU_PAD_CSS * s;
    let status_width = if stacked { 0.0 } else {
        12.0 * s + paint::text_width(p, status, w::font(15.0 * s))
            .min(((width - padding) * 0.42).max(1.0))
    };
    (width - padding - 28.0 * s - status_width).max(1.0)
}

fn install_readable_galley(
    p: &egui::Painter, title: &str, status: &str, width: f32, s: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        format!("{title}\n{status}"), w::font(15.0 * s), egui::Color32::PLACEHOLDER,
        width.max(1.0),
    );
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

fn install_summary_lines_fit(p: &egui::Painter, clip: Rect,
    title: (&str, egui::FontId, egui::Pos2), status: (&str, egui::FontId, egui::Pos2),
) -> bool {
    let bounds = |(text, font, at): (&str, egui::FontId, egui::Pos2)| {
        let galley = paint::layout_line(p, text, font, egui::Color32::WHITE, clip.width());
        if galley.elided { return None; }
        let layout = Align2::LEFT_CENTER.anchor_size(at, galley.size());
        let ink = galley.mesh_bounds.translate(layout.min.to_vec2() - galley.rect.min.to_vec2());
        Some(if ink.is_positive() { layout.union(ink) } else { layout })
    };
    bounds(title).zip(bounds(status)).is_some_and(|(title, status)| {
        title.bottom() <= status.top()
            && install_row_fully_visible(title, clip) && install_row_fully_visible(status, clip)
    })
}

fn install_line_bounds(galley: &egui::Galley, origin: egui::Pos2) -> Vec<Rect> {
    galley.rows.iter().filter_map(|row| {
        let logical = row.rect().translate(origin.to_vec2());
        let ink = row.visuals.mesh_bounds.translate((origin + row.pos.to_vec2()).to_vec2());
        let bounds = if ink.is_positive() { logical.union(ink) } else { logical };
        bounds.is_positive().then_some(bounds)
    }).collect()
}

#[derive(Clone)]
struct InstallReadableProof {
    key: Id,
    batch: Weak<Results>,
    frame: u64,
    seen_lines: Vec<bool>,
}

impl InstallReadableProof {
    fn observe(previous: Option<&Self>, key: Id, batch: &Arc<Results>, frame: u64,
        lines: &[Rect], clip: Rect) -> Self
    {
        let batch = Arc::downgrade(batch);
        let mut seen_lines = previous.filter(|old| {
            old.key == key && old.batch.ptr_eq(&batch) && old.seen_lines.len() == lines.len()
                && old.frame.checked_add(1) == Some(frame)
        }).map_or_else(|| vec![false; lines.len()], |old| old.seen_lines.clone());
        for (seen, rect) in seen_lines.iter_mut().zip(lines) {
            *seen |= install_row_fully_visible(*rect, clip);
        }
        Self { key, batch, frame, seen_lines }
    }

    fn complete(&self) -> bool {
        !self.seen_lines.is_empty() && self.seen_lines.iter().all(|shown| *shown)
    }
}

// A non-installing continuation inside the existing scroll owner. A
// controller can reach each measured line; touch uses that same scroll
// area. None of these focus stops is a disk selection or an Install action.
#[allow(clippy::too_many_arguments)]
fn draw_install_readable(
    ui: &Ui, bp: &mut BigPicture, key: Id, left: f32, y: &mut f32, width: f32,
    clip: Rect, title: &str, status: &str, usable: bool, s: f32,
    restore_line: Option<usize>,
) -> (Vec<Rect>, bool, Option<usize>) {
    use super::super::steam_skin::SpPalette;
    let pad = (12.0 * s).min(width * 0.1);
    let galley = install_readable_galley(ui.painter(), title, status, width - 2.0 * pad, s);
    let origin = pos2(left + pad, *y);
    let lines = install_line_bounds(&galley, origin);
    let restored_line = restore_line
        .and_then(|want| (!lines.is_empty()).then(|| want.min(lines.len() - 1)));
    if let Some(target) = restored_line {
        bp.focus.current = Some(key.with(("read-line", target)));
    }
    let mut focused_line = None;
    for (index, &line) in lines.iter().enumerate() {
        let stop = Rect::from_min_max(pos2(left, line.top()), pos2(left + width, line.bottom()));
        let hit = bp.focus.item(ui, key.with(("read-line", index)), stop, clip, Place::Page);
        if hit.focused {
            focused_line = Some(index);
            bp.focus.ring_around_clipped(stop, 0.0, clip);
            if !bp.focus.by_pointer
                && (bp.focus.moved || bp.focus.last_dir.is_some() || hit.activated
                    || restored_line == Some(index))
                && !install_row_fully_visible(stop, clip)
            {
                ui.scroll_to_rect(stop, None);
            }
        }
    }
    let ink = if usable { SpPalette::HIGH_EMPHASIS } else { SpPalette::AMBER };
    let p = ui.painter().with_clip_rect(clip);
    let full = !galley.elided;
    let height = galley.size().y.max(if galley.mesh_bounds.is_positive() { galley.mesh_bounds.bottom() } else { 0.0 });
    let rect = Rect::from_min_size(origin, vec2(galley.size().x, height));
    if rect.intersect(clip).is_positive() {
        // Real path text is shown locally, not recorded as a QA focus label.
        p.galley(origin, galley, ink);
    }
    *y += height;
    (lines, full, focused_line)
}

fn install_display_status(incomplete: bool, probe: &Probe, estimated: u64,
    chosen: bool, approved: bool) -> (bool, String, bool) {
    let (usable, status) = preflight_target_status(incomplete, probe, estimated);
    let awaiting_reselect = chosen && usable && !approved;
    let status = if awaiting_reselect {
        format!("{} · {status}", install_storage::message(StorageError::ConfirmationRequired))
    } else { status };
    (usable, status, awaiting_reselect)
}

fn install_summary_empty_message(expired: bool, ready_count: Option<usize>) -> &'static str {
    if expired {
        t!("Free space is unknown")
    } else if ready_count.is_some_and(|count| count > 0) {
        t!("Choose an install location")
    } else if ready_count.is_some() {
        t!("No library folders found")
    } else {
        t!("Checking storage…")
    }
}

fn install_recheck_button_width(p: &egui::Painter, label: &str, width: f32, pad_x: f32, ms: f32) -> f32 {
    use super::super::steam_ui::modals::zoo;
    let text = format!("{}  {label}", icons::DRIVES);
    let wanted = paint::text_width(p, &text, w::font(16.0 * ms)) + 2.0 * zoo::BUTTON_PAD_X_CSS * ms;
    wanted
        .clamp(128.0 * ms, (width * 0.48).max(128.0 * ms))
        .min((width * 0.56).max(paint::MIN_HIT_TARGET_PX))
        .min((width - 2.0 * pad_x).max(1.0))
}

fn install_media_volume<'a>(
    path: &Path,
    main: &Path,
    incomplete: bool,
    probe: &'a Probe,
    scanned: Option<&local::odin_storage::LibraryId>,
) -> Option<&'a local::odin_storage::LibraryId> {
    // An installed row has no atomic removable-volume stamp. A match between
    // the picker probe and the inventory's scan identity is needed every time.
    let (volume, space) = probe.as_ref().ok()?;
    (!incomplete && path == main && volume.root() == path
        && volume.mount_point() == Path::new("/") && space.allocation_unit != 0
        && Some(volume) == scanned).then_some(volume)
}

#[derive(Clone, Default)]
struct InstallMediaCache {
    entry: Option<(InstallVisit, local::odin_storage::LibraryId, u64, u64, local::ContentSummary)>,
}

impl InstallMediaCache {
    fn summary(
        &mut self,
        visit: InstallVisit,
        volume: Option<&local::odin_storage::LibraryId>,
        inventory_rev: u64,
        apps_rev: u64,
        build: impl FnOnce(&local::odin_storage::LibraryId) -> local::ContentSummary,
    ) -> Option<local::ContentSummary> {
        let Some(volume) = volume else {
            self.entry = None;
            return None;
        };
        if let Some((old_visit, old_volume, old_inventory, old_apps, summary)) = &self.entry
            && (*old_visit, old_volume, *old_inventory, *old_apps)
                == (visit, volume, inventory_rev, apps_rev)
        {
            return Some(*summary);
        }
        let summary = build(volume);
        // A known empty/no-soundtrack summary is an equally useful cache hit.
        self.entry = Some((visit, volume.clone(), inventory_rev, apps_rev, summary));
        Some(summary)
    }
}

pub(crate) fn locations(
    bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId,
    y: &mut f32, picker: &mut Picker, chosen: &Path, outer_scroll: bool,
) -> Location {
    let steam_skin = f.is_steam_skin();
    let s = f.s;
    let (ms, steam_row_h, steam_row_gap, steam_summary_h) =
        steam_install_modal_metrics(f.view.height(), s);
    let (c_dim, c_away) = if steam_skin {
        (
            crate::bigpicture::steam_skin::SpPalette::GREYNEUTRAL_12,
            crate::bigpicture::steam_skin::SpPalette::AMBER,
        )
    } else {
        (f.t.text_dim, f.t.away)
    };
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(960.0 * s);
    if is_soundtrack_app(&f.app.state, &f.app.local, id) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            w::font(18.0 * s),
            c_dim,
            width,
            usize::MAX,
        )
        .bottom()
            + 14.0 * s;
        return Location::Review;
    }
    if f.app.state.playing == Some(id) || f.app.state.launching == Some(id) {
        *y = paint::wrapped(
            ui.painter(),
            pos2(left, *y),
            t!("Close the game first."),
            w::font(18.0 * s),
            c_away,
            width,
            usize::MAX,
        )
        .bottom()
            + 14.0 * s;
        return Location::Review;
    }
    let refresh = Id::unique(("bp-install-refresh", id));
    let owner = f.app.state.steam_id;
    let owner_view = owner != 0 && !f.app.demo && !f.app.exiting && bp.page() == Page::Install(id);
    let signed_in = f.app.state.phase == client::state::Phase::LoggedIn;
    let online = signed_in && f.app.state.online();
    let first_pass = ui.ctx().current_pass_index() == 0;
    let retained_pass = first_pass && !ui.ctx().will_discard();
    // The actual Back pop created a new visit. While the bounded fresh probe
    // is pending, don't replay old geometry, and let any new navigation win.
    if retained_pass && bp.install_storage_return.as_ref().is_some_and(|origin|
        !owner_view || !signed_in || !origin.matches_parent(bp,owner,f.app.state.launch_epoch,id)
        || bp.focus.by_pointer || bp.focus.last_dir.is_some() || f.x || f.y
        || bp.focus.current.is_some_and(|key| key!=origin.origin && key!=refresh)) {
        bp.install_storage_return=None;
    }
    let connection_key = Id::unique(("bp-install-connection", ui.ctx().viewport_id()));
    let visit = (owner, f.app.state.launch_epoch, bp.page_focus_epoch, id);
    let probe_age_key = Id::unique(("bp-install-probe-age", ui.ctx().viewport_id()));
    let now = install_probe_now();
    let (probe_age, expired_now) = ui.ctx().data_mut(|data| {
        let mut age = InstallProbeAge::observe(data.get_temp(probe_age_key), visit, &picker.rows, now);
        let expired_now = owner_view && signed_in && retained_pass && !picker.launcher_waiting() && age.expire(&picker.rows, now,
            &f.app.local.steam_root, &f.app.local.libraries, chosen);
        if owner_view && retained_pass { data.insert_temp(probe_age_key, age.clone()); }
        (age, expired_now)
    });
    if expired_now {
        if let Some((app, path, ..)) = bp.install.as_mut()
            && *app == id && path.as_path() == chosen
        {
            withdraw_unavailable_approval(picker, path, None, false);
        }
        ui.ctx().request_repaint();
    }
    let capacity = picker.launcher_capacity(ui.ctx()) && !picker.launcher_waiting();
    let (recheck, connection_pending) = ui.ctx().data_mut(|data| {
        let mut connection = data.get_temp::<InstallConnection>(connection_key)
            .filter(|connection| connection.visit == visit)
            .unwrap_or_else(|| InstallConnection::new(visit));
        // A timeout is not the real pre-reconnect receipt. Do not silently
        // launch another worker when the expired cell becomes settled.
        let recheck = owner_view && retained_pass
            && connection.observe(online, capacity && !probe_age.expired && probe_age.settled_cell(&picker.rows));
        if owner_view && retained_pass {
            data.insert_temp(connection_key, connection);
        }
        (recheck, connection.needs_readback)
    });
    if owner_view && retained_pass && (!online || recheck)
        && let Some((app, path, ..)) = bp.install.as_mut()
        && *app == id && path.as_path() == chosen
    {
        withdraw_unavailable_approval(picker, path, None, false);
        if recheck {
            refresh_install_probe(bp, ui, f, id, picker, true);
            ui.ctx().request_repaint();
        }
    }
    if owner_view && !online {
        *y = paint::wrapped(ui.painter(), pos2(left, *y), t!("Go online to install this game."),
            w::font(18.0 * s), c_away, width, usize::MAX).bottom() + 8.0 * s;
    }
    let (local_recovery, active) =
        install_location_actions(owner_view && signed_in && accepts(bp, ui), online, connection_pending);
    let input_active = install_input_allowed(active, ui.ctx().current_pass_index(), ui.ctx().will_discard());
    let recovery_input = install_input_allowed(local_recovery, ui.ctx().current_pass_index(), ui.ctx().will_discard());
    let platform = bp
        .install
        .as_ref()
        .filter(|(app, ..)| *app == id)
        .map_or("windows", |(_, _, _, os)| *os);
    if owner_view && retained_pass && ui.is_visible() && ui.clip_rect().intersect(f.view).is_positive() {
        let remaining = probe_age.remaining(now);
        if picker.launcher_waiting() {
            // Also recover when a retired worker panicked or its final repaint
            // was lost while the page was closed. Busy never spins at 0ms.
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        } else if picker.rows.get().is_none() && probe_age.batch.ptr_eq(&Arc::downgrade(&picker.rows)) {
            // Even a worker that never reports must wake the real UI once.
            ui.ctx().request_repaint_after(remaining);
        } else if active && capacity && !probe_age.expired && probe_age.settled_cell(&picker.rows) {
            if remaining.is_zero() {
                if bp.install.as_ref().is_some_and(|choice| choice.0 == id && choice.1.as_path() == chosen) {
                    refresh_install_probe(bp, ui, f, id, picker, true);
                    ui.ctx().request_repaint();
                }
            } else {
                ui.ctx().request_repaint_after(remaining);
            }
        }
    }
    let estimate = current_install_estimate(f, id, platform);
    let selected_readout = scoped_install_location_readout(estimate.clone(), picker, chosen,
        f.app.local.incomplete_scans.iter().any(|path| path.as_path() == chosen));
    let estimated_bytes = estimate.bytes().lower_bound;
    let review = (f.app.state.launch_epoch, bp.page_focus_epoch, platform, estimated_bytes);
    let rows = picker.rows.clone();
    let ready = if picker.launcher_waiting() { None } else { rows.get() };
    let main_root = f.app.local.steam_root.as_path();
    let media_volume = ready.and_then(|entries| unique_install_root(entries, main_root))
        .and_then(|(path, probe)| {
            let incomplete = f.app.local.incomplete_scans.contains(path);
            let scanned = local::odin_storage::scanned_library(path).ok();
            install_media_volume(path, main_root, incomplete, probe, scanned.as_ref())
        });
    let media_key = Id::unique(("bp-install-media", ui.ctx().viewport_id()));
    let main_media = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<InstallMediaCache>(media_key).summary(
            visit, media_volume, f.app.local_rev, f.app.apps_rev,
            |volume| library_storage_counts(
                &f.app.state, &f.app.local.installations, main_root, volume.canonical_root(),
            ),
        )
    });
    let frame = ui.ctx().cumulative_frame_nr();
    let seen_key = Id::unique(("bp-install-shown", ui.ctx().viewport_id()));
    let waiting_for_worker = picker.launcher_waiting();
    let recheck_allowed = !waiting_for_worker && picker.launcher_capacity(ui.ctx()) && probe_age.settled_cell(&rows);
    let (first, previously_presented, previously_revealed) = ui.ctx().data_mut(|data| {
        if ready.is_none() || !local_recovery {
            if retained_pass {
                data.remove::<Seen>(seen_key);
            }
            return (frame, None, Arc::default());
        }
        let mut now = Seen { owner, app: id, review, estimate: estimate.clone(), frame, first: frame,
            batch: Arc::downgrade(&rows), presented: None, target_rows: Arc::default() };
        if let Some(old) = data.get_temp::<Seen>(seen_key) {
            now.follow(&old);
        }
        if !retained_pass {
            // Extra paint retains the existing navigation IDs, not input proof.
            return (now.first, None, Arc::default());
        }
        if !active {
            // Keep the witness for a non-mutating local Recheck, not an
            // offline Install footer or a pre-disconnect destination.
            now.presented = None;
        }
        let previous_rows = std::mem::take(&mut now.target_rows);
        let presented = if steam_skin { now.take_steam_presentation() } else { now.presented };
        let result = (now.first, presented,
            if active { previous_rows } else { Arc::default() });
        data.insert_temp(seen_key, now);
        result
    });
    let shown = frame != first;
    // Keep the user's actual focused drive across the immutable probe-cell
    // replacement, not the selected/default drive or the previous ordinal.
    // A missing/replaced/ambiguous root returns to Recheck with no new intent.
    let focus_key = Id::unique(("install-row-focus-proof",ui.ctx().viewport_id()));
    let mut focus_proof: Option<InstallRowFocus<local::odin_storage::LibraryId>> = if input_active && retained_pass {
        ui.ctx().data(|data| data.get_temp(focus_key))
    } else { None };
    let mut focus_transition = None;
    let mut restore_read_line: Option<(PathBuf, usize)> = None;
    if let Some(old) = focus_proof.as_mut() {
        let next_key = Id::unique(("bp-install-lib",owner,id,first,old.root.as_path()));
        let exact = ready.map(|entries| unique_install_root(entries,&old.root)
            .and_then(|(_,probe)|probe.as_ref().ok())
            .is_some_and(|(volume,_)|volume==&old.volume));
        let step = install_focus_follow(old,visit,frame,!old.batch.ptr_eq(&Arc::downgrade(&rows)),
            next_key,bp.focus.current,refresh,bp.focus.moved || bp.focus.by_pointer || bp.focus.last_dir.is_some(),exact);
        match step {
            InstallFocusStep::Abandon => focus_proof=None,
            InstallFocusStep::Keep => { old.frame=frame; }
            InstallFocusStep::Wait => {
                if !old.waiting {
                    bp.focus.current=Some(refresh);
                    bp.focus.by_pointer=false;
                    bp.focus.take_press();
                    bp.focus.moved=true;
                }
                old.waiting=true;
                old.frame=frame;
                old.batch=Arc::downgrade(&rows);
                focus_transition=Some(refresh);
            }
            InstallFocusStep::Restore(key) => {
                bp.focus.current=Some(key);
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.focus.moved=true;
                old.key=key;
                old.row_key=key;
                old.read_line=None;
                old.waiting=false;
                old.frame=frame;
                old.batch=Arc::downgrade(&rows);
                focus_transition=Some(key);
                ui.ctx().request_repaint();
            }
            InstallFocusStep::RestoreReadLine(row_key, line) => {
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.focus.moved=true;
                old.row_key=row_key;
                old.waiting=false;
                old.frame=frame;
                old.batch=Arc::downgrade(&rows);
                restore_read_line=Some((old.root.clone(), line));
                focus_transition=Some(row_key);
                ui.ctx().request_repaint();
            }
            InstallFocusStep::Recheck => {
                bp.focus.current=Some(refresh);
                bp.focus.by_pointer=false;
                bp.focus.take_press();
                bp.focus.moved=true;
                focus_proof=None;
                focus_transition=Some(refresh);
            }
        }
    }
    let mut painted_focus = None;
    let had_choice = !chosen.as_os_str().is_empty();
    let preference = if owner_view && signed_in && !had_choice {
        super::super::settings::current_install_root_preference(bp, f, ui.ctx())
    } else { None };
    let preference_index = preference.as_ref().and_then(|saved| ready.and_then(|entries| {
        let usable = |path: &PathBuf, probe: &Probe| !f.app.local.incomplete_scans.contains(path)
            && preflight_space_if_observed(probe, estimated_bytes);
        match saved {
            Some(saved) => saved_root_index(saved, entries, usable),
            None => automatic_root_index(entries, usable),
        }
    }));
    let candidate = preference_index.and_then(|i| ready.and_then(|rows| rows.get(i)))
        .and_then(|(path, probe)| probe.as_ref().ok().map(|(identity, _)| (path.clone(), identity.clone())));
    // Initial focus alone follows a cold lookup. Pin the observed root identity
    // for this visit; a later batch must never guide focus to a replacement.
    let root_focus_key = Id::unique(("bp-install-default-root-focus", ui.ctx().viewport_id()));
    let mut root_focus = ui.ctx().data(|data| data.get_temp::<DefaultRootFocus>(root_focus_key))
        .filter(|focus| focus.visit == visit).unwrap_or(DefaultRootFocus { visit, settled: false, root: None });
    let mut initial = false;
    if retained_pass && !root_focus.settled && owner_view && signed_in {
        if had_choice || bp.focus.moved || bp.focus.by_pointer
            || bp.focus.current.is_some_and(|id| id != refresh) {
            root_focus.settled = true;
        } else if ready.is_some() && preference.is_some() && active {
            root_focus.root = candidate.clone();
            root_focus.settled = true;
            initial = true;
        }
    }
    let preferred_root = if same_preferred_volume(root_focus.root.as_ref(), candidate.as_ref()) {
        candidate.as_ref().map(|(path, _)| Id::unique(("bp-install-lib", owner, id, first, path.as_path())))
    } else {
        // Once absent, even a returning identity needs a deliberate focus
        // gesture, not revival of an earlier automatic preference.
        if retained_pass && root_focus.settled && ready.is_some() && preference.is_some() {
            root_focus.root = None;
        }
        None
    };
    if retained_pass && owner_view && signed_in {
        if initial && let Some(key) = preferred_root { bp.focus.current = Some(key); }
        ui.ctx().data_mut(|data| data.insert_temp(root_focus_key, root_focus));
    }
    let mut targets = Targets::default();
    let mut changed = false;
    let mut details = Details::default();
    let mut steam_detail = None;
    let mut presented_now = None;
    let mut current_presentation = None;
    let mut revealed_now = Vec::new();
    let readable_key = seen_key.with("readable-lines");
    let old_readable = ui.ctx().data(|data| data.get_temp::<InstallReadableProof>(readable_key));
    let mut readable_now = None;
    let caller_scale = if steam_skin {
        super::super::screens::steam_views_scale(bp, ui, f)
    } else {
        s
    };
    // The compact host owns one scroll viewport for the entire dialog. Never
    // subtract a fixed footer or create a second scroll owner inside it.
    let location_budget = if steam_skin && !outer_scroll {
        steam_install_location_budget(f.view.bottom(), *y, caller_scale)
    } else {
        f32::INFINITY
    };
    let list_budget = (location_budget - steam_summary_h - steam_row_gap * 2.0).max(0.0);
    let mut recovery = false;
    if let Some(entries) = ready {
        // Keep the path as the user's intent, never the pre-unplug approval.
        // Even the same card returning at the same path must be picked again.
        let listed = unique_install_root(entries, chosen);
        let missing = had_choice && !entries.iter().any(|(path,_)|path==chosen);
        let missing_probe = Err(StorageError::Unavailable);
        let ambiguous_probe = Err(StorageError::IdentityUnknown);
        let mut counts = std::collections::HashMap::<PathBuf, usize>::new();
        for (path, _) in entries {
            *counts.entry(path.clone()).or_default() += 1;
        }
        let mut rendered = std::collections::HashSet::<PathBuf>::new();
        let unique_entries: Vec<_> = entries.iter()
            .filter(|(path, _)| rendered.insert(path.to_path_buf())).collect();
        let entry_rows = || {
            unique_entries.iter().map(|(path,probe)|(path.as_path(),
                    if counts[path.as_path()]==1{probe}else{&ambiguous_probe},false))
                .chain(missing.then_some((chosen,&missing_probe,true)))
        };
        let number_key = Id::unique(("install-ordinals", ui.ctx().viewport_id()));
        let retain_numbers = owner_view && retained_pass && ui.is_visible();
        let numbers = ui.ctx().data_mut(|data| {
            let mut ordinals = data.get_temp::<(InstallVisit, InstallOrdinals)>(number_key)
                .filter(|(old_visit, _)| *old_visit == visit).map(|(_, values)| values)
                .unwrap_or_default();
            let numbers: Vec<_> = entry_rows().map(|(path, _, _)| ordinals.number(path)).collect();
            if retain_numbers {
                data.insert_temp(number_key, (visit, ordinals));
            }
            numbers
        });
        if let Some((_, path, ..)) = bp.install.as_mut() && path.as_path() == chosen {
            let storage_usable = listed.is_some_and(|(path, probe)|
                !f.app.local.incomplete_scans.contains(path)
                && preflight_space_if_observed(probe, estimated_bytes));
            withdraw_unavailable_approval(picker, path, listed.map(|(_, probe)| probe), storage_usable);
        }
        if steam_skin && input_active && !shown && focus_transition.is_none()
            && !bp.focus.moved && !bp.focus.by_pointer
            && bp.focus.current == Some(refresh)
            && let Some((path, probe)) = listed
            && picker.marks_selected(chosen, path, probe)
        {
            // The next result owns a fresh row ID. Restore the same approved
            // volume, not its old list rank or a replacement at the same path.
            bp.focus.current = Some(Id::unique(("bp-install-lib", owner, id, first, path)));
        }
        let recovery_needed = !entries.iter().any(|(path, probe)| {
            counts[path.as_path()]==1 && !f.app.local.incomplete_scans.contains(path)
                && probe.as_ref().is_ok_and(|(_, space)| preflight_space(*space, estimated_bytes).is_ok())
        });
        if retained_pass && !recovery_needed {
            // If storage recovered, the old Recovery action is no longer
            // present. Never redirect its ticket to a different row.
            bp.install_storage_return=None;
        }
        let list_height = if steam_skin {
            let count = counts.len().max(1) + usize::from(missing);
            let recover_h = if recovery_needed { (58.0 * s).max(44.0) + 14.0 * s } else { 0.0 };
            let mut scroll_details = false;
            let extra: f32 = entry_rows().zip(&numbers).map(|((path, probe, _), &number)| {
                let (usable, mut status, _) = install_display_status(
                    f.app.local.incomplete_scans.iter().any(|item| item.as_path() == path), probe, estimated_bytes,
                    path == chosen, picker.marks_selected(chosen, path, probe));
                if usable && estimate.bytes().total.is_none() { status = format!("{} · {status}", t!("Unknown")); }
                let stack = install_status_stack(ui.painter(), width, ms, &status);
                let height = install_status_row_height(steam_row_h, ms, stack.as_deref());
                let title = install_target_title(path, &f.app.local.steam_root, probe, number);
                let text_w = install_compact_title_width(ui.painter(), width, ms, &status, stack.is_some());
                scroll_details |= !install_stack_in_row(height, list_budget, outer_scroll)
                    || paint::text_width(ui.painter(), &title, w::font_medium(16.0 * ms)) > text_w;
                height - steam_row_h
            }).sum();
            if scroll_details {
                list_budget
            } else {
                (count as f32 * (steam_row_h + steam_row_gap) + recover_h + extra).min(list_budget)
            }
        } else {
            0.0
        };
        let mut draw_rows = |ui: &mut Ui, y: &mut f32, row_width: f32| {
            let clip = ui.clip_rect().intersect(f.view).intersect(ui.ctx().content_rect());
            for ((path, probe, missing), &number) in entry_rows().zip(&numbers) {
                // A release can arrive several frames after a card swap.
                let key = if missing { refresh.with(("missing", path)) }
                    else { Id::unique(("bp-install-lib", owner, id, first, path)) };
                let incomplete = !missing && f.app.local.incomplete_scans.iter()
                    .any(|item| item.as_path() == path);
                let matches = picker.marks_selected(chosen, path, probe);
                let (usable, mut status, awaiting_reselect) = install_display_status(
                    incomplete, probe, estimated_bytes, path == chosen, matches);
                if usable && estimate.bytes().total.is_none() { status = format!("{} · {status}", t!("Unknown")); }
                let is_chosen = matches || (path == chosen && !usable);
                // A replacement at the same path must not inherit preferred focus.
                if !missing { targets.add(key, usable, is_chosen); }
                let selected = usable && matches;
                let title = install_target_title(path, &f.app.local.steam_root, probe, number);
                let media = if !missing && path == f.app.local.steam_root.as_path() {
                    main_media.and_then(library_storage_breakdown)
                } else {
                    None
                };
                let mut stack = if steam_skin { install_status_stack(ui.painter(), row_width, ms, &status) } else { None };
                let status_spills = steam_skin && !install_stack_in_row(
                    install_status_row_height(steam_row_h, ms, stack.as_deref()), list_budget, outer_scroll);
                if status_spills { stack = None; }
                let title_font = w::font_medium(16.0 * ms);
                let title_w = install_compact_title_width(ui.painter(), row_width, ms, &status, stack.is_some());
                let status_clips = stack.as_ref().is_some_and(|lines| lines.elided
                    || lines.size().x > title_w || lines.mesh_bounds.right() > title_w);
                let long = steam_skin && (status_spills || status_clips
                    || paint::text_width(ui.painter(), &title, title_font.clone()) > title_w);
                let presentation = install_readable_presentation(
                    key, &title, &status, row_width, ms, if steam_skin { ui.ctx().pixels_per_point() } else { 1.0 }, &estimate, long);
                if selected { current_presentation = Some(presentation); }
                let mut want_read_line = restore_read_line.as_ref()
                    .filter(|(root, _)| !missing && root.as_path() == path)
                    .map(|(_, line)| *line);
                if want_read_line.is_none()
                    && let Some(old) = focus_proof.as_ref()
                    && !missing && !old.waiting && old.root.as_path() == path
                    && let Some(line) = old.read_line
                    && bp.focus.current == Some(old.key)
                    && (!long || presentation.with(("read-line", line)) != old.key)
                {
                    want_read_line = Some(line);
                }
                if want_read_line.is_some() && !long {
                    bp.focus.current = Some(key);
                    bp.focus.by_pointer = false;
                    bp.focus.take_press();
                    bp.focus.moved = true;
                    focus_transition = Some(key);
                    want_read_line = None;
                    ui.ctx().request_repaint();
                }

                let row_h = if steam_skin { install_status_row_height(steam_row_h, ms, stack.as_deref()) } else { (62.0 * s).max(44.0) };
                let row_gap = if steam_skin { steam_row_gap } else { (14.0 * s).max(8.0) };
                let row_rect = Rect::from_min_size(pos2(left, *y), vec2(row_width, row_h));
                let visible = !steam_skin || install_row_fully_visible(row_rect, clip);
                let mut target = InstallTargetRow { key, rect: row_rect, clip, usable, contact: None };
                let row_nav_active = !missing && input_active && !ui.ctx().will_discard() && ui.is_visible();
                let eligible = row_nav_active && shown && !changed && !bp.focus.moved;
                let (continuous, released) = target.begin_contact(ui, &mut bp.focus, &previously_revealed, eligible);
                let hit = if steam_skin && !row_rect.intersect(clip).is_positive() {
                    // Keep controller navigation through offscreen rows without
                    // shaping long labels until those rows actually scroll in.
                    bp.focus.item(ui, key, row_rect, clip, Place::Page)
                } else if let Some(galley) = stack {
                    let fit = install_title_for_width(ui.painter(), &title, title_font, title_w);
                    paint_install_stack(ui, bp, key, row_rect, clip,
                        if selected { icons::CHECK } else { icons::DRIVES }, &fit, &status,
                        selected, ms, galley)
                } else if steam_skin {
                    let fit = install_title_for_width(ui.painter(), &title, title_font, title_w);
                    super::super::steam_ui::modals::zoo::zoo_action_row(
                        ui,
                        &mut bp.focus,
                        key,
                        row_rect,
                        clip,
                        Some(if selected { icons::CHECK } else { icons::DRIVES }),
                        &fit,
                        &status,
                        selected,
                        false,
                        ms,
                    )
                } else {
                    super::steam_or_aurora_row(bp, ui, f, key, Rect::from_min_size(pos2(left, *y), vec2(width, row_h)),
                        if selected { icons::CHECK } else { icons::DRIVES }, &title, &status, selected, false)
                };
                if visible && !missing {
                    record_install_location_qa(&hit, key, path, &f.app.local.steam_root, number - 1);
                }
                if steam_skin && !visible && hit.focused && !bp.focus.by_pointer
                    && (bp.focus.last_dir.is_some() || !shown || hit.activated
                        || focus_transition == Some(key))
                {
                    ui.scroll_to_rect(row_rect, None);
                }
                details.observe(&title, &status, media, usable && !awaiting_reselect,
                    path == chosen, hit.focused && visible);
                // Give navigation focus even while revealing a row, but only a
                // retained, fully drawn target can receive a new selection. An
                // ID is deliberately stable within a probe batch, so require
                // the actual preceding geometry and the original pointer down.
                let fully_revealed = target.fully_revealed(&hit);
                let row_nav_active = row_nav_active && !ui.ctx().will_discard() && ui.is_visible();
                let target_active = row_nav_active && fully_revealed;
                // Capture the real controller-focused row (including a partially
                // clipped row still scrolling in) for navigation recovery only.
                // Hover or a missing/ambiguous probe cannot become a return
                // target, and selection still requires `target_active`.
                if row_nav_active && hit.focused && !bp.focus.by_pointer
                    && let Ok((volume,_))=probe
                {
                    painted_focus=Some(InstallRowFocus {
                        visit,frame,batch:Arc::downgrade(&rows),key,row_key:key,
                        root:path.to_owned(),volume:volume.clone(),read_line:None,waiting:false,
                    });
                }
                let can_select = target_active && continuous && !bp.focus.moved;
                if target_active && !changed {
                    revealed_now.push(target);
                }
                if InstallTargetRow::accepts(&hit, can_select, released)
                    && let Some(choice) = bp.install.as_mut().filter(|choice| choice.0 == id)
                {
                    // Retain the user's destination even on a refused pick, but
                    // never give a stale or unaffordable disk an approval token.
                    if usable {
                        picker.select(&mut choice.1, path, probe);
                    } else {
                        picker.select(&mut choice.1, path, &Err(StorageError::ConfirmationRequired));
                    }
                    if !usable {
                        f.actions.push(extensions::Action::Toast(status.clone()));
                    }
                    changed = true;
                }
                // A visible compact row only counts if it actually showed
                // the full path AND status, not a middle ellipsis.
                let mut reviewed = selected && !long && install_row_fully_visible(row_rect, clip);
                *y += row_h + row_gap;
                if long {
                    let (lines, unelided, focused_line) = draw_install_readable(
                        ui, bp, presentation, left, y, row_width, clip,
                        &title, &status, usable && !awaiting_reselect, ms, want_read_line,
                    );
                    if let Some(line_idx) = focused_line {
                        let line_key = presentation.with(("read-line", line_idx));
                        if want_read_line.is_some() {
                            focus_transition = Some(line_key);
                            ui.ctx().request_repaint();
                        }
                        if row_nav_active && !bp.focus.by_pointer
                            && let Ok((volume, _)) = probe
                        {
                            painted_focus = Some(InstallRowFocus {
                                visit, frame, batch: Arc::downgrade(&rows), key: line_key,
                                row_key: key, root: path.to_owned(), volume: volume.clone(),
                                read_line: Some(line_idx), waiting: false,
                            });
                        }
                    } else if want_read_line.is_some() {
                        bp.focus.current = Some(key);
                        focus_transition = Some(key);
                        ui.ctx().request_repaint();
                    }
                    *y += row_gap;
                    if selected && unelided && input_active && !changed
                        && ui.is_visible() && !ui.ctx().will_discard()
                    {
                        let proof = InstallReadableProof::observe(
                            old_readable.as_ref(), presentation, &rows, frame, &lines, clip,
                        );
                        reviewed = proof.complete();
                        readable_now = Some(proof);
                    }
                }
                if reviewed && !changed {
                    presented_now = Some(presentation);
                }
            }
            if entries.is_empty() {
                if steam_skin {
                    super::super::steam_ui::modals::zoo::paint_zoo_section_heading(
                        ui.painter(), left, y, row_width, t!("No library folders found"), false, ms,
                    );
                } else {
                    heading(ui, f, y, t!("No library folders found"));
                }
            }
            if steam_skin && recovery_needed && recovery_input && shown && !changed {
                let compact_s = if outer_scroll { s.min(f.view.height() / 58.0) } else { s };
                let rect = Rect::from_min_size(pos2(left, *y), vec2(row_width, (58.0 * compact_s).max(44.0)));
                let key = Id::unique(("install-recovery-storage", owner, id, review.0, review.1));
                if bp.focus.current == Some(key) && !bp.focus.by_pointer && !install_row_fully_visible(rect, clip)
                    && bp.focus.last_dir.is_some()
                {
                    ui.scroll_to_rect(rect, None);
                }
                let original_s = f.s;
                f.s = compact_s;
                recovery = super::progress::install_storage_row(bp, ui, f, id, y, row_width);
                f.s = original_s;
            }
        };
        if steam_skin && !outer_scroll && list_height > 0.0 {
            let list_rect = Rect::from_min_size(pos2(left, *y), vec2(width, list_height));
            install_location_list(ui, list_rect, ("bp-install-locations", owner, id, review.0, review.1), &mut draw_rows);
            *y = list_rect.bottom() + steam_row_gap;
        } else if !steam_skin || outer_scroll {
            let row_width = if steam_skin { width.min(ui.available_width()).max(1.0) } else { width };
            draw_rows(ui, y, row_width);
        }
        drop(draw_rows);
        if restore_read_line.is_some() && painted_focus.is_none() {
            bp.focus.current = Some(refresh);
            focus_transition = Some(refresh);
            focus_proof = None;
        }
        if recovery {
            bp.install_plan_cache = None;
            return Location::Settings;
        }
        let resolved_detail = details.resolve(true);
        if steam_skin {
            steam_detail = resolved_detail;
        } else if let Some(detail) = resolved_detail {
            *y = paint::wrapped(ui.painter(), pos2(left, *y), &detail.title, w::font(18.0 * s),
                c_dim, width, usize::MAX).bottom() + 4.0 * s;
            if let Some(note) = status_detail(detail.usable, &detail.status) {
                *y = paint::wrapped(ui.painter(), pos2(left, *y), &note, w::font(18.0 * s),
                    c_dim, width, usize::MAX).bottom() + 6.0 * s;
            }
            if let Some(media) = detail.media {
                *y = paint::wrapped(ui.painter(), pos2(left, *y), &media, w::font(17.0 * s),
                    c_dim, width, usize::MAX).bottom() + 10.0 * s;
            } else {
                *y += 8.0 * s;
            }
        }
        if !steam_skin && targets.usable.is_none() && recovery_input && shown && !changed
            && super::progress::install_storage_row(bp, ui, f, id, y, width)
        {
            bp.install_plan_cache = None;
            return Location::Settings;
        }
    } else if !steam_skin {
        *y = paint::wrapped(ui.painter(), pos2(left, *y), if waiting_for_worker { t!("Busy") } else { t!("Checking storage…") }, w::font(18.0 * s),
            c_dim, width, usize::MAX).bottom() + 14.0 * s;
    }
    let summary_visible = !steam_skin || location_budget >= steam_summary_h + steam_row_gap;
    if !summary_visible {
        // A very short card cannot present this action without overlapping the
        // outer dialog footer. Keep Cancel, never approve from clipped content.
        return Location::Review;
    }
    let recheck_label = if waiting_for_worker || ready.is_some() && !recheck_allowed {
        t!("Busy")
    } else { t!("Recheck storage") };
    let recheck = if steam_skin {
        // Compact centered `D01` space summary bar with inline right-aligned Recheck action
        // (avoids pushing `Desktop shortcut` + `Install`/`Cancel` out of the 560 CSS px modal).
        use super::super::steam_skin::SpPalette;
        use super::super::steam_ui::modals::zoo;

        let clip = ui.clip_rect().intersect(f.view);
        let summary_rect = Rect::from_min_size(pos2(left, *y), vec2(width, steam_summary_h));
        let p = ui.painter().with_clip_rect(clip);
        zoo::paint_field_card(&p, summary_rect, false, ms);

        let pad_x = (12.0 * ms).min(width * 0.04);
        let btn_h = (36.0 * ms).max(paint::MIN_HIT_TARGET_PX.min(steam_summary_h));
        let btn_w = install_recheck_button_width(&p, recheck_label, width, pad_x, ms);
        let btn_rect = Rect::from_min_size(
            pos2(summary_rect.right() - pad_x - btn_w, summary_rect.center().y - btn_h * 0.5),
            vec2(btn_w, btn_h),
        );
        let text_w = (btn_rect.left() - summary_rect.left() - pad_x * 2.0).max(1.0);
        if let Some(detail) = steam_detail {
            let top_font = w::font_semibold(14.0 * ms);
            let top_line = install_title_for_width(&p, &detail.title, top_font.clone(), text_w);
            let bottom_line = status_detail(detail.usable, &detail.status).unwrap_or_default();
            let text_rect = Rect::from_min_max(
                pos2(summary_rect.left() + pad_x, summary_rect.top()),
                pos2(summary_rect.left() + pad_x + text_w, summary_rect.bottom()),
            ).intersect(clip);
            let title_at = pos2(summary_rect.left() + pad_x,
                summary_rect.top() + steam_summary_h * 0.23);
            let status_at = pos2(summary_rect.left() + pad_x,
                summary_rect.top() + steam_summary_h * if detail.media.is_some() { 0.52 } else { 0.70 });
            let status_font = w::font(13.0 * ms);
            // A genuinely complete selected summary can also witness the
            // new sample at the footer, but never clipped or elided ink.
            if detail.chosen && detail.usable && !bottom_line.is_empty()
                && top_line == detail.title && install_row_fully_visible(summary_rect, clip)
                && install_summary_lines_fit(&p, text_rect, (&top_line, top_font.clone(), title_at),
                    (&bottom_line, status_font.clone(), status_at))
            {
                presented_now = current_presentation;
            }
            // The summary is compact chrome, not the only means of reading
            // a path. The full in-list continuation is reachable without hover.
            let p = p.with_clip_rect(text_rect);
            let status_ink = if detail.usable { SpPalette::BLUE_8 } else { SpPalette::AMBER };
            paint::line(
                &p,
                title_at,
                Align2::LEFT_CENTER,
                &top_line,
                top_font,
                SpPalette::HIGH_EMPHASIS,
                text_w,
            );
            if !bottom_line.is_empty() {
                paint::line(
                    &p,
                    status_at,
                    Align2::LEFT_CENTER,
                    &bottom_line,
                    status_font,
                    status_ink,
                    text_w,
                );
            }
            if let Some(media) = detail.media {
                paint::line(
                    &p,
                    pos2(summary_rect.left() + pad_x, summary_rect.top() + steam_summary_h * 0.82),
                    Align2::LEFT_CENTER,
                    &media,
                    w::font(12.0 * ms),
                    SpPalette::GREYNEUTRAL_11,
                    text_w,
                );
            }
        } else {
            let empty_msg = if waiting_for_worker { t!("Busy") } else { install_summary_empty_message(
                probe_age.expired && probe_age.batch.ptr_eq(&Arc::downgrade(&rows)),
                ready.map(Vec::len),
            ) };
            paint::line(
                &p,
                pos2(summary_rect.left() + pad_x, summary_rect.center().y),
                Align2::LEFT_CENTER,
                empty_msg,
                w::font(14.0 * ms),
                SpPalette::GREYNEUTRAL_11,
                text_w,
            );
        }
        let hit = zoo::zoo_focus_button(
            ui, &mut bp.focus, refresh, btn_rect, clip,
            Some(icons::DRIVES), recheck_label,
            zoo::ZooButtonState::Idle, false, local_recovery && recheck_allowed, ms,
        );
        *y = summary_rect.bottom() + steam_row_gap;
        (hit, install_row_fully_visible(btn_rect, clip))
    } else {
        let hit = button(bp, ui, f, refresh, pos2(left, *y), 0.0, Some(icons::DRIVES),
            recheck_label, if local_recovery && recheck_allowed { Kind::Secondary } else { Kind::Muted }, None).1;
        *y += 84.0 * s;
        (hit, true)
    };
    if recovery_input && shown && recheck.1 && !changed && !bp.focus.moved && recheck.0.activated
        && recheck_allowed
        && bp.install.as_ref().is_some_and(|choice| choice.0 == id)
    {
        refresh_install_probe(bp, ui, f, id, picker, true);
        changed = !Arc::ptr_eq(&rows, &picker.rows);
        // Explicitly focused Recheck outranks an older automatic return.
        focus_proof=None;
        painted_focus=None;
        if changed && online {
            // This explicit new cell, not the expired receipt, is the
            // post-reconnect read. It still needs real capacity and selection.
            ui.ctx().data_mut(|data| data.insert_temp(connection_key, InstallConnection::new(visit)));
        }
    }
    bp.preferred = Some(if let Some(target)=focus_transition { target } else if had_choice {
        targets.preferred(had_choice, refresh)
    } else {
        // A cold/failed read or a saved root that is no longer available must
        // not silently focus another drive. This is not install approval.
        preferred_root.unwrap_or(refresh)
    });
    if !steam_skin && active && !shown && focus_transition.is_none()
        && !bp.focus.moved && !bp.focus.by_pointer && bp.focus.current == Some(refresh)
    {
        bp.focus.current = None;
    }
    if changed || (!shown && active && ready.is_some()) {
        ui.ctx().request_repaint();
    }
    let input_active = input_active && !ui.ctx().will_discard();
    if retained_pass {
        let proof=painted_focus.filter(|v|bp.focus.current==Some(v.key)).or_else(||
            focus_proof.filter(|v|bp.focus.current==Some(if v.waiting{refresh}else{v.key})));
        ui.ctx().data_mut(|data| {
            if let Some(proof)=proof.filter(|_| input_active) {data.insert_temp(focus_key,proof);}
            else{data.remove::<InstallRowFocus<local::odin_storage::LibraryId>>(focus_key);}
        });
    }
    if input_active {
        ui.ctx().data_mut(|data| {
            if let Some(proof) = readable_now.filter(|_| !changed) {
                data.insert_temp(readable_key, proof);
            } else {
                data.remove::<InstallReadableProof>(readable_key);
            }
            if let Some(mut seen) = data.get_temp::<Seen>(seen_key)
                && seen.owner == owner && seen.app == id && seen.review == review
                && seen.estimate == estimate && seen.frame == frame
                && seen.batch.ptr_eq(&Arc::downgrade(&rows))
            {
                if changed {
                    seen.presented = None;
                } else {
                    if steam_skin {
                        seen.finish_steam_presentation(previously_presented, current_presentation, presented_now);
                    } else if let Some(presented) = presented_now {
                        seen.presented = Some(presented);
                    }
                    seen.target_rows = revealed_now.into();
                }
                data.insert_temp(seen_key, seen);
            }
        });
        if presented_now.is_some() && previously_presented != presented_now {
            ui.ctx().request_repaint();
        }
    }
    let Some((app, path, shortcut, platform)) = &bp.install else { return Location::Review };
    let reviewed = reviewed_footer_target(current_presentation, previously_presented, outer_scroll, recheck.1);
    confirmation(reviewed, input_active && shown && !changed
        && selected_readout.ready && *app == id && path == chosen, *shortcut, platform)
}

type CopyRows = Vec<(PathBuf,PathBuf)>;
fn copy_rows(f:&Frame,id:AppId)->CopyRows {
    f.app.local.installations.iter().filter(|g|g.app_id==id)
        .map(|g|(g.library.clone(),g.install_dir.clone())).collect()
}
enum Retirement {
    Loading(std::sync::mpsc::Receiver<Result<local::manage::ReviewedRetirement,String>>),
    Ready(local::manage::ReviewedRetirement),
    Running(std::sync::mpsc::Receiver<Result<PathBuf,String>>),
    Checking(PathBuf, RetirementScan),
    Verifying(PathBuf, u64, Instant, std::sync::mpsc::Receiver<Result<local::odin_storage::UninstallResidue,local::odin_storage::StorageError>>),
    ReadbackUnavailable(PathBuf), UnknownReceipt(Option<RetirementScan>),
    Failed(String), Complete(PathBuf,u64),
}

#[derive(Clone, Copy)]
struct RetirementScan { baseline: u64, since: Instant }
impl RetirementScan {
    fn observed(self, revision: u64) -> bool { revision != self.baseline }
    fn expired(self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= Duration::from_secs(20)
    }
}

fn retirement_owner_matches(owner:model::SteamId,epoch:u64,current:model::SteamId,current_epoch:u64,logged_in:bool)->bool {
    logged_in && owner!=0 && epoch!=0 && owner==current && epoch==current_epoch
}

fn retirement_readback_matches(panel_revision:u64, current_revision:u64, complete:bool,
    selected:(&Path,&Path), before:&CopyRows, after:&CopyRows, manifest:bool, directory:bool)->bool {
    panel_revision==current_revision &&
        local::storage_ops::selected_copy_reconciled(complete,selected,before,after,manifest,directory)
}

type RetirementJournal = Arc<std::sync::Mutex<Vec<RetirePanel>>>;

fn retirement_journal(ctx: &egui::Context) -> RetirementJournal {
    let key = Id::new(("retirement-readback-journal", ctx.viewport_id()));
    ctx.data_mut(|d| d.get_temp_mut_or_default::<RetirementJournal>(key).clone())
}

pub(super) struct RetirePanel {
    owner:model::SteamId, epoch:u64, visit:(u64,u64), game:model::InstalledGame,
    volume:local::odin_storage::LibraryId, before:CopyRows,
    before_volumes:Vec<(PathBuf,local::odin_storage::LibraryId)>, state:Retirement, fresh:bool,
    dispatched: bool,
    hidden_visit: Option<(u64,u64)>,
    disclosure: RetirementDisclosure,
}
impl RetirePanel {
    pub(super) fn committed(&self)->bool { self.dispatched }
    fn terminal(&self) -> bool {
        matches!(self.state, Retirement::Complete(..) | Retirement::Failed(_))
    }
    fn same_owner(&self, f: &Frame) -> bool {
        retirement_owner_matches(self.owner,self.epoch,f.app.state.steam_id,f.app.state.launch_epoch,
            !f.app.demo && !f.app.exiting && f.app.state.phase==client::state::Phase::LoggedIn)
    }
    fn exact_volumes(&self, f:&Frame) -> bool {
        local::odin_storage::scanned_library(&self.game.library).as_ref() == Ok(&self.volume)
            && self.before_volumes.iter().all(|(lib,v)| f.app.local.libraries.contains(lib)
                && local::odin_storage::scanned_library(lib).as_ref() == Ok(v))
    }
    fn request_readback(&mut self, f: &mut Frame) {
        if let Retirement::ReadbackUnavailable(path) = &self.state {
            self.state = Retirement::Checking(path.clone(), RetirementScan { baseline:f.app.local_rev, since:Instant::now() });
            self.fresh=true;
            f.actions.push(extensions::Action::ReloadLocal);
        }
    }
    fn poll_committed(&mut self, f:&mut Frame, ctx:&egui::Context) {
        use std::sync::mpsc::TryRecvError;
        if !self.dispatched || !self.same_owner(f) { return; }
        let id = self.game.app_id;
        let now = Instant::now();
        let revision = f.app.local_rev;
        let mut next = None;
        match &self.state {
            Retirement::Running(rx) => match rx.try_recv() {
                Ok(Ok(path)) => {
                    f.actions.push(extensions::Action::ReloadLocal);
                    next = Some(Retirement::Checking(path, RetirementScan { baseline:revision, since:now }));
                }
                Ok(Err(e)) => {
                    f.actions.push(extensions::Action::ReloadLocal);
                    next = Some(Retirement::Failed(retirement_error(&e)));
                }
                Err(TryRecvError::Disconnected) => {
                    f.actions.push(extensions::Action::ReloadLocal);
                    next = Some(Retirement::UnknownReceipt(Some(RetirementScan { baseline:revision,since:now })));
                }
                Err(TryRecvError::Empty) => {}
            },
            Retirement::Checking(path, scan) => {
                let rows = copy_rows(f,id);
                if scan.observed(revision) && local::storage_ops::selected_copy_reconciled(
                    f.app.local.incomplete_scans.is_empty() && self.exact_volumes(f),
                    (&self.game.library,&self.game.install_dir), &self.before, &rows, false, false)
                {
                    let (tx,rx) = std::sync::mpsc::channel();
                    let (v,dir,repaint) = (self.volume.clone(),self.game.install_dir.clone(),ctx.clone());
                    if std::thread::Builder::new().name("aurora-retirement-readback".into()).spawn(move||{
                        let _=tx.send(local::odin_storage::uninstall_residue_selected(&v,id,&dir));
                        repaint.request_repaint_of(egui::ViewportId::ROOT);
                    }).is_ok() {
                        next=Some(Retirement::Verifying(path.clone(),revision,now,rx));
                    } else { next=Some(Retirement::ReadbackUnavailable(path.clone())); }
                } else if scan.expired(now) { next=Some(Retirement::ReadbackUnavailable(path.clone())); }
            },
            Retirement::Verifying(path, checked_rev, since, rx) => match rx.try_recv() {
                Ok(Ok(left)) if retirement_readback_matches(*checked_rev,revision,
                    f.app.local.incomplete_scans.is_empty() && self.exact_volumes(f),
                    (&self.game.library,&self.game.install_dir), &self.before, &copy_rows(f,id),
                    left.manifest,left.install_dir) => next=Some(Retirement::Complete(path.clone(),revision)),
                Err(TryRecvError::Empty) if now.saturating_duration_since(*since)<Duration::from_secs(20) => {},
                _ => next=Some(Retirement::ReadbackUnavailable(path.clone())),
            },
            Retirement::UnknownReceipt(Some(scan)) if scan.observed(revision) || scan.expired(now) =>
                next=Some(Retirement::UnknownReceipt(None)),
            Retirement::Complete(path, verified_rev) if *verified_rev!=revision
                || !f.app.local.incomplete_scans.is_empty() || !self.exact_volumes(f) => {
                if *verified_rev!=revision && local::storage_ops::selected_copy_reconciled(
                    f.app.local.incomplete_scans.is_empty() && self.exact_volumes(f),
                    (&self.game.library,&self.game.install_dir),&self.before,&copy_rows(f,id),false,false)
                {
                    // A new real inventory sample needs a new residue
                    // witness, not an automatic destructive dispatch.
                    next=Some(Retirement::Checking(path.clone(),RetirementScan { baseline:*verified_rev,since:now }));
                } else {next=Some(Retirement::ReadbackUnavailable(path.clone()));}
            },
            _ => {}
        }
        if let Some(next)=next { self.state=next;self.fresh=true;ctx.request_repaint(); }
        if matches!(self.state, Retirement::Running(_) | Retirement::Checking(..) | Retirement::Verifying(..) | Retirement::UnknownReceipt(Some(_))) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
    pub(super) fn open(bp:&BigPicture,f:&Frame,id:AppId,opened:Option<(model::InstalledGame,Option<local::odin_storage::LibraryId>)>,
        ctx:&egui::Context)->Option<Self>{
        let (game,volume)=opened?; let volume=volume?;
        if f.app.demo || f.app.exiting || f.app.state.phase!=client::state::Phase::LoggedIn || f.app.state.steam_id==0
            || f.app.state.launch_epoch==0 || !f.app.local.incomplete_scans.is_empty()
            || is_soundtrack_app(&f.app.state,&f.app.local,id) || !f.app.local.libraries.contains(&game.library)
            || volume.check_launch(&game.install_dir).is_err()
            || !local::odin_verify::manual_targets(id,&f.app.local.installations).any(|g|integrity_selected_copy_matches(g,&game))
            || bp.manage.native_review.as_ref().is_some_and(|r|r.owner!=f.app.state.steam_id || r.volume.as_ref()!=Some(&volume)
                ||r.install_dir!=game.install_dir ||r.library!=game.library) {return None;}
        let before=copy_rows(f,id);
        let before_volumes=before.iter().map(|(root,_)|Some((root.clone(),local::odin_storage::scanned_library(root).ok()?)))
            .collect::<Option<Vec<_>>>()?;
        let (tx,rx)=std::sync::mpsc::channel();let (g,v,repaint)=(game.clone(),volume.clone(),ctx.clone());
        std::thread::Builder::new().name("aurora-review-retirement".into()).spawn(move||{
            let _=tx.send(local::manage::review_retirement(&g,&v));repaint.request_repaint_of(egui::ViewportId::ROOT);
        }).ok()?;
        Some(Self{owner:f.app.state.steam_id,epoch:f.app.state.launch_epoch,
            visit:(bp.page_focus_epoch,bp.page_since.to_bits()),game,volume,before,before_volumes,
            state:Retirement::Loading(rx),fresh:true,dispatched:false,hidden_visit:None,
            disclosure:RetirementDisclosure::default()})
    }
}
fn stash_retirement(ctx:&egui::Context, panel:RetirePanel) {
    if !panel.dispatched { return; }
    let journal=retirement_journal(ctx);
    if let Ok(mut rows)=journal.lock() {
        rows.push(panel);
    };
}

// Postcommit receiver and exact original copy are independent of ManageState:
// slot reselection after a successful unregister can reset the whole view.
pub(super) fn resume_retirement(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,id:AppId) -> bool {
    let journal=retirement_journal(ui.ctx());
    let Ok(mut rows)=journal.lock() else { return true; };
    rows.retain(|p| p.same_owner(f));
    let visit=(bp.page_focus_epoch,bp.page_since.to_bits());
    let hide=bp.manage.retire_hide.take();
    for p in rows.iter_mut() {
        if let Some((_,hidden))=hide.filter(|(app,_)| *app==p.game.app_id) {
            p.hidden_visit=Some(hidden);
        }
        p.poll_committed(f,ui.ctx());
    }
    // Never substitute another selected copy's identity. The result card
    // identifies the original copy itself, even when the scanner removed it.
    let has_receipt=rows.iter().any(|p|p.game.app_id==id);
    let selected = rows.iter().position(|p| p.game.app_id==id
        && (p.hidden_visit!=Some(visit) || bp.manage.confirm_uninstall));
    if let Some(index)=selected {
        let mut panel=rows.remove(index);
        if panel.visit!=visit || panel.hidden_visit==Some(visit) {
            panel.fresh=true;panel.visit=visit;panel.hidden_visit=None;
            panel.disclosure=RetirementDisclosure::default();
        }
        bp.manage.retire=Some(panel);
        bp.manage.retire_visible=Some((id,visit));
        bp.manage.confirm_uninstall=true;
    }
    has_receipt
}

pub(super) fn preserve_retirement_view(bp:&mut BigPicture,ctx:&egui::Context) {
    if let Some(panel)=bp.manage.retire.take() {
        if panel.dispatched { stash_retirement(ctx,panel); }
        else { bp.manage.retire=Some(panel); }
    }
}

// Legacy properties hides Uninstall for a non-primary copy. Render this scoped
// review inside the `Installed Files` panel (never shifting `draw_properties` top).
#[derive(Clone, PartialEq)]
struct SecondaryRetirementTarget {
    copy: IntegrityCopy,
    visit: (u64, u64),
    inventory: u64,
    rect: Rect,
    clip: Rect,
}

#[derive(Clone)]
struct SecondaryRetirementShown {
    frame: u64,
    target: SecondaryRetirementTarget,
    focused: bool,
    down: Option<super::super::RecordingContactDown>,
}

fn secondary_retirement_continuous(
    prior: Option<&SecondaryRetirementShown>, frame: u64, target: &SecondaryRetirementTarget,
) -> bool {
    prior.is_some_and(|p| p.frame.checked_add(1) == Some(frame) && &p.target == target)
}

pub(super) fn secondary_retirement_row(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,id:AppId,y:&mut f32,width:f32)->bool{
    // Keep the existing Back/focus ID, but never use that AppID alone as
    // evidence the previous touch or A was on this installation.
    let row = Id::unique(("bp-manage-uninst", id));
    let ctx = ui.ctx();
    let key = row.with(("secondary-retirement-shown", ctx.viewport_id()));
    let f_owner = f.app.state.steam_id;
    let f_epoch = f.app.state.launch_epoch;
    let rect = Rect::from_min_size(pos2(f.view.left() + f.pad, *y), vec2(width, retirement_row_height(f.s)));
    let clip = ui.clip_rect().intersect(f.view).intersect(ctx.content_rect());
    let copy = bp.installation(f.app, id).and_then(|game| {
        let mut candidates = local::odin_verify::manual_targets(id, &f.app.local.installations)
            .filter(|candidate| integrity_selected_copy_matches(candidate, game));
        let current = candidates.next()?;
        if candidates.next().is_some() || !f.app.local.libraries.contains(&current.library) {
            return None;
        }
        let volume = local::odin_storage::scanned_library(&current.library).ok()?;
        Some(IntegrityCopy { owner: f_owner, epoch: f_epoch, app: id, library: current.library.clone(),
            install_dir: current.install_dir.clone(), updated: current.last_updated, state: current.state, volume })
    });
    let blocked = f.app.demo || f.app.exiting || f_owner == 0 || f_epoch == 0
        || f.app.state.phase != client::state::Phase::LoggedIn || f.app.state.download_held(id)
        || f.app.state.playing == Some(id) || f.app.state.launching == Some(id)
        || super::progress::worker_active(&f.app.state, id)
        || super::local_storage_worker_active(&f.app.state, id);
    let incomplete = !f.app.local.incomplete_scans.is_empty();
    let value = if copy.is_none() { t!("Drive unavailable") }
        else if incomplete { t!("Scan incomplete") } else if blocked { t!("Busy") } else { "" };
    let pad_before = bp.recording_fresh_a && bp.focus.current == Some(row);
    let hit = super::steam_or_aurora_row(bp, ui, f, row, rect, icons::SHIELD,
        t!("Unregister this copy and retain files"), value, false, false);
    *y = rect.bottom() + 6.0 * f.s;

    let Some(copy) = copy.filter(|_| !blocked && !incomplete && bp.page() == Page::GameManage(id)
        && !bp.launch_dialog && bp.menu.is_none() && bp.quick_access.is_none()
        && ui.is_enabled() && super::super::handoff::focused(ctx)
        && !bp.focus.moved && !ctx.will_discard() && ctx.current_pass_index() == 0
        && super::super::recording_full_rect(rect, clip)
        && hit.response.as_ref().is_some_and(|r| r.enabled() && r.layer_id == ui.layer_id()
            && r.rect == rect && r.interact_rect == rect))
    else {
        ctx.data_mut(|d| d.remove::<SecondaryRetirementShown>(key));
        return false;
    };
    let target = SecondaryRetirementTarget { copy, visit: (bp.page_focus_epoch, bp.page_since.to_bits()),
        inventory: f.app.local_rev, rect, clip };
    let frame = ctx.cumulative_frame_nr();
    let prior = ctx.data(|d| d.get_temp::<SecondaryRetirementShown>(key));
    let continuous = secondary_retirement_continuous(prior.as_ref(), frame, &target);
    let (pointer_busy, down, released) = ui.input(|i| {
        let busy = i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let (down, released) = super::super::recording_contact_edges(&i.events, rect,
            prior.as_ref().filter(|_| continuous).and_then(|p| p.down), continuous && !bp.recording_fresh_a);
        (busy, down, released)
    });
    let focused = bp.focus.current == Some(row);
    let click = hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let pad = pad_before && focused && !pointer_busy && bp.focus.last_dir.is_none()
        && prior.as_ref().is_some_and(|p| p.focused);
    let explicit = continuous && hit.activated
        && ((click && released && !bp.recording_fresh_a) || (!click && pad));
    let selected = explicit && target.copy.volume.check_launch(&target.copy.install_dir).is_ok();
    if explicit && !selected {
        f.actions.push(extensions::Action::Toast(t!("Drive unavailable").into()));
    }
    if selected {
        ctx.data_mut(|d| d.remove::<SecondaryRetirementShown>(key));
        super::remember_review_row(bp, f_owner, id, row);
        bp.manage.confirm_uninstall = true;
        ctx.request_repaint();
    } else {
        ctx.data_mut(|d| d.insert_temp(key, SecondaryRetirementShown { frame, target, focused, down }));
        if !continuous { ctx.request_repaint(); }
    }
    selected
}
fn retirement_error(detail:&str)->String{
    if let Some((_,retained))=detail.split_once(" Recovery: "){
        return format!("{}: {}",t!("Some library files could not be read. Check the drive and rescan."),retirement_display_path(Path::new(retained)));
    }
    match detail {
        "Cannot verify exclusive ownership of the selected installation."=>t!("Cannot verify exclusive ownership of the selected installation.").into(),
        "The selected installation changed. Recheck storage."=>t!("The selected installation changed. Recheck storage.").into(),
        _=>t!("Some library files could not be read. Check the drive and rescan.").into(),
    }
}
// The inline confirmation shares the parent page Focus. Pause clears stale
// input/rows, but must be resumed before drawing the fresh rows: otherwise the
// next begin() drops them. Pausing after drawing would also clear the items
// needed by the parent's same-frame end()/paint_ring().
fn begin_fresh_confirm_focus(focus:&mut Focus,ui:&Ui,cancel:Id,preferred:&mut Option<Id>){
    focus.take_press();
    focus.current=Some(cancel);
    *preferred=Some(cancel);
    focus.pause_frame();
    focus.begin(ui,None,false);
    ui.ctx().request_repaint();
}

pub(super) fn retirement(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,top:f32,id:AppId)->f32 {
    use std::sync::mpsc::TryRecvError;
    use super::super::steam_ui::modals::{confirm_card_width, zoo};
    let steam_skin = f.is_steam_skin();
    let view = f.view.intersect(ui.clip_rect());
    let Some(mut panel)=bp.manage.retire.take() else{
        bp.manage.cancel_inline_confirm(&mut bp.focus);ui.ctx().request_repaint();return f.view.height();
    };
    if id!=panel.game.app_id || !panel.same_owner(f)
        || panel.visit!=(bp.page_focus_epoch,bp.page_since.to_bits()) {
        if panel.dispatched && panel.same_owner(f) { stash_retirement(ui.ctx(),panel); }
        bp.manage.confirm_uninstall=false;
        bp.manage.retire_visible=None;
        return f.view.height();
    }
    let exact=local::odin_storage::scanned_library(&panel.game.library).as_ref()==Ok(&panel.volume);
    let scanned=f.app.local.incomplete_scans.is_empty();
    let same_volumes=panel.before_volumes.iter().all(|(lib,v)|f.app.local.libraries.contains(lib)
        && local::odin_storage::scanned_library(lib).as_ref()==Ok(v));
    let idle=!f.app.demo&&!f.app.exiting && f.app.state.phase==client::state::Phase::LoggedIn && scanned && exact && same_volumes
        && f.app.state.playing!=Some(id)&&f.app.state.launching!=Some(id)&& !f.app.state.download_held(id)
        && !super::progress::worker_active(&f.app.state,id) && !is_soundtrack_app(&f.app.state,&f.app.local,id)
        && !f.app.state.restoring.as_ref().is_some_and(|r|r.app_id==id)
        && with_library(f.app,f.actions,|lib,cx|!lib.is_app_busy(cx,id)&&!lib.launch_dialog_pending()).unwrap_or(false);
    let mut now=copy_rows(f,id);let mut then=panel.before.clone();now.sort();then.sort();
    if matches!(&panel.state,Retirement::Ready(_)|Retirement::Loading(_)) && (!idle || now!=then
        || !bp.installation(f.app,id).is_some_and(|g|integrity_selected_copy_matches(g,&panel.game))){
        panel.state=Retirement::Failed(t!("The selected installation changed. Recheck storage.").into());panel.fresh=true;
    }
    let mut next=None;
    match &panel.state {
        Retirement::Loading(rx)=>match rx.try_recv(){
            Ok(Ok(review))=>next=Some(Retirement::Ready(review)),Ok(Err(e))=>next=Some(Retirement::Failed(retirement_error(&e))),
            Err(TryRecvError::Disconnected)=>next=Some(Retirement::Failed(t!("Busy").into())),_=>{}
        },
        _=>{}
    }
    if let Some(next)=next{panel.state=next;panel.fresh=true;}
    let fresh=std::mem::take(&mut panel.fresh);
    // The actual reviewed phase must be known before crediting a presentation:
    // a new Ready row cannot inherit a Loading/Failed/other-copy frame.
    let _entrance;
    let (left, width, mut y, dismissed_outside, action_ready, action_clip) = if steam_skin {
        let s = f.s;
        let card_w = confirm_card_width(f.view, s);
        let pad = (24.0 * s).min(card_w * 0.08);
        let card_h = (f.view.height() - 48.0 * s).clamp(240.0 * s, 520.0 * s);
        let card = Rect::from_center_size(f.view.center(), vec2(card_w, card_h));
        let active = ui.is_enabled() && bp.menu.is_none() && bp.quick_access.is_none()
            && !bp.launch_dialog && super::super::handoff::focused(ui.ctx());
        let identity = Id::new((panel.owner,id,bp.page_focus_epoch,"retirement")).with((
            &panel.game.library,&panel.game.install_dir,std::mem::discriminant(&panel.state),
            idle,card.left().to_bits(),card.top().to_bits(),card.width().to_bits(),card.height().to_bits(),
        ));
        let (card,chrome,entrance) = zoo::paint_d01_entrance_gated(ui,view,card,s,active,identity,true,1.0);
        let ready = entrance.confirmation_allowed() && ui.ctx().current_pass_index()==0;
        _entrance=entrance;
        let mut cy = card.top() + pad;
        let inner_w = (card.width() - 2.0 * pad).max(1.0);
        zoo::paint_zoo_section_heading(ui.painter(), card.left() + pad, &mut cy, inner_w, t!("Uninstall"), true, s);
        (card.left() + pad, inner_w, cy, chrome.dismissed_outside, ready, card.intersect(view))
    } else {
        (f.view.left() + f.pad, f.view.width() - f.pad * 2.0, f.view.top() + f.pad, false, true, view)
    };
    let cancel=Id::unique(("bp-manage-uninst-cancel",id));
    if fresh{begin_fresh_confirm_focus(&mut bp.focus,ui,cancel,&mut bp.preferred);}
    let source_visible = exact && same_volumes && (!panel.dispatched
        || bp.installation(f.app,id).is_some_and(|g|integrity_selected_copy_matches(g,&panel.game))
        || local::storage_ops::selected_copy_reconciled(scanned,
            (&panel.game.library,&panel.game.install_dir),&panel.before,&now,false,false));
    let path = format!("{}: {}", t!("Uninstall"), retirement_display_path(&panel.game.install_dir));
    let manifest = retirement_display_path(&panel.game.library.join("steamapps").join(format!("appmanifest_{id}.acf")));
    let warning = t!("Only this copy is unregistered. Its files, saves and manifest are retained on this drive; no space is freed.");
    let mut modal_ui = ui.new_child(egui::UiBuilder::new().max_rect(action_clip));
    modal_ui.set_clip_rect(action_clip);
    let ui = if steam_skin { &modal_ui } else { ui };
    let mut disclosure_visible = !steam_skin && source_visible;
    let mut next_page = None;
    if steam_skin {
        let ready_or_rescan=matches!(&panel.state, Retirement::Ready(_) | Retirement::ReadbackUnavailable(_) | Retirement::UnknownReceipt(_) | Retirement::Failed(_));
        let actions=if ready_or_rescan {3}else{2};
        let footer=retirement_footer_top(action_clip,f.s,actions).max(y);
        let ink=super::super::steam_skin::SpPalette::GREYNEUTRAL_12;
        let status = if !source_visible { Some(t!("The selected installation changed. Recheck storage.")) } else { match &panel.state {
            Retirement::Loading(_) | Retirement::Running(_) | Retirement::Verifying(..) => Some(t!("Checking…")),
            Retirement::Checking(..) => Some(t!("Awaiting a complete library rescan.")),
            Retirement::Complete(..) => Some(t!("Selected copy removed; other installations verified.")),
            Retirement::ReadbackUnavailable(_) => Some(t!("Recheck storage")),
            Retirement::UnknownReceipt(_) => Some(t!("Unknown")),
            Retirement::Failed(reason) => Some(reason.as_str()),
            Retirement::Ready(_) => None,
        }};
        let mut text=String::new();
        if let Some(status)=status {text.push_str(status);text.push_str("\n\n");}
        if source_visible {
            text.push_str(&path);text.push_str("\n\n");text.push_str(&manifest);text.push_str("\n\n");
            text.push_str(warning);
            let retained=match &panel.state {
                Retirement::Checking(p,_) | Retirement::Verifying(p,..) | Retirement::ReadbackUnavailable(p) | Retirement::Complete(p,_)=>Some(p),
                _=>None,
            };
            if let Some(path)=retained {text.push_str("\n\n");text.push_str(&format!("{}: {}",t!("Location"),retirement_display_path(path)));}
        }
        let page_h=(24.0*f.s).max(16.0);
        let body=action_clip.intersect(Rect::from_min_max(pos2(left,y+page_h),pos2(left+width,footer)));
        let p=ui.painter().with_clip_rect(body);
        let galley=p.layout_job(retirement_disclosure_job(text.clone(), w::font(17.0*f.s),ink,body.width()));
        let pages=retirement_disclosure_pages(&galley,body);
        let witness=Id::new(("retirement-disclosure",panel.owner,panel.epoch,id,panel.visit))
            .with((&panel.game.library,&panel.game.install_dir, &text,
                f.s.to_bits(),ui.ctx().pixels_per_point().to_bits(),body.width().to_bits(),body.height().to_bits(),
                std::mem::discriminant(&panel.state),i18n::language().code()));
        let eligible=source_visible && action_ready && ui.is_enabled() && !ui.ctx().will_discard()
            && ui.ctx().current_pass_index()==0 && !fresh;
        disclosure_visible=panel.disclosure.present(witness,pages.len(),ui.ctx().cumulative_frame_nr(),eligible);
        if let Some(&(from,to))=pages.get(panel.disclosure.page) {
            paint::line(ui.painter(),pos2(left,y),Align2::LEFT_TOP,
                &format!("{}/{}",panel.disclosure.page+1,pages.len()),w::font(14.0*f.s),ink,width);
            p.with_clip_rect(body.intersect(Rect::from_min_max(body.min,
                pos2(body.right(),body.top()+to-from))))
                .galley(pos2(body.left(),body.top()-from),galley,ink);
            if pages.len()>1 { next_page=Some(cancel.with(("read-next",witness,panel.disclosure.page))); }
            if eligible && !disclosure_visible && (
                !panel.disclosure.seen[panel.disclosure.page] || panel.disclosure.seen.iter().all(|v|*v))
            { ui.ctx().request_repaint(); }
        }
        y=footer;
    } else if source_visible {
        repair_text_at(ui,f,left,&mut y,width,&path);
        repair_text_at(ui,f,left,&mut y,width,&manifest);
        repair_text_at(ui,f,left,&mut y,width,warning);
    }
    let committed=panel.committed();
    let terminal=panel.terminal();
    let cancel_visible = !steam_skin || retirement_affirmative_ready(true,action_clip,left,y,width,f.s);
    if (!fresh && dismissed_outside)
        || repair_row_at(bp,ui,f,left,&mut y,width,cancel,if terminal{t!("Done")}else if committed{t!("Back")}else{t!("Cancel")},!fresh&&cancel_visible,false)
    {
        if committed {
            bp.manage.retire_visible=Some((id,panel.visit));
            if !terminal || dismissed_outside {
                panel.hidden_visit=Some(panel.visit);
                stash_retirement(ui.ctx(),panel);
            }
        }
        bp.manage.cancel_inline_confirm(&mut bp.focus);
        ui.ctx().request_repaint();return f.view.height();
    }
    if let Some(next)=next_page {
        let visible=retirement_affirmative_ready(action_ready,action_clip,left,y,width,f.s);
        if repair_row_at(bp,ui,f,left,&mut y,width,next,t!("Next"),!fresh&&visible,false) {
            panel.disclosure.next();
            bp.focus.take_press();
            ui.ctx().request_repaint();
            disclosure_visible=false;
        }
    }
    match &panel.state {
        Retirement::Ready(_)=>{
            let row_ready = !steam_skin || retirement_affirmative_ready(action_ready&&disclosure_visible,action_clip,left,y,width,f.s);
            let retain=cancel.with(("retain",panel.disclosure.key,disclosure_visible));
            let hit = repair_row_at(bp,ui,f,left,&mut y,width,retain,t!("Unregister this copy and retain files"),idle&&!fresh&&row_ready&&!ui.ctx().will_discard()&&!panel.dispatched,true);
            if hit {
                if panel.volume.check_launch(&panel.game.install_dir).is_err() {
                    panel.state=Retirement::Failed(t!("The selected installation changed. Recheck storage.").into());
                } else {
                    let old=std::mem::replace(&mut panel.state,Retirement::Failed(t!("Busy").into()));
                    if let Retirement::Ready(review)=old{
                        let(tx,rx)=std::sync::mpsc::channel();let repaint=ui.ctx().clone();
                        if std::thread::Builder::new().name("aurora-retain-selected".into()).spawn(move||{
                            let _=tx.send(review.retain_and_unregister());repaint.request_repaint_of(egui::ViewportId::ROOT);
                        }).is_ok(){panel.state=Retirement::Running(rx);panel.dispatched=true;}
                    }
                }
                panel.fresh=true;
                ui.ctx().request_repaint();
            }
        },
        Retirement::ReadbackUnavailable(_)=>{
            let row_ready = !steam_skin || retirement_affirmative_ready(action_ready,action_clip,left,y,width,f.s);
            if repair_row_at(bp,ui,f,left,&mut y,width,cancel.with("retry-readback"),t!("Rescan libraries"),!fresh&&row_ready,false) {
                panel.request_readback(f);
                ui.ctx().request_repaint();
            }
        }
        Retirement::Checking(..) | Retirement::Verifying(..) | Retirement::Complete(..) => {
            if !steam_skin {
                repair_text_at(ui,f,left,&mut y,width,if source_visible && matches!(panel.state,Retirement::Complete(..)){
                    t!("Selected copy removed; other installations verified.")
                }else{t!("Awaiting a complete library rescan.")});
            }
        }
        Retirement::UnknownReceipt(scan) => {
            if !steam_skin {repair_text_at(ui,f,left,&mut y,width,t!("Unknown"));}
            let row_ready = !steam_skin || retirement_affirmative_ready(action_ready,action_clip,left,y,width,f.s);
            if repair_row_at(bp,ui,f,left,&mut y,width,cancel.with("unknown-rescan"),t!("Rescan libraries"),
                !fresh&&row_ready&&scan.is_none(),false)
            {
                panel.state=Retirement::UnknownReceipt(Some(RetirementScan {baseline:f.app.local_rev,since:Instant::now()}));
                f.actions.push(extensions::Action::ReloadLocal);
                ui.ctx().request_repaint();
            }
        }
        Retirement::Failed(e)=>{
            if !steam_skin && source_visible { repair_text_at(ui,f,left,&mut y,width,e); }
            let row_ready = !steam_skin || retirement_affirmative_ready(action_ready,action_clip,left,y,width,f.s);
            if repair_row_at(bp,ui,f,left,&mut y,width,cancel.with("retry-scan"),t!("Rescan libraries"),!fresh&&row_ready,false) {
                f.actions.push(extensions::Action::ReloadLocal);
            }
        }
        _ if !steam_skin => repair_text_at(ui,f,left,&mut y,width,t!("Checking…")),
        _ => {},
    }
    if steam_skin && !action_ready { bp.focus.take_press(); }
    if panel.dispatched {
        bp.manage.retire_visible=Some((id,panel.visit));
        stash_retirement(ui.ctx(),panel);
    } else {
        bp.manage.retire=Some(panel);
    }
    (y-top).max(f.view.height())
}

type RepairPlan = local::manage::ScopedRepairPlan<local::odin_storage::LibraryId>;
pub(super) struct RepairPanel {
    owner: model::SteamId, game: model::InstalledGame, volume: local::odin_storage::LibraryId,
    progress: std::sync::Arc<local::manage::Progress>, rx: Option<std::sync::mpsc::Receiver<Result<RepairPlan,String>>>,
    plan: Option<RepairPlan>, confirming: bool, approved: bool, failed: bool, fresh: bool, page: usize,
}
impl Drop for RepairPanel {
    fn drop(&mut self) { self.progress.cancel.store(true, std::sync::atomic::Ordering::Release); }
}
impl RepairPanel {
    pub(super) fn app(&self) -> AppId { self.game.app_id }
    fn audit(&mut self, steam_root: PathBuf, ctx: egui::Context) {
        let (tx,rx)=std::sync::mpsc::channel(); self.rx=Some(rx);
        let (owner,g,v,p)=(self.owner,self.game.clone(),self.volume.clone(),self.progress.clone());
        if std::thread::Builder::new().name("aurora-repair-audit".into()).spawn(move || {
            let r=local::manage::audit_scoped_repair(owner,&steam_root,&g,&v,&p);
            let _=tx.send(r); ctx.request_repaint_of(egui::ViewportId::ROOT);
        }).is_err(){ self.rx=None; self.failed=true; }
    }
    fn poll(&mut self) {
        let Some(r)=self.rx.as_ref().map(|rx|rx.try_recv()) else{return};
        if matches!(r,Err(std::sync::mpsc::TryRecvError::Empty)){return;}
        self.rx=None;self.fresh=true;
        match r {
            Ok(Ok(next))=>{
                self.approved=self.confirming && self.plan.as_ref().is_some_and(|old|old.explicitly_confirmed(true,&next));
                self.plan=Some(next);self.page=0;
            }
            _=>{self.plan=None;self.approved=false;self.failed=true;}
        }
        self.confirming=false;
    }
}
#[derive(Default)]
struct RetirementDisclosure {
    key: Option<Id>,
    page: usize,
    seen: Vec<bool>,
    last: Option<(u64,usize)>,
}
impl RetirementDisclosure {
    fn present(&mut self,key:Id,pages:usize,frame:u64,eligible:bool)->bool {
        if self.key!=Some(key) || self.seen.len()!=pages {
            self.key=Some(key);self.page=0;self.seen=vec![false;pages];self.last=None;
        }
        if !eligible {
            self.seen.fill(false);
            self.last=None;
            return false;
        }
        let already=pages>0 && self.seen.iter().all(|v|*v);
        let consecutive=self.last.is_some_and(|(prior,p)|
            prior.checked_add(1)==Some(frame) && p==self.page);
        if eligible && pages>0 && consecutive {
            self.seen[self.page]=true;
        }
        self.last=eligible.then_some((frame,self.page));
        already && eligible && consecutive
    }
    fn next(&mut self) {
        if !self.seen.is_empty() { self.page=(self.page+1)%self.seen.len(); }
        self.last=None;
    }
}

fn retirement_display_path(path:&Path)->String {
    if let Some(text)=path.to_str() {
        return text.chars().map(|c| match c {
            '\\' => "\\\\".to_owned(),
            c if c.is_control() || matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') =>
                format!("\\u{{{:x}}}",c as u32),
            c=>c.to_string(),
        }).collect();
    }
    path.as_os_str().as_encoded_bytes().iter().map(|b| match *b {
        b'\\' => "\\\\".to_owned(),
        0x20..=0x7e => (*b as char).to_string(),
        _=>format!("\\x{b:02x}"),
    }).collect()
}

// Disclosure is a fixed, clipped text box, not an egui auto-sizing label.
fn retirement_disclosure_job(text:String,font:egui::FontId,ink:egui::Color32,width:f32)->egui::text::LayoutJob {
    let mut job=egui::text::LayoutJob::simple(text,font,ink,width.max(1.0));
    job.wrap.break_anywhere=true;
    // epaint normally allows +0.5 logical points in effective_wrap_width
    // and rounds the logical row size. Neither is a valid allowance against
    // this actual clipped body. Wrap/measure the unrounded row geometry.
    job.round_output_to_gui=false;
    job
}

// Page only whole measured visual rows, never credit clipped content.
fn retirement_disclosure_pages(galley:&egui::Galley, body:Rect)->Vec<(f32,f32)> {
    if !body.is_finite() || !body.is_positive() || galley.rows.is_empty() {return Vec::new();}
    let mut pages=Vec::new();
    let mut start=None;
    let mut end=0.0;
    for row in &galley.rows {
        let rect=row.rect();
        if !rect.is_finite() || rect.height()>body.height()
            || rect.left() < -0.01 || rect.right()>body.width()+0.01 {return Vec::new();}
        let top=*start.get_or_insert(rect.top());
        if rect.bottom()-top>body.height()+0.01 {
            pages.push((top,end));
            start=Some(rect.top());
        }
        end=rect.bottom();
    }
    if let Some(top)=start { pages.push((top,end)); }
    pages
}

// Match the actual Focus hit geometry. A partially clipped affirmative row
// cannot dispatch even if Focus has retained its id from a preceding frame.
fn retirement_row_height(scale: f32) -> f32 { (54.0 * scale).max(44.0) }

fn retirement_footer_top(clip: Rect, scale: f32, actions: usize) -> f32 {
    clip.bottom() - 12.0 * scale - actions as f32 * (retirement_row_height(scale) + 6.0 * scale)
}

#[cfg(test)]
fn retirement_copy_path_at(
    ui: &Ui, p: &egui::Painter, x: f32, y: f32, width: f32, s: f32,
    ink: egui::Color32, id: Id, full: &str,
) -> f32 {
    let font = w::font(17.0 * s);
    let short = install_title_for_width(p, full, font.clone(), width);
    let r = paint::line(p, pos2(x,y), Align2::LEFT_TOP, &short, font, ink, width);
    if short != full && r.intersect(p.clip_rect()).is_positive() {
        ui.interact(r.intersect(p.clip_rect()), id, egui::Sense::hover()).on_hover_text(full);
    }
    r.bottom() + 8.0 * s
}

fn retirement_affirmative_ready(ready:bool,clip:Rect,left:f32,y:f32,width:f32,scale:f32)->bool {
    let rect=Rect::from_min_size(pos2(left,y),vec2(width,retirement_row_height(scale)));
    ready && clip.is_finite() && rect.is_finite() && rect.is_positive() && clip.contains_rect(rect)
}

fn repair_action_rect(left: f32, y: f32, width: f32, scale: f32) -> Rect {
    Rect::from_min_size(pos2(left, y), vec2(width, retirement_row_height(scale)))
}

#[allow(clippy::too_many_arguments)]
fn repair_row_at(bp:&mut BigPicture,ui:&Ui,f:&Frame,left:f32,y:&mut f32,width:f32,row:Id,label:&str,enabled:bool,danger:bool)->bool{
    let rect=repair_action_rect(left,*y,width,f.s);
    let clip=ui.clip_rect().intersect(f.view);
    let hit=super::steam_or_aurora_row(bp,ui,f,row,rect,icons::SHIELD,label,if enabled{""}else{t!("Busy")},false,danger);
    *y=rect.bottom()+6.0*f.s;
    enabled && install_row_fully_visible(rect, clip)
        && ui.is_enabled() && !bp.focus.moved && !bp.launch_dialog && bp.menu.is_none()
        && bp.quick_access.is_none() && super::super::handoff::focused(ui.ctx()) && ui.ctx().current_pass_index()==0 && hit.activated
}
fn repair_row(bp:&mut BigPicture,ui:&Ui,f:&Frame,y:&mut f32,width:f32,row:Id,label:&str,enabled:bool)->bool{
    repair_row_at(bp,ui,f,f.view.left()+f.pad,y,width,row,label,enabled,false)
}
fn repair_text_at(ui:&Ui,f:&Frame,left:f32,y:&mut f32,width:f32,text:&str){
    let color = if f.is_steam_skin() { super::super::steam_skin::SpPalette::GREYNEUTRAL_12 } else { f.t.text_dim };
    *y=paint::wrapped(ui.painter(),pos2(left,*y),text,w::font(17.0*f.s),color,width,usize::MAX)
        .bottom()+8.0*f.s;
}
fn repair_text(ui:&Ui,f:&Frame,y:&mut f32,width:f32,text:&str){
    repair_text_at(ui,f,f.view.left()+f.pad,y,width,text);
}
// Properties and Downloads share one existing request/rejection/cancel
// owner. Never synthesize a legacy VerifyFinished or a new AppID cache.
use crate::builtin::downloads::{Downloads, IntegrityActivity, IntegrityCopy, IntegrityView};

fn with_properties_verify<R>(f: &mut Frame, run: impl FnOnce(&mut Downloads, &mut extensions::Ctx) -> R) -> Option<R> {
    let env = extensions::Env { state: &f.app.state, local: &f.app.local,
        theme: &f.app.prefs.theme, zoom: f.app.prefs.zoom, client: &f.app.client, actions: &mut *f.actions };
    f.app.registry.with_ext::<Downloads, R>("downloads", env, run)
}

fn integrity_copy_matches(copy: &IntegrityCopy, game: &model::InstalledGame,
    owner: model::SteamId, epoch: u64, volume: &local::odin_storage::LibraryId) -> bool
{
    owner != 0 && epoch != 0 && copy.owner == owner && copy.epoch == epoch
        && copy.app == game.app_id && copy.library == game.library && copy.install_dir == game.install_dir
        && copy.updated == game.last_updated && copy.state == game.state && &copy.volume == volume
}

fn integrity_selected_copy_matches(selected: &model::InstalledGame, expected: &model::InstalledGame) -> bool {
    selected.app_id == expected.app_id && selected.library == expected.library
        && selected.install_dir == expected.install_dir && selected.last_updated == expected.last_updated
        && selected.state == expected.state && selected.size_on_disk == expected.size_on_disk
}

pub(in crate::bigpicture) fn properties_integrity_view(bp: &BigPicture, f: &mut Frame,
    expected: &model::InstalledGame) -> Option<IntegrityView>
{
    if !bp.installation(f.app, expected.app_id).is_some_and(|g| integrity_selected_copy_matches(g, expected)) {
        return None;
    }
    let volume = f.app.local.scanned_library(&expected.library).ok()?;
    let (owner, epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);
    let rows = with_properties_verify(f, |dl, cx| dl.integrity_views(cx, Some(expected.app_id)))?;
    let mut exact = rows.into_iter().filter(|row| integrity_copy_matches(&row.copy, expected, owner, epoch, &volume));
    let row = exact.next()?;
    exact.next().is_none().then_some(row)
}

// Other-copy contention is a status-only projection. It is never a
// PropertiesIntegrityIntent, ticket, progress counter, or cancellation route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PropertiesOtherCopyActivity {
    Waiting,
    WorkerActive,
}
impl PropertiesOtherCopyActivity {
    pub(in crate::bigpicture) fn label(self, lang: i18n::Lang) -> &'static str {
        match self {
            Self::Waiting => t!("Another installation copy is waiting for verification acceptance.", @lang lang),
            Self::WorkerActive => crate::builtin::downloads::installed_verify_other_copy_label(true, false, lang)
                .unwrap_or_else(|| t!("Verification unavailable", @lang lang)),
        }
    }
}

fn observed_other_copy_activity(activity: IntegrityActivity, matched_worker: bool, pending_request: bool)
    -> Option<PropertiesOtherCopyActivity>
{
    if activity.worker_active() && matched_worker {
        Some(PropertiesOtherCopyActivity::WorkerActive)
    } else if activity == IntegrityActivity::Waiting && pending_request {
        Some(PropertiesOtherCopyActivity::Waiting)
    } else {
        None
    }
}

fn other_copy_activity(selected: &IntegrityView, rows: &[IntegrityView]) -> Option<PropertiesOtherCopyActivity> {
    // Require the selected copy itself to remain uniquely represented by
    // the current, coherent Downloads inventory. No fallback to AppID or path.
    if selected.copy.owner == 0 || selected.copy.epoch == 0 || selected.has_job
        || selected.can_start || selected.can_cancel || selected.ticket.is_some()
        || selected.fraction.is_some() || selected.activity != IntegrityActivity::Idle {
        return None;
    }
    let mut exact = rows.iter().filter(|row| row.copy == selected.copy);
    let current = exact.next()?;
    if exact.next().is_some() || current.has_job || current.can_start || current.can_cancel
        || current.ticket.is_some() || current.fraction.is_some() || current.activity != IntegrityActivity::Idle {
        return None;
    }
    let mut waiting = false;
    for row in rows {
        if !row.has_job || row.copy.owner != selected.copy.owner || row.copy.epoch != selected.copy.epoch
            || row.copy.app != selected.copy.app
            || (row.copy.library == selected.copy.library && row.copy.install_dir == selected.copy.install_dir)
        {
            continue;
        }
        // The shared owner produced each view from its exact request or
        // accepted snapshot and its currently paired scanned volume. A
        // duplicate path, including a same-name remount, is not another copy.
        if rows.iter().filter(|candidate| candidate.copy.library == row.copy.library
            && candidate.copy.install_dir == row.copy.install_dir).count() != 1 {
            continue;
        }
        let matched_worker = row.ticket.as_ref().is_some_and(|ticket|
            ticket.matches_context(row.copy.owner, row.copy.epoch)
                && ticket.app_id() == row.copy.app && ticket.request().matches_volume(&row.copy.volume));
        let pending_request = !row.can_start && !row.can_cancel && row.ticket.is_none() && row.fraction.is_none();
        match observed_other_copy_activity(row.activity, matched_worker, pending_request) {
            Some(PropertiesOtherCopyActivity::WorkerActive) => return Some(PropertiesOtherCopyActivity::WorkerActive),
            Some(PropertiesOtherCopyActivity::Waiting) => waiting = true,
            None => {},
        }
    }
    waiting.then_some(PropertiesOtherCopyActivity::Waiting)
}

pub(in crate::bigpicture) fn properties_integrity_other_copy_activity(
    bp: &BigPicture, f: &mut Frame, expected: &model::InstalledGame, selected: &IntegrityView,
) -> Option<PropertiesOtherCopyActivity> {
    if !bp.installation(f.app, expected.app_id).is_some_and(|g| integrity_selected_copy_matches(g, expected)) {
        return None;
    }
    let (owner, epoch) = (f.app.state.steam_id, f.app.state.launch_epoch);
    let volume = f.app.local.scanned_library(&expected.library).ok()?;
    if !integrity_copy_matches(&selected.copy, expected, owner, epoch, &volume) {
        return None;
    }
    // integrity_views checks account/login, exact installed path, manual
    // target eligibility and the paired live scan for *both* installations.
    let rows = with_properties_verify(f, |dl, cx| dl.integrity_views(cx, Some(expected.app_id)))?;
    other_copy_activity(selected, &rows)
}

pub(in crate::bigpicture) fn properties_integrity_block_reason(
    own: Option<&IntegrityView>, other: Option<PropertiesOtherCopyActivity>, lang: i18n::Lang,
) -> &'static str {
    use crate::builtin::downloads::installed_verify_pending_label;
    if let Some(own) = own {
        if let Some(status) = installed_verify_pending_label(own.activity, lang) {
            return status;
        }
        if own.activity.worker_active() {
            return t!("Verifying files…", @lang lang);
        }
    }
    if let Some(other) = other.filter(|_| own.is_some_and(|row| !row.has_job)) {
        return other.label(lang);
    }
    // A global conflict can remain after an exact copy/volume disappears.
    // Keep the disablement without claiming an active worker or request.
    t!("Verification unavailable", @lang lang)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum PropertiesIntegrityIntent<T = client::IntegrityVerifyTicket> {
    Start(IntegrityCopy, Option<T>),
    Cancel(IntegrityCopy, T),
}

pub(in crate::bigpicture) fn properties_integrity_intent(
    row: &IntegrityView, start_allowed: bool, cancel_allowed: bool,
) -> Option<PropertiesIntegrityIntent> {
    if row.can_cancel && cancel_allowed {
        row.ticket.clone().map(|ticket| PropertiesIntegrityIntent::Cancel(row.copy.clone(), ticket))
    } else if row.can_start && start_allowed {
        Some(PropertiesIntegrityIntent::Start(row.copy.clone(), row.ticket.clone()))
    } else { None }
}

#[derive(Clone, PartialEq)]
struct PropertiesIntegrityStamp<T = client::IntegrityVerifyTicket> {
    action: PropertiesIntegrityIntent<T>,
    presentation: Id,
    visit: (u64, u64), control: Id, rect: Rect, clip: Rect,
}

impl<T: PartialEq> PropertiesIntegrityStamp<T> {
    fn continues(&self, prior_frame: u64, frame: u64, current: &Self) -> bool {
        prior_frame.checked_add(1) == Some(frame) && self == current
    }
}

#[derive(Clone)]
struct PropertiesIntegrityWitness {
    stamp: PropertiesIntegrityStamp,
    frame: u64,
    focused: bool,
    down: Option<super::super::RecordingContactDown>,
}

// Bind a fresh press/release only to the exact continuously visible action.
// A worker acceptance/restart can change the same row from Start to Cancel.
#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn properties_integrity_permitted(bp: &BigPicture, ui: &Ui,
    intent: Option<&PropertiesIntegrityIntent>, presentation: Option<Id>, row: Id, rect: Rect, clip: Rect,
    activated: bool, controller_before: bool, live: bool) -> bool
{
    let ctx = ui.ctx();
    let cache = Id::unique(("bp-properties-integrity", ctx.viewport_id(), row));
    let (Some(intent), Some(presentation)) = (intent, presentation) else {
        ctx.data_mut(|d| d.remove::<PropertiesIntegrityWitness>(cache));
        return false;
    };
    let stamp = PropertiesIntegrityStamp { action: intent.clone(), presentation, control: row, rect,
        clip: clip.intersect(ui.clip_rect()).intersect(ctx.content_rect()),
        visit: (bp.page_focus_epoch, bp.page_since.to_bits()) };
    let frame = ctx.cumulative_frame_nr();
    let prior = ctx.data(|d| d.get_temp::<PropertiesIntegrityWitness>(cache));
    let response = ctx.read_response(row);
    let shown = live && !bp.focus.moved && !ctx.will_discard() && ui.is_enabled()
        && super::super::recording_full_rect(rect, stamp.clip)
        && response.as_ref().is_some_and(|r| r.enabled() && r.layer_id == ui.layer_id()
            && r.rect == rect && r.interact_rect == rect);
    let stable = shown && prior.as_ref().is_some_and(|p| p.stamp.continues(p.frame, frame, &stamp));
    let (pointer_busy, down, released) = ui.input(|i| {
        let busy = i.pointer.primary_down() || i.pointer.primary_pressed() || i.pointer.primary_released()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. }));
        let (down, release) = super::super::recording_contact_edges(&i.events, rect,
            prior.as_ref().filter(|_| stable).and_then(|p| p.down),
            stable && !controller_before && !bp.recording_fresh_a);
        (busy, down, release)
    });
    let clicked = response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let focused = bp.focus.current == Some(row);
    let pad = controller_before && bp.recording_fresh_a && !pointer_busy && !bp.focus.moved
        && bp.focus.last_dir.is_none() && focused && prior.as_ref().is_some_and(|p| p.focused);
    let accept = stable && activated && ((!clicked && pad)
        || (clicked && released && !controller_before && !bp.recording_fresh_a));
    ctx.data_mut(|d| {
        if shown && !accept { d.insert_temp(cache, PropertiesIntegrityWitness { stamp, frame, focused,
            down: down.filter(|_| !controller_before && !bp.recording_fresh_a) }); }
        else { d.remove::<PropertiesIntegrityWitness>(cache); }
    });
    accept
}

pub(in crate::bigpicture) fn submit_properties_integrity(bp: &BigPicture, f: &mut Frame,
    selected: &model::InstalledGame, intent: &PropertiesIntegrityIntent) -> bool
{
    // Recheck the actual selected game AND exact current scan volume, then
    // let the shared Downloads owner atomically recheck its request/ticket.
    let Some(view) = properties_integrity_view(bp, f, selected) else { return false; };
    match intent {
        PropertiesIntegrityIntent::Start(copy, old) if view.copy == *copy && view.can_start && view.ticket == *old =>
            with_properties_verify(f, |dl, cx| dl.begin_integrity(cx, copy, old.as_ref())).unwrap_or(false),
        PropertiesIntegrityIntent::Cancel(copy, ticket) if view.copy == *copy && view.can_cancel && view.ticket.as_ref() == Some(ticket) =>
            with_properties_verify(f, |dl, cx| dl.cancel_integrity(cx, copy, ticket)).unwrap_or(false),
        _ => false,
    }
}

pub(in crate::bigpicture) fn properties_integrity_review(state: &client::State, selected: &model::InstalledGame,
    view: Option<&IntegrityView>) -> Option<client::IntegrityVerifyTicket> {
    let view = view?;
    let ticket = view.ticket.as_ref()?;
    let snapshot = state.integrity_verify_for(selected, &view.copy.volume)?;
    (snapshot.ticket == *ticket && matches!(snapshot.phase,
        client::IntegrityVerifyPhase::Terminal(client::IntegrityVerifyOutcome::NeedsReview { .. })))
        .then(|| ticket.clone())
}

pub(in crate::bigpicture) fn retire_properties_integrity_repair(bp: &mut BigPicture, ctx: &egui::Context,
    qa: bool, review: Option<&client::IntegrityVerifyTicket>)
{
    let key = Id::unique(("bp-properties-integrity-repair", ctx.viewport_id()));
    type Receipt = (client::IntegrityVerifyTicket, (u64, u64));
    let current = review.filter(|_| !qa).map(|ticket|
        (ticket.clone(), (bp.page_focus_epoch, bp.page_since.to_bits())));
    let old = ctx.data(|d| d.get_temp::<Receipt>(key));
    if bp.manage.repair.is_some() && (if qa { old.is_some() } else { current.is_none() || old != current }) {
        bp.manage.repair = None;
        bp.focus.pause_frame();
        ctx.request_repaint();
    }
    ctx.data_mut(|d| {
        if let Some(receipt) = current { d.insert_temp(key, receipt); }
        else { d.remove::<Receipt>(key); }
    });
}

const REPAIR_FILES_PER_PAGE: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RepairPage {
    index: usize,
    total: usize,
}

impl RepairPage {
    fn for_count(count: usize, requested: usize) -> Option<Self> {
        let total = count.div_ceil(REPAIR_FILES_PER_PAGE);
        Some(Self { index: requested.min(total.checked_sub(1)?), total })
    }

    fn previous(self) -> Option<usize> { self.index.checked_sub(1) }

    fn next(self) -> Option<usize> {
        (self.index < self.total - 1).then_some(self.index + 1)
    }
}

fn repair_list_caption(count: usize, page: Option<RepairPage>) -> String {
    match page {
        Some(page) => format!("{}/{} · {}", page.index + 1, page.total, count),
        None => t!("No complete repair file list is available. Recheck storage and verify again.").to_string(),
    }
}

pub(super) fn repair_review(bp:&mut BigPicture,ui:&mut Ui,f:&mut Frame,id:AppId,busy:bool,y:&mut f32,width:f32)->bool{
    use local::manage::RepairFileState;
    let owner=f.app.state.steam_id;
    let game=bp.installation(f.app,id).cloned();
    let volume=game.as_ref().and_then(|g|f.app.local.scanned_library(&g.library).ok());
    let allowed=!busy && owner!=0 && !f.app.demo && !f.app.exiting
        && f.app.state.phase==client::state::Phase::LoggedIn && !f.app.state.download_held(id);
    if bp.manage.repair.as_ref().is_some_and(|p| !allowed || p.owner!=owner || !game.as_ref().is_some_and(|g|
        g.app_id==p.game.app_id && g.library==p.game.library && g.install_dir==p.game.install_dir && g.last_updated==p.game.last_updated)
        || volume.as_ref()!=Some(&p.volume)) {
        bp.manage.repair=None;bp.focus.pause_frame();ui.ctx().request_repaint();
    }
    let open=Id::unique(("bp-repair-audit",id));
    let (Some(g),Some(v))=(game,volume) else{
        repair_text(ui,f,y,width,t!("The original game library is unavailable. Reconnect its drive or mount the microSD card, then rescan libraries."));
        if repair_row(bp,ui,f,y,width,open,t!("Rescan libraries"),allowed){ f.actions.push(extensions::Action::ReloadLocal); }
        return true;
    };
    if bp.manage.repair.is_none(){
        if repair_row(bp,ui,f,y,width,open,t!("Review exact repair files"),allowed){
            let mut panel=RepairPanel{owner,game:g,volume:v,progress:Default::default(),rx:None,plan:None,
                confirming:false,approved:false,failed:false,fresh:true,page:0};
            panel.audit(f.app.local.steam_root.clone(),ui.ctx().clone());
            bp.manage.repair=Some(panel);ui.ctx().request_repaint();
        }
        return false;
    }
    let mut panel=bp.manage.repair.take().unwrap();
    panel.poll();let fresh=std::mem::take(&mut panel.fresh);
    let cancel=Id::unique(("bp-repair-cancel",id));
    if fresh {begin_fresh_confirm_focus(&mut bp.focus,ui,cancel,&mut bp.preferred);}
    repair_text(ui,f,y,width,&format!("{} · {}",panel.game.library.display(),panel.game.install_dir.display()));
    if repair_row(bp,ui,f,y,width,cancel,if panel.approved{t!("Done")}else{t!("Cancel")},!fresh){
        bp.focus.current=Some(open);bp.focus.pause_frame();return true;
    }
    if panel.rx.is_some(){repair_text(ui,f,y,width,t!("Checking…"));}
    else if panel.failed{repair_text(ui,f,y,width,t!("No complete repair file list is available. Recheck storage and verify again."));}
    else if let Some(plan)=panel.plan.as_ref(){
        let files=plan.files();
        let page=RepairPage::for_count(files.len(), panel.page);
        repair_text(ui,f,y,width,&repair_list_caption(files.len(), page));
        if let Some(page)=page {
            for (path,state) in files.iter().skip(page.index*REPAIR_FILES_PER_PAGE).take(REPAIR_FILES_PER_PAGE) {
                let kind=match state {RepairFileState::Missing=>t!("Missing"),RepairFileState::DamagedKeepOriginal=>t!("Damaged file (original kept)"),
                    RepairFileState::Protected=>t!("Protected file (not changed)")};
                repair_text(ui,f,y,width,&format!("{kind}: {path}"));
            }
            if let Some(previous)=page.previous()
                && repair_row(bp,ui,f,y,width,open.with("prev"),t!("Previous"),!fresh) {panel.page=previous;}
            if let Some(next)=page.next()
                && repair_row(bp,ui,f,y,width,open.with("next"),t!("Next"),!fresh) {panel.page=next;}
            if panel.approved {repair_text(ui,f,y,width,t!("Repair plan confirmed. File-scoped downloads are unavailable; no files were changed."));}
            else if page.next().is_none() && repair_row(bp,ui,f,y,width,open.with("confirm"),t!("Confirm this file list (no changes)"),!fresh){
                panel.confirming=true;panel.audit(f.app.local.steam_root.clone(),ui.ctx().clone());
                panel.fresh=true;ui.ctx().request_repaint();
            }
        }
    }
    bp.manage.repair=Some(panel);true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m29yg_repair_review_clipped_rows_and_empty_paging() {
        for scale in [1.0, 1.5] {
            let clip = Rect::from_min_size(pos2(16.0, 20.0), vec2(310.0, 180.0));
            let open = repair_action_rect(16.0, 20.0, 310.0, scale);
            let confirm = repair_action_rect(16.0, clip.bottom() - retirement_row_height(scale), 310.0, scale);
            for row in [open, confirm] {
                assert!(install_row_fully_visible(row, clip));
                assert!(!install_row_fully_visible(row.translate(vec2(0.25, 0.0)), clip));
            }
            assert!(!install_row_fully_visible(open.translate(vec2(0.0, -0.25)), clip));
            assert!(!install_row_fully_visible(confirm.translate(vec2(0.0, 0.25)), clip));
        }

        let empty = RepairPage::for_count(0, 0);
        assert!(empty.is_none(), "no confirmable page for an empty list");
        let caption = repair_list_caption(0, empty);
        assert_eq!(caption, t!("No complete repair file list is available. Recheck storage and verify again.").to_string());
        assert!(!caption.contains("1/0"));
        let first = RepairPage::for_count(17, 0).unwrap();
        let second = RepairPage::for_count(17, first.next().unwrap()).unwrap();
        let last = RepairPage::for_count(17, second.next().unwrap()).unwrap();
        assert_eq!(first.previous(), None);
        assert_eq!(second.previous(), Some(0));
        assert_eq!(last.previous(), Some(1));
        assert_eq!(last.next(), None, "confirm belongs only to the last nonempty page");
        assert_eq!(repair_list_caption(17, Some(last)), "3/3 · 17");
        assert_eq!(RepairPage::for_count(17, usize::MAX), Some(last));
    }

    #[test]
    fn m29yg_repair_back_closes_panel_and_preserves_opener_focus() {
        let (copy, game) = w30_verify_fixture(3);
        let progress = Arc::new(local::manage::Progress::default());
        let mut manage = ManageState::default();
        manage.repair = Some(RepairPanel { owner: copy.owner, game, volume: copy.volume,
            progress: progress.clone(), rx: None, plan: None, confirming: false, approved: false,
            failed: false, fresh: false, page: 2 });
        let opener = Id::unique(("bp-repair-audit", copy.app));
        let mut focus = Focus::default();
        focus.current = Some(opener.with("confirm"));
        focus.by_pointer = true;

        // The production Press::B route calls this inline consumer before page Back.
        assert!(manage.cancel_inline_confirm(&mut focus));
        assert!(manage.repair.is_none());
        assert!(progress.cancel.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(focus.current, Some(opener));
        assert!(!focus.by_pointer);
        assert!(!focus.take_press());
    }

    fn w30_verify_fixture(mount: u64) -> (IntegrityCopy, model::InstalledGame) {
        let volume = serde_json::from_value(serde_json::json!({
            "root":"/synthetic-library","canonical":"/synthetic-library","boot":"fixture",
            "mount":mount,"unique_mount":mount,"mount_point":"/synthetic-library",
            "device":1,"root_inode":2,"apps_inode":3,"apps_device":1
        })).unwrap();
        let game = model::InstalledGame {
            app_id: 42, name: "synthetic".into(), library: "/synthetic-library".into(),
            install_dir: "/synthetic-library/steamapps/common/synthetic".into(),
            size_on_disk: 400, last_updated: Some(1), last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
        };
        let copy = IntegrityCopy { owner: 7, epoch: 11, app: game.app_id, library: game.library.clone(),
            install_dir: game.install_dir.clone(), updated: game.last_updated, state: game.state, volume };
        (copy, game)
    }

    fn m34e_local_copy_views() -> (IntegrityView, IntegrityView) {
        let (a, _) = w30_verify_fixture(3);
        let mut b = a.clone();
        b.library = "/other-synthetic-library".into();
        b.install_dir = b.library.join("steamapps/common/synthetic");
        b.volume = install_media_fixture("/other-synthetic-library", "/other-synthetic-library", 4);
        let other = IntegrityView { copy: a, title: "A".into(), status: "waiting".into(),
            fraction: None, ticket: None, can_start: false, can_cancel: false, has_job: true,
            activity: IntegrityActivity::Waiting };
        let selected = IntegrityView { copy: b, title: "B".into(), status: "unavailable".into(),
            fraction: None, ticket: None, can_start: false, can_cancel: false, has_job: false,
            activity: IntegrityActivity::Idle };
        (other, selected)
    }

    #[test]
    fn m34e_properties_other_copy_waiting_is_status_only_and_current() {
        use IntegrityActivity as A;
        use PropertiesOtherCopyActivity as O;
        let (a, b) = m34e_local_copy_views();
        let project = |candidate: &IntegrityView| other_copy_activity(&b, &[candidate.clone(), b.clone()]);
        assert_eq!(project(&a), Some(O::Waiting));
        assert!(properties_integrity_intent(&b, true, true).is_none());
        assert!(!b.has_job && b.ticket.is_none() && b.fraction.is_none() && !b.can_cancel);

        // The actual status discriminator consumes worker proof separately
        // from a waiting request; no test constructs a fake actor ticket.
        assert_eq!(observed_other_copy_activity(A::Waiting, false, true), Some(O::Waiting));
        assert_eq!(observed_other_copy_activity(A::Running, true, false), Some(O::WorkerActive));
        assert_eq!(observed_other_copy_activity(A::CancelSent, true, false), Some(O::WorkerActive));
        assert_eq!(observed_other_copy_activity(A::Cancelling, true, false), Some(O::WorkerActive));
        assert_eq!(observed_other_copy_activity(A::Idle, true, false), None);
        assert_eq!(observed_other_copy_activity(A::Waiting, false, false), None);
        let mut stale = a.clone();
        stale.activity = A::Running; // no accepted ticket: cannot qualify
        assert_eq!(project(&stale), None);
        stale.activity = A::Idle; // rejected or terminal, no active job
        assert_eq!(project(&stale), None);
        stale = a.clone(); stale.copy.owner += 1; assert_eq!(project(&stale), None);
        stale = a.clone(); stale.copy.epoch += 1; assert_eq!(project(&stale), None);
        stale = a.clone(); stale.copy.app += 1; assert_eq!(project(&stale), None);
        stale = a.clone(); stale.copy = b.copy.clone();
        stale.copy.volume = install_media_fixture("/other-synthetic-library", "/other-synthetic-library", 99);
        assert_eq!(project(&stale), None, "same path remount is not another installation");
        assert_eq!(other_copy_activity(&b, &[b.clone()]), None, "A vanished");
        assert_eq!(other_copy_activity(&b, &[a.clone()]), None, "B vanished");
        assert_eq!(other_copy_activity(&b, &[a.clone(), a.clone(), b.clone()]), None, "ambiguous A");
        assert_eq!(other_copy_activity(&b, &[a.clone(), b.clone(), b.clone()]), None, "ambiguous B");
        let mut ready = b.clone(); ready.can_start = true;
        assert_eq!(other_copy_activity(&ready, &[ready.clone()]), None);
        assert_eq!(properties_integrity_intent(&ready, true, true),
            Some(PropertiesIntegrityIntent::Start(ready.copy.clone(), None)));

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            assert_eq!(properties_integrity_block_reason(Some(&b), project(&a), lang), O::Waiting.label(lang));
            assert_ne!(O::Waiting.label(lang), O::WorkerActive.label(lang));
            assert_eq!(properties_integrity_block_reason(Some(&b), None, lang),
                t!("Verification unavailable", @lang lang));
            assert_eq!(properties_integrity_block_reason(None, Some(O::Waiting), lang),
                t!("Verification unavailable", @lang lang));
            let mut own = b.clone(); own.has_job = true; own.activity = A::Waiting;
            assert_eq!(other_copy_activity(&own, &[a.clone(), own.clone()]), None);
            assert_eq!(properties_integrity_block_reason(Some(&own), Some(O::Waiting), lang),
                t!("Waiting for verification acceptance", @lang lang));
            own.activity = A::Cancelling;
            assert_eq!(properties_integrity_block_reason(Some(&own), Some(O::WorkerActive), lang),
                t!("Cancelling verification", @lang lang));
        }
        assert_eq!(O::Waiting.label(i18n::Lang::English),
            "Another installation copy is waiting for verification acceptance.");
        // The DSH-approved locale is supplied by the cumulative locale lane.
        // Pin the exact key through the actual i18n route; don't hardcode a UI translation.
        assert_eq!(O::Waiting.label(i18n::Lang::SimplifiedChinese),
            t!("Another installation copy is waiting for verification acceptance.", @lang i18n::Lang::SimplifiedChinese));
    }

    #[test]
    fn m34e_properties_other_copy_waiting_retires_input_before_reentry() {
        use crate::bigpicture::focus::Place;
        let (_a, blocked) = m34e_local_copy_views();
        let mut ready = blocked.clone();
        ready.can_start = true;
        let start = properties_integrity_intent(&ready, true, true).unwrap();
        let denied = properties_integrity_intent(&blocked, true, true);
        for scale in [1.42_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut bp = BigPicture::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0));
            let rect = Rect::from_min_size(pos2(80.0, 100.0), vec2(340.0, 55.0) * scale);
            let clipped = Rect::from_min_max(pos2(0.0, rect.top()+15.0), screen.max);
            let row = Id::unique("m34e-local-copy-verify");
            let shown = Id::new(("local-copy-B", scale.to_bits()));
            let mut frame = 0u64;
            let mut draw = |intent: Option<&PropertiesIntegrityIntent>, clip: Rect, press: bool, presentation: Option<Id>| {
                frame += 1;
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                    time: Some(frame as f64/60.0), ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    bp.focus.current = Some(row);
                    bp.recording_fresh_a = press;
                    bp.focus.begin(ui, None, press);
                    let controller_before = bp.focus.controller_press_on(row);
                    let hit = bp.focus.item(ui, row, rect, clip, Place::Page);
                    result = Some(properties_integrity_permitted(&bp, ui, intent, presentation,
                        row, rect, clip, hit.activated, controller_before, true));
                });
                textures.finish(&mut out);
                result.unwrap()
            };
            assert!(!draw(Some(&start), screen, false, Some(shown))); // arm old ready B
            for _ in 0..3 {
                assert!(!draw(denied.as_ref(), screen, true, Some(shown))); // A awaiting acceptance
            }
            assert!(!draw(denied.as_ref(), screen, true, None)); // Back/retired presentation
            assert!(!draw(Some(&start), clipped, true, Some(shown))); // clipped re-entry
            assert!(!draw(Some(&start), screen, true, Some(shown)), "blocked B cannot inherit old receipt");
            assert!(!draw(Some(&start), screen, false, Some(shown)));
            assert!(draw(Some(&start), screen, true, Some(shown)), "new visible neutral then fresh A");
        }
    }

    #[test]
    fn w30_properties_verify_copy_proof_rejects_same_path_remount_owner_epoch_and_update() {
        let (copy, game) = w30_verify_fixture(3);
        let (other_volume, _) = w30_verify_fixture(4);
        assert!(integrity_copy_matches(&copy, &game, 7, 11, &copy.volume));
        assert!(!integrity_copy_matches(&copy, &game, 7, 11, &other_volume.volume));
        assert!(!integrity_copy_matches(&copy, &game, 0, 11, &copy.volume));
        assert!(!integrity_copy_matches(&copy, &game, 8, 11, &copy.volume));
        assert!(!integrity_copy_matches(&copy, &game, 7, 12, &copy.volume));
        let mut changed = game.clone();
        changed.install_dir = "/synthetic-library/steamapps/common/another".into();
        assert!(!integrity_copy_matches(&copy, &changed, 7, 11, &copy.volume));
        changed = game.clone();
        changed.library = "/another-library".into();
        assert!(!integrity_copy_matches(&copy, &changed, 7, 11, &copy.volume));
        changed = game.clone();
        changed.last_updated = Some(2);
        assert!(!integrity_copy_matches(&copy, &changed, 7, 11, &copy.volume));
        assert!(!integrity_selected_copy_matches(&game, &changed));
        changed = game.clone();
        changed.state = model::InstallState::UpdateRequired;
        assert!(!integrity_copy_matches(&copy, &changed, 7, 11, &copy.volume));
        changed = game.clone();
        changed.size_on_disk += 1;
        assert!(!integrity_selected_copy_matches(&game, &changed));
    }

    #[test]
    fn w30_properties_verify_action_stamp_retires_old_ticket_visit_geometry_and_copy() {
        let (copy, _) = w30_verify_fixture(3);
        let (remounted, _) = w30_verify_fixture(4);
        let rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(500.0, 60.0));
        let stamp = PropertiesIntegrityStamp { action: PropertiesIntegrityIntent::Cancel(copy.clone(), 7u64),
            presentation: Id::new("first-presentation"), visit: (1, 2),
            control: Id::new("synthetic-verify"), rect, clip: rect };
        assert!(stamp.continues(10, 11, &stamp));
        assert!(!stamp.continues(10, 12, &stamp));
        let reflow = PropertiesIntegrityStamp { presentation: stamp.presentation.with("new-dpr"),
            ..stamp.clone() };
        assert!(!stamp.continues(10, 11, &reflow));
        assert!(reflow.continues(11, 12, &reflow));
        let mut changed = stamp.clone();
        changed.action = PropertiesIntegrityIntent::Cancel(copy.clone(), 8);
        assert!(changed != stamp);
        changed.action = PropertiesIntegrityIntent::Start(copy.clone(), Some(7));
        assert!(changed != stamp);
        changed.action = PropertiesIntegrityIntent::Cancel(remounted, 7);
        assert!(changed != stamp);
        changed = stamp.clone();
        changed.visit.0 += 1;
        assert!(changed != stamp);
        changed = stamp.clone();
        changed.clip = rect.shrink(1.0);
        assert!(changed != stamp);
    }

    #[test]
    fn w30_properties_verify_rejection_and_unknown_total_have_no_fabricated_ticket() {
        let (copy, _) = w30_verify_fixture(3);
        let mut row = IntegrityView { copy: copy.clone(), title: "synthetic".into(),
            status: "rejected".into(), fraction: None, ticket: None,
            can_start: true, can_cancel: false, has_job: true,
            activity: crate::builtin::downloads::IntegrityActivity::Idle };
        assert_eq!(properties_integrity_intent(&row, true, true),
            Some(PropertiesIntegrityIntent::Start(copy, None)));
        assert_eq!(row.status, "rejected");
        assert_eq!(row.fraction, None);
        assert!(properties_integrity_intent(&row, false, true).is_none());
        row.status = "waiting, total unknown".into();
        row.can_start = false;
        assert!(properties_integrity_intent(&row, true, true).is_none());
        row.can_cancel = true;
        assert!(properties_integrity_intent(&row, true, true).is_none());
        assert_eq!(row.fraction, None);
    }


    #[test]
    fn w52_secondary_retirement_rejects_same_name_replacement_or_another_visit() {
        let (copy, _) = w30_verify_fixture(3);
        let (new_mount, _) = w30_verify_fixture(9);
        let rect = Rect::from_min_size(pos2(40.0, 120.0), vec2(400.0, 81.0));
        let target = SecondaryRetirementTarget { copy, visit: (2, 90), inventory: 4, rect, clip: rect.expand(4.0) };
        let prior = SecondaryRetirementShown { frame: 8, target: target.clone(), focused: true, down: None };
        assert!(secondary_retirement_continuous(Some(&prior), 9, &target));
        assert!(!secondary_retirement_continuous(Some(&prior), 10, &target));
        for changed in [
            SecondaryRetirementTarget { visit: (3, 90), ..target.clone() },
            SecondaryRetirementTarget { inventory: 5, ..target.clone() },
            SecondaryRetirementTarget { copy: IntegrityCopy { volume: new_mount.volume, ..target.copy.clone() }, ..target.clone() },
            SecondaryRetirementTarget { copy: IntegrityCopy { library: "/fixture/other/SteamLibrary".into(),
                install_dir: "/fixture/other/SteamLibrary/steamapps/common/synthetic".into(), ..target.copy.clone() }, ..target.clone() },
            SecondaryRetirementTarget { copy: IntegrityCopy { app: 43, ..target.copy.clone() }, ..target.clone() },
            SecondaryRetirementTarget { clip: rect.shrink(1.0), ..target.clone() },
        ] {
            assert!(!secondary_retirement_continuous(Some(&prior), 9, &changed));
        }
        assert!(!secondary_retirement_continuous(None, 9, &target));
    }

    #[test]
    fn w52_retirement_readback_requires_new_inventory_and_matching_residue_revision() {
        let t=Instant::now();
        let scan=RetirementScan{baseline:8,since:t};
        assert!(!scan.observed(8));
        assert!(scan.observed(9));
        assert!(!scan.expired(t+Duration::from_secs(19)));
        assert!(scan.expired(t+Duration::from_secs(20)));
        let a=(PathBuf::from("/a"),PathBuf::from("/a/common/game"));
        let b=(PathBuf::from("/b"),PathBuf::from("/b/common/game"));
        let before=vec![a.clone(),b.clone()];
        let after=vec![b.clone()];
        for (checked,current,complete,manifest,dir,expected) in [
            (9,9,true,false,false,true),(8,9,true,false,false,false),
            (9,9,false,false,false,false),(9,9,true,true,false,false),(9,9,true,false,true,false),
        ] {
            assert_eq!(retirement_readback_matches(checked,current,complete,
                (&a.0,&a.1),&before,&after,manifest,dir),expected);
        }
        assert!(!retirement_readback_matches(9,9,true,(&a.0,&a.1),&before,&vec![],false,false));
        assert!(!retirement_owner_matches(7,11,7,12,true));
        assert!(!retirement_owner_matches(7,11,8,11,true));
        assert!(!retirement_owner_matches(7,11,7,11,false));
        assert!(retirement_owner_matches(7,11,7,11,true));
    }

    #[test]
    fn w52_retirement_journal_owns_original_receiver_after_view_reset() {
        let (copy,game)=w30_verify_fixture(3);
        let (tx,rx)=std::sync::mpsc::channel();
        let ctx=egui::Context::default();
        let panel=RetirePanel{owner:copy.owner,epoch:copy.epoch,visit:(1,1),
            before:vec![(game.library.clone(),game.install_dir.clone())],
            before_volumes:vec![(game.library.clone(),copy.volume.clone())],
            game,volume:copy.volume,state:Retirement::Running(rx),fresh:true,
            dispatched:true,hidden_visit:Some((1,1)),disclosure:RetirementDisclosure::default()};
        stash_retirement(&ctx,panel);
        let _reset=ManageState::default();
        tx.send(Ok(PathBuf::from("/synthetic-retained"))).unwrap();
        let journal=retirement_journal(&ctx);
        let mut rows=journal.lock().unwrap();
        assert_eq!(rows.len(),1);
        let parked=rows.pop().unwrap();
        assert!(parked.committed());
        assert_eq!(parked.hidden_visit,Some((1,1)));
        assert_eq!(parked.owner,7);
        assert_eq!(parked.epoch,11);
        let Retirement::Running(rx)=parked.state else {panic!("original receiver lost")};
        assert_eq!(rx.try_recv().unwrap().unwrap(),PathBuf::from("/synthetic-retained"));
        // No actual worker, local scan, or retain/unregister invoked.
    }

    #[test]
    fn w52_retirement_controller_disclosure_pages_and_fresh_scope() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let a=PathBuf::from(format!("/fixture/{}/middle-A/{}/tail","prefix".repeat(20),"suffix".repeat(20)));
        let b=PathBuf::from(format!("/fixture/{}/middle-B/{}/tail","prefix".repeat(20),"suffix".repeat(20)));
        assert_ne!(retirement_display_path(&a),retirement_display_path(&b));
        assert!(!retirement_display_path(Path::new("/fixture/a\nb\u{202e}c")).contains('\n'));
        for scale in [1.0,1.25,1.42,1.5] {
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let body=Rect::from_min_size(pos2(0.0,0.0),vec2(220.0*scale,58.0*scale));
                let job=retirement_disclosure_job(retirement_display_path(&a),
                    w::font(17.0*scale),egui::Color32::WHITE,body.width());
                assert!(!job.round_output_to_gui && job.wrap.break_anywhere);
                assert_eq!(job.effective_wrap_width(),body.width());
                let galley=ui.painter().layout_job(job);
                assert!(!galley.elided);
                assert_eq!(galley.job.text,retirement_display_path(&a));
                assert_eq!(galley.rows.iter().map(|row|row.glyphs.len()).sum::<usize>(),
                    galley.job.text.chars().count());
                // A genuinely too-narrow clip still rejects the same galley;
                // no relaxation of the existing full-row bounds.
                let narrow=Rect::from_min_size(body.min,vec2(1.0,body.height()));
                assert!(retirement_disclosure_pages(&galley,narrow).is_empty());
                let pages=retirement_disclosure_pages(&galley,body);
                assert!(pages.len()>1);
                assert_eq!(pages.first().unwrap().0,galley.rows.first().unwrap().rect().top());
                assert_eq!(pages.last().unwrap().1,galley.rows.last().unwrap().rect().bottom());
                assert!(pages.iter().all(|(a,b)| b-a<=body.height()+0.01));
                assert!(galley.rows.iter().all(|row| pages.iter().any(|(a,b)|
                    row.rect().top()>=*a-0.01 && row.rect().bottom()<=*b+0.01)));
                let p=Id::new((scale.to_bits(),&a));
                let mut d=RetirementDisclosure::default();
                let mut frame=1;
                for page in 0..pages.len() {
                    assert!(!d.present(p,pages.len(),frame,true));
                    assert!(!d.present(p,pages.len(),frame+1,true));
                    if page+1<pages.len(){d.next();}
                    frame+=2;
                }
                assert!(d.present(p,pages.len(),frame,true));
                assert!(!d.present(Id::new((scale.to_bits(),&b)),pages.len(),frame+1,true));
                assert!(!d.present(p,pages.len(),frame+2,false));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_secondary_retirement_long_paths_leave_clear_actions_at_150_percent() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let path = format!("/run/media/fixture/{}/SteamLibrary/steamapps/common/unique-tail", "same-name/".repeat(25));
        let fp = Rect::from_min_size(pos2(0.0,0.0),vec2(930.0,470.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(fp), ..Default::default() }, |ui| {
            for s in [1.0, 1.5] {
                let width = 520.0;
                let x = 46.0;
                let y = 90.0;
                let clip = Rect::from_min_size(pos2(20.0,24.0), vec2(600.0,410.0));
                let p = ui.painter().with_clip_rect(clip);
                let abbreviated = install_title_for_width(&p, &path, w::font(17.0*s), width);
                assert!(abbreviated.contains('…') && abbreviated.ends_with("unique-tail"));
                let bottom = retirement_copy_path_at(ui, &p, x, y, width, s, egui::Color32::WHITE,
                    Id::new(("w52-path", s.to_bits())), &path);
                let second = retirement_copy_path_at(ui, &p, x, bottom, width, s, egui::Color32::WHITE,
                    Id::new(("w52-manifest", s.to_bits())), &path);
                let footer = retirement_footer_top(clip,s,2);
                assert!(second < footer);
                assert!(retirement_affirmative_ready(true,clip,x,footer,width,s));
                assert!(retirement_affirmative_ready(true,clip,x,footer+retirement_row_height(s)+6.0*s,width,s));
                assert!(!retirement_affirmative_ready(true,clip,x,clip.bottom()-1.0,width,s));
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w112_retirement_d01_requires_presented_ready_row_and_unclipped_geometry() {
        use super::super::super::steam_ui::modals::zoo;
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx,true);
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(960.0,540.0));
        let card=Rect::from_center_size(screen.center(),vec2(500.0,220.0));
        let id=Id::new("retire-fixture-positive");
        let mut focus=Focus::default();
        let mut run=|time,phase,press,clip_row| {
            let mut accepted=false;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),time:Some(time),focused:true,..Default::default()},|ui| {
                let (shown,_,guard)=zoo::paint_d01_entrance_gated(ui,screen,card,1.0,true,Id::new(("synthetic-phase",phase)),true,1.0);
                let x=shown.left()+24.0; let y=shown.top()+100.0; let w=shown.width()-48.0;
                let rect=Rect::from_min_size(pos2(x,y),vec2(w,54.0));
                focus.current=Some(id); focus.begin(ui,None,press);
                let hit=focus.item(ui,id,rect,screen,Place::Page);
                let clip=if clip_row {Rect::from_min_max(shown.min,pos2(shown.right(),y+10.0))} else {shown};
                accepted=hit.activated && retirement_affirmative_ready(guard.confirmation_allowed(),clip,x,y,w,1.0);
                if !guard.confirmation_allowed(){focus.take_press();}
            });
            textures.finish(&mut out);
            accepted
        };
        assert!(!run(1.0,0,true,false));
        run(1.016,0,false,false); run(1.032,0,false,false);
        assert!(!run(1.048,1,true,false),"new Ready phase cannot inherit Loading review");
        assert!(!run(1.064,1,false,false),"no replay");
        assert!(!run(1.08,1,true,true),"clipped target");
        assert!(run(1.096,1,true,false),"fresh affirmative after correct review");
    }

    #[test]
    fn inline_confirm_fresh_rows_survive_shared_page_end_and_next_direction() {
        use super::super::super::focus::Dir;
        for (cancel, confirm) in [
            (Id::unique(("bp-manage-uninst-cancel", 553420u32)), Id::unique(("bp-manage-uninst-cancel", 553420u32)).with("retain")),
            (Id::unique(("bp-repair-cancel", 553420u32)), Id::unique(("bp-repair-audit", 553420u32)).with("confirm")),
        ] {
            for height in [44.0, 54.0] {
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen=Rect::from_min_size(pos2(0.,0.),vec2(480.,300.));
                let old=Id::unique("old-management-row");
                let old_right=Id::unique("old-management-right");
                let bar=Id::unique("top-bar");
                let cancel_rect=Rect::from_min_size(pos2(24.,90.),vec2(432.,height));
                let confirm_rect=cancel_rect.translate(vec2(0.,height+6.));
                let bar_rect=Rect::from_min_size(pos2(200.,10.),vec2(80.,40.));
                let mut focus=Focus::default();
                focus.current=Some(old);
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(1.),..Default::default()},|ui|{
                    focus.begin(ui,None,false);
                    focus.item(ui,old,Rect::from_min_size(pos2(24.,90.),vec2(90.,height)),screen,Place::Page);
                    focus.item(ui,old_right,Rect::from_min_size(pos2(140.,90.),vec2(90.,height)),screen,Place::Page);
                    focus.item(ui,bar,bar_rect,screen,Place::Bar);
                    focus.end(&[old],bar);
                });
                textures.finish(&mut out);
                let mut preferred=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(2.),..Default::default()},|ui|{
                    // An input on the opening frame must not become an activation.
                    focus.begin(ui,Some(Dir::Right),true);
                    begin_fresh_confirm_focus(&mut focus,ui,cancel,&mut preferred);
                    let hit=focus.item(ui,cancel,cancel_rect,screen,Place::Page);
                    assert!(hit.focused);
                    assert!(!hit.activated);
                    assert!(!focus.item(ui,confirm,confirm_rect,screen,Place::Page).activated);
                    focus.item(ui,bar,bar_rect,screen,Place::Bar);
                    assert_eq!(preferred,Some(cancel));
                    focus.end(&[preferred.unwrap()],bar);
                    assert_eq!(focus.focused(),Some((cancel_rect,Place::Page)));
                });
                textures.finish(&mut out);
                // Compact rows wrap Right/Left; full-height rows stay on the
                // same column and move Down/Up. Neither may see retired IDs.
                let sequence=if height<=52.0 {
                    [(Dir::Right,confirm),(Dir::Left,cancel),(Dir::Down,confirm),(Dir::Up,cancel)]
                } else {
                    [(Dir::Right,cancel),(Dir::Left,cancel),(Dir::Down,confirm),(Dir::Up,cancel)]
                };
                for (i,(dir,expected)) in sequence.into_iter().enumerate() {
                    let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(3.+i as f64),..Default::default()},|ui|{
                        focus.begin(ui,Some(dir),false);
                        assert_eq!(focus.current,Some(expected),"first direction must use the confirm rows, not retired page geometry");
                        let cancel_hit=focus.item(ui,cancel,cancel_rect,screen,Place::Page);
                        let confirm_hit=focus.item(ui,confirm,confirm_rect,screen,Place::Page);
                        assert_eq!(cancel_hit.focused,expected==cancel);
                        assert_eq!(confirm_hit.focused,expected==confirm);
                        assert!(!cancel_hit.activated&&!confirm_hit.activated);
                        focus.item(ui,bar,bar_rect,screen,Place::Bar);
                        focus.end(&[cancel],bar);
                        assert_eq!(focus.current,Some(expected));
                        assert!(focus.focused().is_some());
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn g02a_05_missing_removable_drive_never_falls_back_to_internal_and_recovers_after_remount() {
        fn fixture(path: &str, mount: u64) -> Probe {
            let id = serde_json::from_value(serde_json::json!({
                "root":path, "canonical":path, "boot":"fixture", "mount":mount,
                "unique_mount":mount, "mount_point":path, "device":1,
                "root_inode":2, "apps_inode":3, "apps_device":1
            })).unwrap();
            Ok((id, Space { available: 1 << 30, allocation_unit: 4096 }))
        }
        let sd = Path::new("/media/test/SD");
        let internal = Path::new("/internal");
        let mut choice = PathBuf::new();
        let mut picker = Picker::default();
        picker.select(&mut choice, sd, &fixture("/media/test/SD", 3));
        withdraw_unavailable_approval(&mut picker, &mut choice, None, false);
        assert!(!picker.marks_selected(&choice, sd, &fixture("/media/test/SD", 3)));
        let card = fixture("/media/test/SD", 4);
        assert_eq!(choice, sd);
        assert!(!picker.marks_selected(&choice, internal, &fixture("/internal", 2)));
        assert!(!picker.marks_selected(&choice, sd, &card));
        let key = Id::unique("remounted");
        let mut rows = Targets::default();
        rows.add(key, true, picker.marks_selected(&choice, sd, &card));
        assert_eq!(confirmation(rows.selected, true, false, "linux"), Location::Review);
        picker.select(&mut choice, sd, &card);
        rows.add(key, true, picker.marks_selected(&choice, sd, &card));
        assert!(matches!(confirmation(rows.selected, true, false, "linux"), Location::Stable(_)));
        assert!(!picker.marks_selected(&choice, sd, &fixture("/media/test/SD", 5)));

        // A different medium may take over the same path without an absent
        // entry; when the original returns its old approval must stay dead.
        withdraw_unavailable_approval(&mut picker, &mut choice, Some(&fixture("/media/test/SD", 5)), true);
        assert_eq!(choice, sd);
        assert!(!picker.marks_selected(&choice, sd, &card));
        picker.select(&mut choice, sd, &card);
        withdraw_unavailable_approval(&mut picker, &mut choice, Some(&card), true);
        assert!(picker.marks_selected(&choice, sd, &card));
        withdraw_unavailable_approval(&mut picker, &mut choice, Some(&card), false);
        assert!(!picker.marks_selected(&choice, sd, &card));
    }

    #[test]
    fn w52_move_queue_offline_recheck_does_not_arm_install() {
        let selected = Some(Id::new("fixture-exact-volume"));
        for (safe, online, pending, expect_install) in [
            (true, false, true, false),
            (true, true, true, false),
            (false, true, false, false),
            (true, true, false, true),
        ] {
            let (recheck, install) = install_location_actions(safe, online, pending);
            assert_eq!(recheck, safe);
            assert_eq!(install, expect_install);
            assert_eq!(
                matches!(confirmation(selected, install, false, "windows"), Location::Stable(_)),
                expect_install
            );
        }
    }

    #[test]
    fn w47_install_reconnect_waits_for_a_new_probe_and_only_restarts_once() {
        let visit = (7, 9, 11, 17);
        let mut online = InstallConnection::new(visit);
        assert!(!online.observe(true, true));
        assert!(!online.observe(false, false));
        assert!(online.needs_readback);
        assert!(!online.observe(true, false));
        assert!(online.needs_readback);
        assert!(online.observe(true, true));
        assert!(!online.needs_readback);
        assert!(!online.observe(true, true));
        assert!(!InstallConnection::new((7, 9, 12, 17)).observe(true, true));
    }

    #[test]
    fn w102_d01_install_qa_label_is_private_and_preserves_visible_row_and_selection() {
        use crate::bigpicture::qa_state;
        use crate::bigpicture::steam_ui::modals::zoo;
        let internal = Path::new("/synthetic-private/account-home/library");
        let additional = Path::new(r"Q:\synthetic-private\external\game-library");
        let key = Id::unique("install-qa-main");
        let external_key = Id::unique("install-qa-additional");
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(480., 260.));
        let row = Rect::from_min_size(pos2(10., 50.), vec2(450., 54.));
        let external_row = row.translate(vec2(0., 65.));
        let probe: Probe = Ok((serde_json::from_value(serde_json::json!({
            "root": internal, "canonical": internal, "boot": "fixture", "mount": 2,
            "unique_mount": 2, "mount_point": internal, "device": 1,
            "root_inode": 2, "apps_inode": 3, "apps_device": 1
        })).unwrap(), Space { available: 1 << 30, allocation_unit: 4096 }));
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        picker.select(&mut chosen, internal, &probe);
        assert!(picker.marks_selected(&chosen, internal, &probe));
        let title = format!("1 · {}", install_storage::destination(internal, internal, &probe));
        let external_title = format!("2 · {}", install_storage::destination(additional, internal, &Err(StorageError::Unavailable)));
        assert!(title.contains(&*internal.to_string_lossy()));
        assert!(external_title.contains(&*additional.to_string_lossy()));
        let main_label = install_location_qa_label(internal, internal, 0);
        let additional_label = install_location_qa_label(additional, internal, 1);
        assert_eq!(main_label, t!("Main library"));
        assert_eq!(additional_label, format!("{} #2", t!("Additional library")));
        for label in [&main_label, &additional_label] {
            assert!(!label.contains(['/', '\\', '@']));
            assert!(!label.contains("synthetic-private"));
        }

        // Both renders use the production D01 row painter with identical visible
        // text, focus geometry and selected state; only the QA registration differs.
        let draw = |capture: bool| {
            qa_state::begin_explicit_labels(capture);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            focus.current = Some(key);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.), ..Default::default() }, |ui| {
                focus.begin(ui, None, false);
                let hit = zoo::zoo_action_row(ui, &mut focus, key, row, screen, None, &title, "Ready", true, false, 1.);
                let ext = zoo::zoo_action_row(ui, &mut focus, external_key, external_row, screen, None, &external_title, "Unavailable", false, false, 1.);
                // Call the actual production registration in both frames, including QA disabled.
                record_install_location_qa(&hit, key, internal, internal, 0);
                record_install_location_qa(&ext, external_key, additional, internal, 1);
                assert!(hit.focused && !hit.activated);
                assert!(!ext.focused && !ext.activated);
                assert!(picker.marks_selected(&chosen, internal, &probe));
                assert!(!picker.marks_selected(&chosen, additional, &probe));
                let actual = qa_state::lookup_explicit_label(Some(key), hit.response.as_ref().unwrap().rect);
                let external_actual = qa_state::lookup_explicit_label(Some(external_key), ext.response.as_ref().unwrap().rect);
                assert_eq!(actual.as_deref(), capture.then_some(main_label.as_str()));
                assert_eq!(external_actual.as_deref(), capture.then_some(additional_label.as_str()));
                assert_eq!(focus.current, Some(key));
            });
            // Epaint requires consumers to clear texture delta even for synthetic frames.
            textures.finish(&mut out);
            qa_state::begin_explicit_labels(false);
            out.shapes
        };
        let off = draw(false);
        let on = draw(true);
        assert!(!off.is_empty());
        assert_eq!(off, on, "QA export cannot alter visible render output");
        assert_eq!(chosen, internal, "QA export must not select a different library");
    }

    #[test]
    fn m41v_install_reflow_rejects_focus_claim_and_keeps_next_down_live() {
        use egui::{Event, Modifiers, PointerButton};
        use crate::bigpicture::focus::Dir;
        let ids = [0, 1, 2].map(|i| Id::unique(("m41v target", i)));
        let pointer = pos2(120., 110.); // stationary inside the complete R1 in both layouts
        let button = |pressed| Event::PointerButton {
            pos: pointer, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let roots = ["/__m41v__/R0", "/__m41v__/R1", "/__m41v__/R2"];
        let probes: [Probe; 3] = std::array::from_fn(|i| Ok((
            install_media_fixture(roots[i], roots[i], (31 + i) as u64),
            Space { available: 1 << 30, allocation_unit: 4096 },
        )));
        for dpr in [1.0, 1.5] {
            // Stable release / resized + immediately fresh tap / resized + independent D-pad.
            for (case, touch) in (0..3).flat_map(|case| [false, true].map(|touch| (case, touch))) {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                focus.current = Some(ids[0]);
                let mut prior = Vec::new();
                let mut picked = Vec::new();
                let mut picker = Picker::default();
                let mut chosen = PathBuf::new();
                picker.select(&mut chosen, Path::new(roots[0]), &probes[0]);
                let mut before = None;
                for n in 0..10 {
                    let contact = |pressed| {
                        let mut events = Vec::new();
                        if touch {
                            events.push(Event::Touch {
                                device_id: egui::TouchDeviceId(1), id: egui::TouchId(5),
                                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                                pos: pointer, force: None,
                            });
                        }
                        events.push(button(pressed));
                        events
                    };
                    let events = match (n, case) {
                        (1, _) => vec![Event::PointerMoved(pointer)],
                        (3, _) | (7, 1) => contact(true),
                        (6, _) | (8, 1) => contact(false),
                        _ => vec![],
                    };
                    let mut raw = egui::RawInput {
                        events, focused: true, time: Some(1.0 + n as f64 / 60.0),
                        screen_rect: Some(Rect::from_min_size(pos2(0.,0.), vec2(640.,480.))),
                        ..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(dpr);
                    let height = if case != 0 && n >= 4 { 162. } else { 288. };
                    let list = Rect::from_min_size(pos2(28., 24.), vec2(390., height));
                    let mut observed = None;
                    let mut retained = Vec::new();
                    let mut out = ctx.run_ui(raw, |ui| {
                        focus.begin(ui, (case == 2 && n == 7).then_some(Dir::Down), case == 2 && n == 9);
                        install_location_list(ui, list, "m41v-location", |ui,y,width| {
                            let clip = ui.clip_rect().intersect(list);
                            for (index, key) in ids.into_iter().enumerate() {
                                let rect = Rect::from_min_size(pos2(list.left(), *y), vec2(width, 50.));
                                let mut row = InstallTargetRow { key, rect, clip, usable: true, contact: None };
                                let live = !focus.moved && !ui.ctx().will_discard();
                                let (same, released) = row.begin_contact(ui, &mut focus, &prior, live);
                                let hit = focus.item(ui,key,rect,clip,Place::Page);
                                let response = hit.response.as_ref();
                                let full = row.fully_revealed(&hit);
                                let clicked = response.is_some_and(|r| r.clicked());
                                if InstallTargetRow::accepts(&hit, full && same, released) {
                                    picker.select(&mut chosen, Path::new(roots[index]), &probes[index]);
                                    picked.push(key);
                                }
                                if key == ids[1] {
                                    observed = Some((row,full,clicked,hit.activated,
                                        response.is_some_and(|r| r.is_pointer_button_down_on())));
                                }
                                if full { retained.push(row); }
                                *y += 58.;
                            }
                            *y += 48.; // fits at 288pt, overflows the real inner scroll budget at 162pt
                        });
                    });
                    textures.finish(&mut out);
                    prior = retained;
                    let (row, full, clicked, activated, on_down) = observed.expect("actual R1 registration");
                    assert!(full && row.rect.contains(pointer), "R1 must remain a complete hit; DPR={dpr} step={n}");
                    if n == 3 {
                        assert!(on_down && row.contact.is_some());
                        assert_eq!(focus.current, Some(ids[0]));
                        before = Some(row);
                    }
                    if n == 6 {
                        assert!(clicked, "the real egui release reached the old id; otherwise this isn't the regression");
                        assert_eq!(row.same_presentation(before.unwrap()), case == 0);
                        assert_eq!(activated, case == 0, "stale pointer cannot claim Focus before selection");
                        assert_eq!(focus.current, Some(ids[if case == 0 { 1 } else { 0 }]));
                        let chosen_index = usize::from(case == 0);
                        assert_eq!(picked.len(), chosen_index);
                        assert!(picker.marks_selected(&chosen, Path::new(roots[chosen_index]), &probes[chosen_index]));
                    }
                    if case == 1 && n == 7 { assert!(on_down && row.contact.is_some(), "first fresh down is live"); }
                    if case == 1 && n == 8 {
                        assert!(clicked && activated);
                        assert_eq!(focus.current, Some(ids[1]));
                    }
                    if case == 2 && n == 7 {
                        assert_eq!(focus.current, Some(ids[1]), "Down steps from R0, not R1");
                        assert!(picked.is_empty() && picker.marks_selected(&chosen, Path::new(roots[0]), &probes[0]));
                    }
                }
                assert_eq!(picked, vec![ids[1]], "one fresh pointer or controller selection");
                assert!(picker.marks_selected(&chosen, Path::new(roots[1]), &probes[1]));
            }
        }
    }

    #[test]
    fn w52_install_choice_requires_retained_geometry_and_original_contact() {
        use egui::{Event, Modifiers, PointerButton};

        let rect = Rect::from_min_size(pos2(20.0, 34.0), vec2(280.0, 54.0));
        let clip = Rect::from_min_max(pos2(0.0, 10.0), pos2(360.0, 160.0));
        let row = InstallTargetRow { key: Id::new("sd-original"), rect, clip, usable: true, contact: None };
        let click = |pressed| Event::PointerButton {
            pos: rect.center(), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let (contact, released) =
            crate::bigpicture::recording_contact_edges(&[click(true)], rect, None, true);
        assert!(contact.is_some() && !released);
        let down = InstallTargetRow { contact, ..row };
        assert!(row.same_presentation(down));
        let can_release = |current: InstallTargetRow, previous: Option<&InstallTargetRow>| {
            let previous = previous.filter(|old| old.same_presentation(current));
            crate::bigpicture::recording_contact_edges(
                &[click(false)], current.rect, previous.and_then(|old| old.contact), previous.is_some(),
            ).1
        };
        assert!(can_release(row, Some(&down)));
        assert!(!can_release(row, None));
        for changed in [
            InstallTargetRow { key: Id::new("sd-replacement"), ..row },
            InstallTargetRow { rect: rect.translate(vec2(1.0, 0.0)), ..row },
            InstallTargetRow { clip: clip.translate(vec2(0.0, 2.0)), ..row },
            InstallTargetRow { usable: false, ..row },
        ] {
            assert!(!can_release(changed, Some(&down)));
        }
        assert!(install_row_fully_visible(rect, clip));
        assert!(!install_row_fully_visible(rect, Rect::from_min_max(pos2(0.0, 76.0), clip.max)));
        assert!(install_input_allowed(true, 0, false));
        assert!(!install_input_allowed(true, 0, true));
        assert!(!install_input_allowed(true, 1, false));
        assert!(!install_input_allowed(false, 0, false));

        let batch = Arc::new(Results::new());
        let replacement = Arc::new(Results::new());
        let old = Seen {
            owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (11, 12, "windows", 64), frame: 11, first: 9,
            batch: Arc::downgrade(&batch), presented: Some(row.key), target_rows: vec![down].into(),
        };
        let fresh = |frame, visit, batch: &Arc<Results>| Seen {
            review: (11, visit, "windows", 64), frame, first: frame, batch: Arc::downgrade(batch),
            presented: None, target_rows: Arc::default(), ..old.clone()
        };
        let mut next = fresh(12, 12, &batch);
        next.follow(&old);
        assert!(can_release(row, next.target_rows.first()));
        for mut changed in [fresh(11, 12, &batch), fresh(13, 12, &batch),
            fresh(12, 13, &batch), fresh(12, 12, &replacement)]
        {
            changed.follow(&old);
            assert!(!can_release(row, changed.target_rows.first()));
        }
    }

    #[test]
    fn install_target_focus_does_not_substitute_another_drive() {
        let mut targets = Targets::default();
        let retry = Id::unique("retry");
        let locked = Id::unique("locked");
        let internal = Id::unique("internal");
        let card = Id::unique("card");
        assert_eq!(targets.preferred(false, retry), retry);
        targets.add(locked, false, false);
        targets.add(internal, true, false);
        assert_eq!(targets.preferred(false, retry), internal);
        assert_eq!(targets.preferred(true, retry), retry);
        targets.add(card, false, true);
        assert_eq!(targets.preferred(true, retry), card);
    }

    #[test]
    fn install_target_confirmation_is_bound_to_one_ready_selection() {
        let mut targets = Targets::default();
        let retry = Id::unique("retry");
        let card = Id::unique(("lib", 12, "card"));
        let replacement = Id::unique(("lib", 13, "card"));
        targets.add(card, false, true);
        targets.add(replacement, true, false);
        assert_eq!(confirmation(targets.selected, true, false, "linux"), Location::Review);
        let mut swapped = Targets::default();
        swapped.add(replacement, true, false);
        assert_eq!(swapped.preferred(true, retry), retry);
        assert_eq!(confirmation(swapped.selected, true, false, "linux"), Location::Review);
        targets.add(card, true, true);
        let ready = confirmation(targets.selected, true, false, "linux");
        assert!(matches!(ready, Location::Stable(_)));
        assert_eq!(confirmation(targets.selected, false, false, "linux"), Location::Review);
        assert_ne!(ready, confirmation(Some(replacement), true, false, "linux"));
        assert_ne!(ready, confirmation(Some(card), true, true, "linux"));
        assert_ne!(ready, confirmation(Some(card), true, false, "windows"));
    }

    #[test]
    fn w52_compact_install_footer_keeps_only_the_presented_exact_destination() {
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 160.0));
        let recheck = Rect::from_min_size(pos2(320.0, -62.0), vec2(150.0, 44.0));
        let install = Rect::from_min_size(pos2(16.0, 91.0), vec2(220.0, 69.0));
        assert!(install_row_fully_visible(install, viewport));
        let recheck_visible = install_row_fully_visible(recheck, viewport);
        assert!(!recheck_visible);
        let card = Id::new(("fixture-library", 9));
        let replaced = Id::new(("fixture-library", 10));
        let batch = Arc::new(Results::new());
        let old = Seen {
            owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (1, 4, "linux", 128 << 20),
            frame: 11, first: 9, batch: Arc::downgrade(&batch), presented: Some(card),
            target_rows: Arc::default(),
        };
        let mut now = Seen { frame: 12, first: 12, presented: None, ..old.clone() };
        now.follow(&old);
        let reviewed = reviewed_footer_target(Some(card), now.presented, true, recheck_visible);
        assert!(matches!(confirmation(reviewed, true, false, "linux"), Location::Stable(_)));
        assert_eq!(confirmation(reviewed, false, false, "linux"), Location::Review);
        assert_eq!(reviewed_footer_target(Some(card), now.presented, false, recheck_visible), None);
        assert_eq!(reviewed_footer_target(Some(replaced), now.presented, true, recheck_visible), None);
        assert_eq!(reviewed_footer_target(None, now.presented, true, recheck_visible), None);
        let new_batch = Arc::new(Results::new());
        let mut fresh = Seen { frame: 12, first: 12, batch: Arc::downgrade(&new_batch),
            presented: None, ..old.clone() };
        fresh.follow(&old);
        assert_eq!(reviewed_footer_target(Some(card), fresh.presented, true, recheck_visible), None);
    }

    #[test]
    fn install_target_requires_a_visible_result_for_this_visit() {
        let a = Arc::new(Results::new());
        let b = Arc::new(Results::new());
        let seen = |owner, app, frame, rows| Seen {
            owner, app, estimate: CurrentInstallEstimate::default(), review: (4, 3, "windows", 0), frame, first: frame, batch: Arc::downgrade(rows), presented: None,
            target_rows: Arc::default(),
        };
        let old = seen(7, 42, 10, &a);
        let mut same = seen(7, 42, 11, &a);
        same.follow(&old);
        assert_eq!(same.first, 10);
        for mut other in [seen(8, 42, 11, &a), seen(7, 43, 11, &a), seen(7, 42, 11, &b), seen(7, 42, 15, &a)] {
            other.follow(&old);
            assert_eq!(other.first, other.frame);
        }
    }

    #[test]
    fn w37_install_review_revokes_the_presented_action_on_new_size_or_visit() {
        let batch = Arc::new(Results::new());
        let old = Seen {
            owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (1, 4, "windows", 0),
            frame: 10, first: 9, batch: Arc::downgrade(&batch), presented: None,
            target_rows: Arc::default(),
        };
        for review in [(1, 4, "windows", 1), (1, 5, "windows", 0),
                       (2, 4, "windows", 0), (1, 4, "linux", 0)] {
            let mut now = Seen { frame: 11, first: 11, review, ..old.clone() };
            now.follow(&old);
            assert_eq!(now.first, 11, "must present a new readout before acting");
        }
        let mut app = model::OwnedApp::default();
        let free = Space { available: 128 << 20, allocation_unit: 4096 };
        assert!(preflight_space(free, estimated_install_bytes(Some(&app), "windows")).is_ok());
        app.depots.push(model::DepotInfo {
            os: "windows".to_owned(),
            manifests: vec![("public".to_owned(), 1, 96 << 20)],
            ..Default::default()
        });
        assert_eq!(estimated_install_bytes(Some(&app), "linux"), 0);
        assert!(matches!(
            preflight_space(free, estimated_install_bytes(Some(&app), "windows")),
            Err(StorageError::Insufficient { .. })
        ));
    }

    #[test]
    fn w51_install_readout_tracks_current_estimate_capacity_and_remount_without_approval() {
        let root = Path::new("/synthetic/library");
        let probe = |mount, available| -> Probe {
            Ok((serde_json::from_value(serde_json::json!({
                "root": root, "canonical": root, "boot": "fixture", "mount": mount,
                "unique_mount": mount, "mount_point": root, "device": 1,
                "root_inode": 2, "apps_inode": 3, "apps_device": 1
            })).unwrap(), Space { available, allocation_unit: 4096 }))
        };
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        let initial = probe(2, 128 << 20);
        picker.select(&mut chosen, root, &initial);
        picker.rows.set(vec![(root.to_owned(), initial)]).unwrap();
        let mut app = model::OwnedApp::default();
        let first = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
        assert!(!first.ready && first.issue.as_deref() == Some(t!("Unknown")));
        assert_eq!(first.estimated_bytes, 0);
        assert_eq!(first.required_bytes, Some(INSTALL_MIN_SAFETY_MARGIN));
        assert_eq!(first.available_bytes, Some(128 << 20));
        app.depots.push(model::DepotInfo {
            os: "windows".to_owned(), manifests: vec![("public".to_owned(), 1, 96 << 20)],
            ..Default::default()
        });
        let need = install_required_bytes(96 << 20).unwrap();
        let enlarged = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
        assert!(!enlarged.ready && enlarged.issue.is_some());
        assert_eq!(enlarged.required_bytes, Some(need));
        assert_eq!(enlarged.available_bytes, Some(128 << 20));

        // Same proven volume may refresh its exact bytes. One byte short
        // is unavailable; a known shortfall revokes the old approval even if
        // a newer observation on that same physical volume recovers.
        let short = probe(2, need - 1);
        picker.rows = Arc::new(Results::new());
        picker.rows.set(vec![(root.to_owned(), short.clone())]).unwrap();
        let shortfall = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
        assert!(!shortfall.ready && shortfall.issue.is_some());
        assert_eq!(shortfall.available_bytes, Some(need - 1));
        withdraw_unavailable_approval(&mut picker, &mut chosen, Some(&short), shortfall.ready);
        let exact = probe(2, need);
        picker.rows = Arc::new(Results::new());
        picker.rows.set(vec![(root.to_owned(), exact.clone())]).unwrap();
        assert!(!install_location_readout(Some(&app), "windows", &picker, &chosen, false).ready);
        picker.select(&mut chosen, root, &exact);
        assert!(install_location_readout(Some(&app), "windows", &picker, &chosen, false).ready);
        let replacement = probe(3, need * 2);
        picker.rows = Arc::new(Results::new());
        picker.rows.set(vec![(root.to_owned(), replacement)]).unwrap();
        let changed = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
        assert!(!changed.ready && changed.issue.is_some());
        assert_eq!(changed.available_bytes, Some(need * 2));
        let incomplete = install_location_readout(Some(&app), "windows", &picker, &chosen, true);
        assert!(!incomplete.ready && incomplete.available_bytes.is_none());
        let exact=probe(2,need);
        picker.select(&mut chosen,root,&exact);
        picker.rows=Arc::new(Results::new());
        picker.rows.set(vec![(root.to_owned(),exact),(root.to_owned(),probe(4,need*2))]).unwrap();
        let duplicated=install_location_readout(Some(&app),"windows",&picker,&chosen,false);
        assert!(!duplicated.ready && duplicated.available_bytes.is_none());
        assert_eq!(duplicated.issue.as_deref(),Some(install_storage::message(StorageError::IdentityUnknown)));
    }

    #[test]
    fn w51_install_probe_age_is_bounded_per_result_cell_and_never_rearms_old_visit() {
        let at = Instant::now();
        let visit = (7, 8, 9, 42);
        let batch = Arc::new(Results::new());
        let pending = InstallProbeAge::observe(None, visit, &batch, at);
        assert!(pending.settled_at.is_none());
        // An outstanding slow read has its own finite age, never a second
        // automatic request. The real receipt can still win the one-shot cell.
        assert_eq!(pending.remaining(at + INSTALL_PROBE_TIMEOUT - Duration::from_secs(1)), Duration::from_secs(1));
        assert_eq!(pending.remaining(at + INSTALL_PROBE_TIMEOUT), Duration::ZERO);
        assert!(!pending.can_refresh_automatically(&batch));
        batch.set(Vec::new()).unwrap();
        let settled_at = at + INSTALL_PROBE_INTERVAL * 2;
        let ready = InstallProbeAge::observe(Some(pending), visit, &batch, settled_at);
        assert_eq!(ready.remaining(settled_at), INSTALL_PROBE_INTERVAL);
        let tick = InstallProbeAge::observe(Some(ready), visit, &batch,
            settled_at + Duration::from_secs(1));
        assert_eq!(tick.remaining(settled_at + INSTALL_PROBE_INTERVAL), Duration::ZERO);
        let revisited = InstallProbeAge::observe(Some(tick), (7,8,10,42), &batch, settled_at);
        assert_eq!(revisited.remaining(settled_at), Duration::ZERO);
        let other = Arc::new(Results::new());
        let fresh = InstallProbeAge::observe(Some(revisited), (7,8,10,42), &other, settled_at);
        assert!(fresh.settled_at.is_none() && !fresh.needs_refresh);
    }

    #[test]
    fn w52_install_pending_probe_expires_once_and_manual_replacement_is_bounded() {
        let at = Instant::now();
        let visit = (7, 8, 9, 42);
        let root = Path::new("/synthetic/library");
        let other = PathBuf::from("/synthetic/other");
        let known = [root.to_owned(), other.clone()];
        let initial: Probe = Ok((serde_json::from_value(serde_json::json!({
            "root": root, "canonical": root, "boot": "fixture", "mount": 2,
            "unique_mount": 2, "mount_point": root, "device": 1,
            "root_inode": 2, "apps_inode": 3, "apps_device": 1
        })).unwrap(), Space { available: 128 << 20, allocation_unit: 4096 }));
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        picker.select(&mut chosen, root, &initial);
        let old_worker = picker.rows.clone(); // simulated still-running worker
        let mut age = InstallProbeAge::observe(None, visit, &picker.rows, at);
        let early = at + INSTALL_PROBE_TIMEOUT - Duration::from_millis(1);
        assert!(!age.expire(&picker.rows, early, root, &known, &chosen));
        assert!(!age.can_recheck(&picker.rows));
        assert!(picker.rows.get().is_none());
        let expired_at = at + INSTALL_PROBE_TIMEOUT;
        age = InstallProbeAge::observe(Some(age), (7, 8, 10, 42), &picker.rows, early);
        assert!(age.expire(&picker.rows, expired_at, root, &known, &chosen));
        assert!(!age.expire(&picker.rows, expired_at + Duration::from_secs(1), root, &known, &chosen));
        let result = picker.rows.get().unwrap();
        assert_eq!(result.len(), 2);
        assert!(result.iter().all(|(_, probe)| matches!(probe, Err(StorageError::SpaceUnknown))));
        assert!(picker.checked(&chosen).is_err());
        let readout = install_location_readout(None, "windows", &picker, &chosen, false);
        assert!(!readout.ready && readout.available_bytes.is_none());
        withdraw_unavailable_approval(&mut picker, &mut chosen, None, false);
        assert_eq!(chosen.as_path(), root);
        assert!(!picker.marks_selected(&chosen, root, &initial));
        assert!(!age.can_refresh_automatically(&picker.rows));
        assert!(age.can_recheck(&picker.rows));
        let seen = Seen { owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (8,10,"windows",0),
            frame: 10, first: 10, batch: Arc::downgrade(&picker.rows),
            presented: None, target_rows: Arc::default() };
        assert!(age.permits_prepaint_recheck((7,8,10,42), &picker.rows, Some(&seen), 11));
        assert!(!age.permits_prepaint_recheck((7,8,10,42), &picker.rows, Some(&seen), 10));
        assert!(!age.permits_prepaint_recheck((7,8,10,42), &picker.rows, Some(&seen), 12));
        assert!(!age.permits_prepaint_recheck((7,9,10,42), &picker.rows, Some(&seen), 11));
        assert!(!age.permits_prepaint_recheck((7,8,10,42), &picker.rows, None, 11));

        // Recheck creates a distinct cell. A late old real result loses the
        // atomic settlement, and cannot reauthorize the replacement.
        picker.rows = Arc::new(Results::new());
        let retry_at = expired_at + Duration::from_secs(1);
        let mut retry = InstallProbeAge::observe(Some(age), visit, &picker.rows, retry_at);
        assert!(old_worker.set(vec![(root.to_owned(), initial.clone())]).is_err());
        assert!(picker.rows.get().is_none());
        assert!(!retry.can_recheck(&picker.rows));
        assert!(!retry.can_refresh_automatically(&picker.rows));
        assert!(!retry.permits_prepaint_recheck(visit, &picker.rows, Some(&seen), 11));
        let retry_worker = picker.rows.clone();
        let retry_expired = retry_at + INSTALL_PROBE_TIMEOUT;
        assert!(retry.expire(&picker.rows, retry_expired, root, &known, &chosen));
        assert!(!retry.can_recheck(&picker.rows), "two unresolved workers stop more manual replacements");
        assert!(!retry.can_refresh_automatically(&picker.rows));
        let retry_seen = Seen { owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (8,9,"windows",0),
            frame: 20, first: 20, batch: Arc::downgrade(&picker.rows),
            presented: None, target_rows: Arc::default() };
        assert!(!retry.permits_prepaint_recheck(visit, &picker.rows, Some(&retry_seen), 21));
        drop(old_worker);
        retry = InstallProbeAge::observe(Some(retry), visit, &picker.rows, retry_expired);
        assert!(retry.can_recheck(&picker.rows), "a drained old worker frees a manual slot");
        assert!(retry.permits_prepaint_recheck(visit, &picker.rows, Some(&retry_seen), 21));
        picker.rows = Arc::new(Results::new());
        let final_at = retry_expired + Duration::from_secs(1);
        let mut fresh = InstallProbeAge::observe(Some(retry), visit, &picker.rows, final_at);
        assert!(retry_worker.set(vec![(root.to_owned(), initial.clone())]).is_err());
        assert!(picker.rows.get().is_none());
        picker.rows.set(vec![(root.to_owned(), initial.clone()), (other, Err(StorageError::Unavailable))]).unwrap();
        assert!(!fresh.expire(&picker.rows, final_at + INSTALL_PROBE_TIMEOUT, root, &known, &chosen),
            "real current receipt already won; expiry cannot replace a healthy volume");
        fresh = InstallProbeAge::observe(Some(fresh), visit, &picker.rows, final_at + INSTALL_PROBE_TIMEOUT);
        assert!(!fresh.expired);
        let real = picker.rows.get().unwrap();
        assert!(real[0].1.is_ok() && real[1].1.is_err());
        assert!(!install_location_readout(None, "windows", &picker, &chosen, false).ready,
            "a real remount needs explicit fresh selection");
        let mut targets = Targets::default();
        let bad = Id::new("synthetic bad");
        let healthy = Id::new("synthetic healthy");
        targets.add(bad, false, false);
        targets.add(healthy, true, false);
        assert_eq!(targets.preferred(false, Id::new("synthetic recheck")), healthy);
        picker.select(&mut chosen, root, &initial);
        let unknown=install_location_readout(None, "windows", &picker, &chosen, false);
        assert!(!unknown.ready && unknown.issue.as_deref()==Some(t!("Unknown")));
        assert!(picker.checked(&chosen).is_ok(), "known volume remains readable");
    }

    #[test]
    fn w51_install_review_requires_presented_exact_target_after_batch_or_estimate_change() {
        let batch = Arc::new(Results::new());
        let replacement = Arc::new(Results::new());
        let chosen = Id::unique("synthetic-current-volume");
        let old = Seen { owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review: (11,12,"windows",64),
            frame: 10, first: 9, batch: Arc::downgrade(&batch), presented: Some(chosen), target_rows: Arc::default() };
        let fresh = |b: &Arc<Results>, review| Seen { owner: 7, app: 42, estimate: CurrentInstallEstimate::default(), review,
            frame: 11, first: 11, batch: Arc::downgrade(b), presented: None, target_rows: Arc::default() };
        let mut same = fresh(&batch, old.review);
        same.follow(&old);
        assert_eq!(same.presented, Some(chosen));
        assert_eq!(same.first, old.first);
        for mut current in [fresh(&replacement, old.review),
            fresh(&batch, (11,12,"windows",128)), fresh(&batch, (11,13,"windows",64))]
        {
            current.follow(&old);
            assert_eq!(current.presented, None);
            assert_eq!(current.first, current.frame);
            assert_eq!(confirmation(Some(chosen), current.presented == Some(chosen), false, "windows"), Location::Review);
        }
    }

    #[test]
    fn w52_install_readable_witness_uses_current_estimate_size_projection() {
        let row = Id::unique("synthetic install readable row");
        let presented = |estimate: &CurrentInstallEstimate| install_readable_presentation(
            row, "Synthetic storage", "Synthetic status", 580.0, 1.42, 1.0, estimate, true);
        let mut known = CurrentInstallEstimate { owner: 7, login: 11, app: 42, ..Default::default() };
        known.request.lower_bound = 64;
        known.request.total = Some(64);
        let mut unknown = known.clone();
        unknown.request.total = None;
        let mut larger_lower_bound = unknown.clone();
        larger_lower_bound.request.lower_bound = 65;
        let mut different_total = known.clone();
        different_total.request.lower_bound = 128;
        different_total.request.total = Some(128);
        assert_eq!(presented(&known), presented(&known.clone()));
        assert_ne!(presented(&known), presented(&unknown));
        assert_ne!(presented(&known), presented(&different_total));
        assert_ne!(presented(&unknown), presented(&larger_lower_bound));
        // Equal-byte catalog identity is separately covered by the exact
        // Seen estimate regression immediately below, not a display hash.
    }

    #[test]
    fn w52_install_review_retires_equal_byte_manifest_and_dlc_change() {
        let batch=Arc::new(Results::new());
        let mut scope=CurrentInstallEstimate {owner:7,login:11,app:42,..Default::default()};
        scope.request.manifests=vec![(5,99,64,None)];
        scope.request.total=Some(64);
        let chosen=Id::new("exact synthetic selection");
        let old=Seen {owner:7,app:42,review:(11,12,"windows",64),estimate:scope.clone(),
            frame:4,first:3,batch:Arc::downgrade(&batch),presented:Some(chosen),target_rows:Arc::default()};
        for mutation in [0,1,2,3] {
            let mut other=scope.clone();
            match mutation {
                0=>other.request.manifests[0].1=100,
                1=>other.request.branch="beta".into(),
                2=>other.request.authorized_dlc.push(43),
                _=>other.login+=1,
            }
            let mut next=Seen {estimate:other,frame:5,first:5,presented:None,..old.clone()};
            next.follow(&old);
            assert_eq!(next.presented,None);
            assert_eq!(next.first,5);
        }
        let mut same=Seen {frame:5,first:5,presented:None,..old.clone()};
        same.follow(&old);
        assert_eq!(same.presented,Some(chosen));
    }

    #[test]
    fn w37_install_capacity_bounds_preserve_a_single_byte_shortfall_and_unit_carry() {
        let p = 2_u64 << 30;
        assert_eq!(capacity_bound(p, true), format!("2.0 {}", t!("GB")));
        assert_eq!(capacity_bound(p - 1, false), format!("1.9 {}", t!("GB")));
        assert_eq!(capacity_bound((1 << 20) - 1, true), format!("1.0 {}", t!("MB")));
        assert_eq!(capacity_bound((1 << 20) - 1, false), format!("1023.9 {}", t!("KB")));
        assert_eq!(capacity_bound(1023, true), format!("1023 {}", t!("B")));
        assert!(capacity_bound(u64::MAX, true).ends_with(t!("TB")));
    }

    #[test]
    fn w52_install_unavailable_is_neutral_and_typed_denial_remains_specific() {
        for chosen in [false,true] {
            let (usable,label,_)=install_display_status(false,&Err(StorageError::Unavailable),0,chosen,false);
            assert!(!usable);
            assert_eq!(label,t!("Target unavailable"));
        }
        let (usable,label,_)=install_display_status(false,&Err(StorageError::ReadOnly),0,true,false);
        assert!(!usable);
        assert_eq!(label,install_storage::message(StorageError::ReadOnly));
        let (usable,label,_)=install_display_status(false,&Err(StorageError::PermissionDenied),0,true,false);
        assert!(!usable);
        assert_eq!(label,install_storage::message(StorageError::PermissionDenied));
    }

    #[test]
    fn install_target_detail_surfaces_status_and_respects_missing_choice() {
        // Missing chosen drive must not silently fall back to internal storage detail.
        let mut missing = Details::default();
        missing.observe("1 · Internal", "64.0 GB free", None, true, false, false);
        assert_eq!(missing.resolve(true), None);

        // Focused target wins over chosen target and exposes its failure status.
        let mut focused_failed = Details::default();
        focused_failed.observe("1 · Internal", "64.0 GB free", None, true, true, false);
        focused_failed.observe("2 · SD Card", "Read-only folder", None, false, false, true);
        let detail = focused_failed.resolve(true).expect("focused target");
        assert_eq!(detail.title, "2 · SD Card");
        assert!(!detail.usable);
        assert_eq!(
            status_detail(detail.usable, &detail.status),
            Some(t!("Unavailable: {reason}", reason = "Read-only folder").to_string())
        );

        // Chosen failed drive stays visible when unfocused instead of falling back to another usable drive.
        let mut chosen_failed = Details::default();
        chosen_failed.observe("1 · Internal", "64.0 GB free", None, true, false, false);
        chosen_failed.observe("2 · SD Card", "Scan incomplete", None, false, true, false);
        let detail = chosen_failed.resolve(true).expect("chosen failed target");
        assert_eq!(detail.title, "2 · SD Card");
        assert_eq!(detail.status, "Scan incomplete");

        // Without an existing choice, resolve prefers usable over unusable, then first.
        let mut no_choice = Details::default();
        no_choice.observe("1 · Locked", "No permission", None, false, false, false);
        no_choice.observe("2 · Internal", " 42.5 GB free ", Some("1 soundtracks · 1.0 KB".into()), true, false, false);
        let detail = no_choice.resolve(false).expect("first usable target");
        assert_eq!(detail.title, "2 · Internal");
        assert_eq!(detail.media.as_deref(), Some("1 soundtracks · 1.0 KB"));
        assert_eq!(status_detail(detail.usable, &detail.status), Some("42.5 GB free".into()));
        assert_eq!(status_detail(true, "   "), None);
        assert_eq!(status_detail(false, "   "), Some(t!("Target unavailable").to_string()));
    }

    #[test]
    fn install_preflight_enforces_required_bytes_safety_margin_and_mount_errors() {
        let gib = 1024 * 1024 * 1024u64;
        // Unknown (0) size still requires the minimum safety margin.
        assert_eq!(install_required_bytes(0), Ok(INSTALL_MIN_SAFETY_MARGIN));
        assert_eq!(install_safety_margin(gib), INSTALL_MIN_SAFETY_MARGIN);
        assert_eq!(install_safety_margin(40 * gib), INSTALL_MAX_SAFETY_MARGIN);
        assert_eq!(install_required_bytes(u64::MAX), Err(StorageError::SizeOverflow));

        let need = install_required_bytes(2 * gib).unwrap();
        let tight = Space { available: need - 1, allocation_unit: 4096 };
        let exact = Space { available: need, allocation_unit: 4096 };
        let full = Space { available: 0, allocation_unit: 4096 };
        let unknown_unit = Space { available: 10 * gib, allocation_unit: 0 };

        assert_eq!(
            preflight_space(tight, 2 * gib),
            Err(StorageError::Insufficient {
                required: need,
                available: need - 1,
            })
        );
        assert_eq!(preflight_space(exact, 2 * gib), Ok(need));
        assert_eq!(preflight_space(full, 2 * gib), Err(StorageError::Full));
        assert_eq!(preflight_space(unknown_unit, 2 * gib), Err(StorageError::SpaceUnknown));

        // Mount errors (removed SD / read-only / incomplete scan) fail closed with localized status.
        for error in [StorageError::Unavailable, StorageError::ReadOnly, StorageError::PermissionDenied] {
            let probe: Probe = Err(error);
            let (usable, status) = preflight_target_status(false, &probe, 2 * gib);
            assert!(!usable);
            assert_eq!(status, match error {
                StorageError::Unavailable => t!("Target unavailable"),
                StorageError::ReadOnly | StorageError::PermissionDenied => install_storage::message(error),
                _ => unreachable!("unexpected mount error fixture"),
            });
        }
        let scan_probe: Probe = Err(StorageError::Unavailable);
        let (usable, status) = preflight_target_status(true, &scan_probe, 2 * gib);
        assert!(!usable);
        assert_eq!(status, t!("Scan incomplete"));
    }

    #[test]
    fn install_entry_rejects_soundtracks_active_titles_and_busy_transfers() {
        let base = EntryCheck {
            demo: false,
            exiting: false,
            steam_id: 77,
            logged_in: true,
            title_active: false,
            soundtrack: false,
            incomplete_scans: false,
            slot_active: false,
            transfer_active: false,
            failed_download: false,
            installable_app: true,
            already_installed: false,
        };
        assert!(base.allows());
        assert!(!EntryCheck { soundtrack: true, ..base }.allows());
        assert!(!EntryCheck { title_active: true, ..base }.allows());
        assert!(!EntryCheck { transfer_active: true, ..base }.allows());
        assert!(!EntryCheck { incomplete_scans: true, ..base }.allows());
        assert!(!EntryCheck { installable_app: false, ..base }.allows());
        assert!(!EntryCheck { already_installed: true, ..base }.allows());
        assert!(!EntryCheck { failed_download: true, ..base }.allows());
        assert!(!EntryCheck { steam_id: 0, ..base }.allows());
    }

    #[test]
    fn install_storage_breakdown_preserves_soundtrack_media_distinction() {
        let sd = Path::new("/run/media/sd");
        let internal = Path::new("/internal");
        let mut state = client::State::default();
        state.apps = Some(
            [
                (1, model::OwnedApp { app_id: 1, kind: "game".into(), ..Default::default() }),
                (2, model::OwnedApp { app_id: 2, kind: "music".into(), ..Default::default() }),
            ]
            .into_iter()
            .collect(),
        );
        let game = model::InstalledGame {
            app_id: 1,
            name: "Game".into(),
            library: sd.into(),
            install_dir: sd.join("steamapps/common/Game"),
            size_on_disk: 4096,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let ost = model::InstalledGame {
            app_id: 2,
            name: "OST".into(),
            library: sd.into(),
            install_dir: sd.join("steamapps/music/OST"),
            size_on_disk: 2048,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        assert!(library_storage_breakdown(library_storage_counts(&state, &[game.clone()], sd, sd)).is_none());
        let unrelated = library_storage_counts(&state, &[game.clone(), ost.clone()], internal, internal);
        assert_eq!(unrelated, local::ContentSummary::default());
        assert!(library_storage_breakdown(unrelated).is_none());
        let both = library_storage_counts(&state, &[game, ost.clone()], sd, sd);
        assert_eq!((both.games, both.soundtracks, both.game_bytes, both.soundtrack_bytes), (1, 1, 4096, 2048));
        assert!(library_storage_breakdown(both).is_some());
        let only_ost = library_storage_counts(&state, &[ost], Path::new("/card"), sd);
        assert_eq!((only_ost.games, only_ost.soundtracks, only_ost.soundtrack_bytes), (0, 1, 2048));
        assert!(library_storage_breakdown(only_ost).is_some());
    }

    #[test]
    fn w53_install_first_location_keeps_exact_hit_after_fractional_layout() {
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let key = Id::unique("install-fractional-first");
            let list = Rect::from_min_size(pos2(32.0, 439.15216), vec2(420.0, 150.0));
            let mut previous = None;
            for step in 0..8 {
                let mut input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 720.0))),
                    time: Some(1.0 + step as f64 * 0.15),
                    focused: true,
                    ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
                let mut observed = None;
                let mut out = ctx.run_ui(input, |ui| {
                    if step == 2 {
                        let mut clip = ui.clip_rect();
                        clip.min.y = list.top() + 8.0;
                        ui.set_clip_rect(clip);
                    }
                    install_location_list(ui, list, "fractional-locations", |ui, y, _| {
                        let row = Rect::from_min_size(pos2(list.left(), *y), vec2(320.0, 46.0 * scale));
                        let clip = ui.clip_rect().intersect(list);
                        let hit = ui.interact(row.intersect(clip), key, egui::Sense::click());
                        observed = Some((row, clip, hit.rect, hit.interact_rect, hit.enabled()));
                        *y += 360.0;
                        if step == 4 {
                            ui.scroll_with_delta(vec2(0.0, -16.0));
                        }
                    });
                });
                textures.finish(&mut out);
                let (row, clip, rect, interact, enabled) = observed.unwrap();
                let full = install_row_fully_visible(row, clip) && enabled && rect == row && interact == row;
                match step {
                    0 | 1 | 3 | 4 => {
                        assert!(full, "scale={scale} step={step} row={row:?} clip={clip:?}");
                        let response = ctx.read_response(key).unwrap();
                        // Between frames read_response may still describe the
                        // previous pass. A newly exposed row needs a second paint.
                        if step == 3 {
                            assert!(response.interact_rect.top() > row.top());
                        } else {
                            assert_eq!((response.rect, response.interact_rect), (row, row));
                        }
                        if let Some(prior) = previous { assert_eq!(row, prior); }
                        previous = Some(row);
                    }
                    2 => {
                        assert_eq!(Some(row), previous);
                        assert!(!full && interact.top() > row.top(), "parent clip must still apply");
                    }
                    7 => {
                        assert!(row.top() < list.top());
                        assert!(!full && interact.top() > row.top(), "scrolled row must stay clipped");
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn install_location_reserves_scrollbar_without_adopting_parent_clip() {
        let list = Rect::from_min_max(pos2(378.00452, 455.04), pos2(1124.9954, 701.5));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = Id::unique("install-reserved-scrollbar");
        let mut previous = None;
        // Establish the scrolling content, then obscure the right side and uncover it.
        for step in 0..6 {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(1503., 1080.))),
                time: Some(1.0 + step as f64 * 0.3),
                focused: true,
                ..Default::default()
            };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
            let mut sample = None;
            let mut out = ctx.run_ui(input, |ui| {
                ui.spacing_mut().scroll.floating = true;
                ui.spacing_mut().scroll.floating_allocated_width = 6.0;
                if step == 4 {
                    let mut clip = ui.clip_rect();
                    clip.max.x = list.right() - 20.0;
                    ui.set_clip_rect(clip);
                }
                install_location_list(ui, list, "reserved-locations", |ui, y, width| {
                    let row = Rect::from_min_size(pos2(list.left(), *y), vec2(width, 69.0));
                    let clip = ui.clip_rect();
                    let response = ui.interact(row.intersect(clip), key, egui::Sense::click());
                    sample = Some((row, clip, response.rect, response.interact_rect, response.enabled()));
                    *y += 600.0;
                });
            });
            textures.finish(&mut out);
            if step < 2 { continue; }
            let (row, clip, rect, interact, enabled) = sample.unwrap();
            assert_eq!(row.left(), list.left());
            assert!(row.right() <= list.right() - 6.0 && row.right() > list.right() - 7.0);
            if let Some(prior) = previous { assert_eq!(row, prior); }
            previous = Some(row);
            if step == 4 {
                assert!(!install_row_fully_visible(row, clip));
                assert!(interact.right() < row.right());
            } else {
                assert!(enabled && install_row_fully_visible(row, clip));
                assert_eq!((rect, interact), (row, row));
            }
        }
    }

    #[test]
    fn w39_install_scroll_budget_never_overlaps_footer_and_clipped_row_cannot_select() {
        for (h, s, start) in [
            (560.0, 1.0, 171.0), (560.0 * 1.42, 1.42, 241.0), (480.0, 1.25, 192.0)
        ] {
            let budget = steam_install_location_budget(h, start, s);
            let (_, row_h, gap, summary) = steam_install_modal_metrics(h, s);
            let list = (7.0 * (row_h + gap)).min((budget - summary - 2.0 * gap).max(0.0));
            let body = Rect::from_min_size(pos2(20.0, start), vec2(400.0, list));
            let row = Rect::from_min_size(body.min, vec2(400.0, row_h));
            assert!(budget > 0.0 && list < 7.0 * (row_h + gap));
            assert!(body.bottom() + summary + 2.0 * gap <= start + budget + 0.001);
            assert!(install_row_fully_visible(row, body));
            assert!(!install_row_fully_visible(row.translate(vec2(0.0, list - row_h + 1.0)), body));
            assert!(!install_row_fully_visible(row.translate(vec2(0.0, list + 1.0)), body));
        }
    }

    #[test]
    fn w39_install_long_same_name_rows_keep_distinguishing_tail_at_ui_scales() {
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for s in [1.0, 1.25, 1.42, 1.5] {
                let common = "非常长的相同卷标签".repeat(20);
                let a = format!("2 · {common} /mnt/{common}/A");
                let b = format!("3 · {common} /mnt/{common}/B");
                let max = 172.0 * s;
                let font = w::font(14.0 * s);
                let a = install_title_for_width(ui.painter(), &a, font.clone(), max);
                let b = install_title_for_width(ui.painter(), &b, font.clone(), max);
                assert!(a.starts_with("2 ·") && a.ends_with("/A") && a.contains('…'));
                assert!(b.starts_with("3 ·") && b.ends_with("/B") && b.contains('…'));
                assert!(paint::text_width(ui.painter(), &a, font.clone()) <= max);
                assert!(paint::text_width(ui.painter(), &b, font) <= max);
            }
        });
        textures.finish(&mut out);
    }

    fn install_media_fixture(root: &str, mount_point: &str, mount: u64) -> local::odin_storage::LibraryId {
        serde_json::from_value(serde_json::json!({
            "root": root, "canonical": root, "mount_point": mount_point, "boot": "fixture",
            "mount": mount, "unique_mount": mount, "device": 1, "root_inode": 2,
            "apps_inode": 3, "apps_device": 1
        })).unwrap()
    }

    #[test]
    fn w39_install_cached_media_rejects_same_path_new_mount_and_unknown_probe() {
        let main = Path::new("/fixture/main");
        let old = install_media_fixture("/fixture/main", "/", 3);
        let replacement = install_media_fixture("/fixture/main", "/", 4);
        let sd = install_media_fixture("/media/fixture/same-label", "/media/fixture/same-label", 5);
        let space = Space { available: 1 << 30, allocation_unit: 4096 };
        let original_probe = Ok((old.clone(), space));
        let replacement_probe = Ok((replacement.clone(), space));
        let sd_probe = Ok((sd.clone(), space));
        let no_unit = Ok((old.clone(), Space { allocation_unit: 0, ..space }));
        let mut cache = InstallMediaCache::default();
        let visit = (1, 2, 3, 4);
        let current = install_media_volume(main, main, false, &original_probe, Some(&old));
        assert_eq!(current, Some(&old));
        assert!(cache.summary(visit, current, 1, 1, |_| local::ContentSummary::default()).is_some());

        // Identical revisions do not let a same-path replacement borrow a summary.
        let matched_replacement = install_media_volume(main, main, false, &replacement_probe, Some(&replacement));
        let rebuilt = cache.summary(visit, matched_replacement, 1, 1, |id| {
            assert_eq!(id, &replacement);
            local::ContentSummary { soundtracks: 1, soundtrack_bytes: 17, ..Default::default() }
        }).unwrap();
        assert_eq!((rebuilt.soundtracks, rebuilt.soundtrack_bytes), (1, 17));

        for rejected in [
            install_media_volume(main, main, false, &replacement_probe, Some(&old)),
            install_media_volume(main, main, false, &Err(StorageError::SpaceUnknown), Some(&old)),
            install_media_volume(main, main, true, &original_probe, Some(&old)),
            install_media_volume(main, main, false, &original_probe, None),
            install_media_volume(main, main, false, &no_unit, Some(&old)),
            install_media_volume(sd.root(), main, false, &sd_probe, Some(&sd)),
            install_media_volume(sd.root(), sd.root(), false, &sd_probe, Some(&sd)),
        ] {
            assert!(cache.summary(visit, rejected, 1, 1, |_| panic!("unexpected inventory walk")).is_none());
        }

        assert!(cache.summary(visit, matched_replacement, 1, 1, |id| {
            assert_eq!(id, &replacement);
            local::ContentSummary::default()
        }).is_some());
    }

    #[test]
    fn w53_install_main_media_sixty_frames_walk_each_revision_once() {
        let main = Path::new("/fixture/main");
        let volume = install_media_fixture("/fixture/main", "/", 3);
        let probe = Ok((volume.clone(), Space { available: 1 << 30, allocation_unit: 4096 }));
        let visit = (1, 2, 3, 4);
        let mut cache = InstallMediaCache::default();
        let mut state = client::State::default();
        let mut installed: Vec<_> = (1..=10_000).map(|app_id| model::InstalledGame {
            app_id,
            name: "fixture".into(),
            library: main.into(),
            install_dir: main.join("steamapps/common/fixture"),
            size_on_disk: 8,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        }).collect();
        let walks = std::cell::Cell::new(0);
        let mut observe = |state: &client::State, installed: &[model::InstalledGame], local_rev, apps_rev| {
            let eligible = install_media_volume(main, main, false, &probe, Some(&volume));
            cache.summary(visit, eligible, local_rev, apps_rev, |id| {
                walks.set(walks.get() + 1);
                library_storage_counts(state, installed, main, id.canonical_root())
            }).unwrap()
        };

        for _ in 0..60 {
            let summary = observe(&state, &installed, 11, 20);
            assert_eq!((summary.games, summary.game_bytes), (10_000, 80_000));
            assert!(library_storage_breakdown(summary).is_none());
        }
        assert_eq!(walks.get(), 1);

        installed[0].size_on_disk = 17;
        for _ in 0..3 {
            assert_eq!(observe(&state, &installed, 12, 20).game_bytes, 80_009);
        }
        assert_eq!(walks.get(), 2);

        state.apps = Some([(1, model::OwnedApp {
            app_id: 1,
            kind: "music".into(),
            ..Default::default()
        })].into_iter().collect());
        for _ in 0..3 {
            let summary = observe(&state, &installed, 12, 21);
            assert_eq!((summary.games, summary.soundtracks, summary.soundtrack_bytes), (9999, 1, 17));
            assert!(library_storage_breakdown(summary).is_some());
        }
        assert_eq!(walks.get(), 3);
    }

    #[test]
    fn re3_steam_d01_install_modal_locations_fit_inside_560px_card() {
        for (card_h, raw_s) in [(560.0 * 1.42, 1.77), (560.0, 1.0), (480.0, 1.0)] {
            let (ms, row_h, row_gap, summary_h) = steam_install_modal_metrics(card_h, raw_s);
            assert!(row_h >= paint::MIN_HIT_TARGET_PX);
            assert!(summary_h >= paint::MIN_HIT_TARGET_PX);
            // 2 drive rows + compact summary strip leave room for modal header, shortcut toggle, and Install/Cancel.
            let used = 2.0 * (row_h + row_gap) + summary_h + row_gap;
            assert!(used <= card_h * 0.42 + 4.0 * ms, "locations section {used} too tall for D01 card {card_h}");
        }
    }

    #[test]
    fn w53_m30w_install_long_name_read_line_and_clipped_row_focus_survive_refresh() {
        use super::super::super::steam_ui::modals::zoo;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let main = PathBuf::from("/fixture/internal");
        let long_path = PathBuf::from(format!(
            "/run/media/fixture/{}/SteamLibrary-LongVolume",
            "长卷名_long_drive_label_".repeat(8)
        ));
        let vol_a = install_media_fixture("/fixture/internal", "/", 1);
        let vol_b = install_media_fixture(long_path.to_str().unwrap(), long_path.to_str().unwrap(), 2);
        let vol_b_replaced = install_media_fixture(long_path.to_str().unwrap(), long_path.to_str().unwrap(), 99);
        let make_probe = |vol: &local::odin_storage::LibraryId, gib: u64| -> Probe {
            Ok((vol.clone(), Space { available: gib << 30, allocation_unit: 4096 }))
        };

        let owner = 71u64;
        let app_id = 42u32;
        let visit: InstallVisit = (owner, 11, 3, app_id);
        let refresh = Id::unique(("bp-install-refresh", app_id));
        let estimate = CurrentInstallEstimate::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 560.0));
        let mut time = 1.0f64;

        for scale in [1.0_f32, 1.42, 1.5] {
            let (ms, row_h, row_gap, _) = steam_install_modal_metrics(560.0 * scale.min(1.42), scale);
            let list_rect = Rect::from_min_size(pos2(24.0, 40.0), vec2(360.0, row_h * 1.45));
            let mut bp = BigPicture::default();
            let mut picker = Picker::default();
            let chosen = PathBuf::new();
            let probe_a = make_probe(&vol_a, 64);
            let probe_b_1 = make_probe(&vol_b, 128);
            let probe_b_2 = make_probe(&vol_b, 127); // free space changed on 8s refresh, same physical volume
            let probe_b_replaced = make_probe(&vol_b_replaced, 127);
            picker.rows.set(vec![(main.clone(), probe_a.clone()), (long_path.clone(), probe_b_1.clone())]).unwrap();

            let mut focus_proof: Option<InstallRowFocus<local::odin_storage::LibraryId>> = None;
            let mut first_batch_nr = 1u64;
            let mut frame_nr = 10u64;

            // Helper rendering one real ScrollArea pass using production focus-follow,
            // zoo_action_row and draw_install_readable.
            let mut render_frame = |bp: &mut BigPicture,
                                    picker: &Picker,
                                    focus_proof: &mut Option<InstallRowFocus<local::odin_storage::LibraryId>>,
                                    first: u64,
                                    frame: u64,
                                    force_focus: Option<Id>,
                                    scroll_id_salt: &str| -> (Option<Id>, Option<Id>, bool, bool, Option<Id>) {
                time += 0.016;
                let rows = picker.rows.clone();
                let ready = rows.get();
                let mut painted_focus: Option<InstallRowFocus<local::odin_storage::LibraryId>> = None;
                let mut focus_transition: Option<Id> = None;
                let mut restore_read_line: Option<(PathBuf, usize)> = None;
                let mut scrolled_row_or_line = false;
                let mut fully_revealed_b = true;
                let mut observed_pres_b: Option<Id> = None;
                let mut footer_hit = None;

                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    focused: true,
                    ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, false);
                    if let Some(id) = force_focus {
                        bp.focus.current = Some(id);
                        bp.focus.by_pointer = false;
                    }
                    if let Some(old) = focus_proof.as_mut() {
                        let next_key = Id::unique(("bp-install-lib", owner, app_id, first, old.root.as_path()));
                        let exact = ready.map(|entries| unique_install_root(entries, &old.root)
                            .and_then(|(_, probe)| probe.as_ref().ok())
                            .is_some_and(|(volume, _)| volume == &old.volume));
                        let step = install_focus_follow(
                            old, visit, frame, !old.batch.ptr_eq(&Arc::downgrade(&rows)),
                            next_key, bp.focus.current, refresh,
                            bp.focus.moved || bp.focus.by_pointer || bp.focus.last_dir.is_some(), exact,
                        );
                        match step {
                            InstallFocusStep::Abandon => *focus_proof = None,
                            InstallFocusStep::Keep => { old.frame = frame; }
                            InstallFocusStep::Wait => {
                                if !old.waiting {
                                    bp.focus.current = Some(refresh);
                                    bp.focus.by_pointer = false;
                                    bp.focus.take_press();
                                    bp.focus.moved = true;
                                }
                                old.waiting = true;
                                old.frame = frame;
                                old.batch = Arc::downgrade(&rows);
                                focus_transition = Some(refresh);
                            }
                            InstallFocusStep::Restore(key) => {
                                bp.focus.current = Some(key);
                                bp.focus.by_pointer = false;
                                bp.focus.take_press();
                                bp.focus.moved = true;
                                old.key = key;
                                old.row_key = key;
                                old.read_line = None;
                                old.waiting = false;
                                old.frame = frame;
                                old.batch = Arc::downgrade(&rows);
                                focus_transition = Some(key);
                            }
                            InstallFocusStep::RestoreReadLine(row_key, line) => {
                                bp.focus.by_pointer = false;
                                bp.focus.take_press();
                                bp.focus.moved = true;
                                old.row_key = row_key;
                                old.waiting = false;
                                old.frame = frame;
                                old.batch = Arc::downgrade(&rows);
                                restore_read_line = Some((old.root.clone(), line));
                                focus_transition = Some(row_key);
                            }
                            InstallFocusStep::Recheck => {
                                bp.focus.current = Some(refresh);
                                bp.focus.by_pointer = false;
                                bp.focus.take_press();
                                bp.focus.moved = true;
                                *focus_proof = None;
                                focus_transition = Some(refresh);
                            }
                        }
                    }

                    if let Some(entries) = ready {
                        ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
                            ui.set_clip_rect(list_rect);
                            egui::ScrollArea::vertical()
                                .id_salt((scroll_id_salt, scale.to_bits()))
                                .max_height(list_rect.height())
                                .min_scrolled_height(0.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let clip = ui.clip_rect().intersect(list_rect);
                                    let row_width = list_rect.width().min(ui.available_width()).max(1.0);
                                    let mut y = ui.min_rect().top();
                                    for (idx, (path, probe)) in entries.iter().enumerate() {
                                        let key = Id::unique(("bp-install-lib", owner, app_id, first, path.as_path()));
                                        let (usable, status, awaiting_reselect) = install_display_status(false, probe, 0, false, false);
                                        let title = install_target_title(path, &main, probe, idx + 1);
                                        let title_font = w::font_medium(16.0 * ms);
                                        let title_w = install_compact_title_width(ui.painter(), row_width, ms, &status, false);
                                        let long = paint::text_width(ui.painter(), &title, title_font.clone()) > title_w;
                                        let presentation = install_readable_presentation(
                                            key, &title, &status, row_width, ms, ui.ctx().pixels_per_point(), &estimate, long);
                                        if path == &long_path {
                                            observed_pres_b = Some(presentation);
                                        }
                                        let want_read_line = restore_read_line.as_ref()
                                            .filter(|(root, _)| root.as_path() == path.as_path())
                                            .map(|(_, line)| *line);
                                        let row_rect = Rect::from_min_size(pos2(list_rect.left(), y), vec2(row_width, row_h));
                                        let visible = install_row_fully_visible(row_rect, clip);
                                        if path == &long_path {
                                            fully_revealed_b = visible;
                                        }
                                        let fit = install_title_for_width(ui.painter(), &title, title_font, title_w);
                                        let hit = zoo::zoo_action_row(
                                            ui, &mut bp.focus, key, row_rect, clip,
                                            Some(icons::DRIVES), &fit, &status, false, false, ms,
                                        );
                                        if !visible && hit.focused && !bp.focus.by_pointer
                                            && (bp.focus.last_dir.is_some() || focus_transition == Some(key))
                                        {
                                            ui.scroll_to_rect(row_rect, None);
                                            scrolled_row_or_line = true;
                                        }
                                        if hit.focused && !bp.focus.by_pointer && let Ok((volume, _)) = probe {
                                            painted_focus = Some(InstallRowFocus {
                                                visit, frame, batch: Arc::downgrade(&rows),
                                                key, row_key: key, root: path.clone(),
                                                volume: volume.clone(), read_line: None, waiting: false,
                                            });
                                        }
                                        y += row_h + row_gap;
                                        if long {
                                            let (lines, _, focused_line) = draw_install_readable(
                                                ui, bp, presentation, list_rect.left(), &mut y,
                                                row_width, clip, &title, &status,
                                                usable && !awaiting_reselect, ms, want_read_line,
                                            );
                                            if let Some(line_idx) = focused_line {
                                                let line_key = presentation.with(("read-line", line_idx));
                                                if want_read_line.is_some() {
                                                    focus_transition = Some(line_key);
                                                    if lines.get(line_idx).is_some_and(|r| !install_row_fully_visible(*r, clip)) {
                                                        scrolled_row_or_line = true;
                                                    }
                                                }
                                                if !bp.focus.by_pointer && let Ok((volume, _)) = probe {
                                                    painted_focus = Some(InstallRowFocus {
                                                        visit, frame, batch: Arc::downgrade(&rows),
                                                        key: line_key, row_key: key, root: path.clone(),
                                                        volume: volume.clone(), read_line: Some(line_idx), waiting: false,
                                                    });
                                                }
                                            }
                                            y += row_gap;
                                        }
                                    }
                                    ui.set_min_height((y - ui.min_rect().top()).max(0.0));
                                });
                        });
                    }
                    // Production registers Recheck outside the scroll list, including pending frames.
                    // This focus-only fixture never grants a recovery action.
                    let clip = ui.clip_rect().intersect(screen);
                    let label = "Recheck storage";
                    let btn_w = install_recheck_button_width(ui.painter(), label, list_rect.width(), 0.0, ms);
                    let rect = Rect::from_min_size(
                        pos2(list_rect.right() - btn_w, list_rect.bottom() + row_gap), vec2(btn_w, row_h),
                    );
                    let hit = zoo::zoo_focus_button(
                        ui, &mut bp.focus, refresh, rect, clip, Some(icons::DRIVES), label,
                        zoo::ZooButtonState::Idle, false, false, ms,
                    );
                    footer_hit = Some((install_row_fully_visible(rect, clip), hit.activated));
                    bp.focus.end(&[focus_transition.unwrap_or(refresh)], refresh);
                });
                textures.finish(&mut out);
                assert_eq!(footer_hit, Some((true, false)), "visible Recheck must not activate at scale {scale}");

                *focus_proof = painted_focus
                    .filter(|v| bp.focus.current == Some(v.key))
                    .or_else(|| focus_proof.clone().filter(|v| bp.focus.current == Some(if v.waiting { refresh } else { v.key })));
                (bp.focus.current, focus_transition, scrolled_row_or_line, fully_revealed_b, observed_pres_b)
            };

            // 1) Long-name read-line focus survives pending -> settled picker.rows refresh when volume is unchanged.
            let (_, _, _, _, pres_b_1) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, None, "read-line-case");
            let read_line_1 = pres_b_1.expect("long drive presentation in batch 1").with(("read-line", 1usize));

            frame_nr += 1;
            let (cur, _, _, _, _) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, Some(read_line_1), "read-line-case");
            assert_eq!(cur, Some(read_line_1));
            assert_eq!(focus_proof.as_ref().and_then(|p| p.read_line), Some(1));

            // 8s refresh starts: picker.rows replaced with pending empty cell.
            picker.rows = Arc::new(Results::new());
            frame_nr += 1;
            let (cur, trans, _, _, _) = render_frame(&mut bp, &picker, &mut focus_proof, frame_nr, frame_nr, None, "read-line-case");
            assert_eq!(cur, Some(refresh));
            assert_eq!(trans, Some(refresh));
            assert!(focus_proof.as_ref().is_some_and(|p| p.waiting && p.read_line == Some(1)));
            assert!(focus_proof.as_ref().is_some_and(|p| p.key == read_line_1 && p.root == long_path && p.volume == vol_b));

            // Batch settles with updated free space (first increments, presentation changes) on the SAME physical volume.
            picker.rows.set(vec![(main.clone(), probe_a.clone()), (long_path.clone(), probe_b_2.clone())]).unwrap();
            frame_nr += 1;
            first_batch_nr = frame_nr;
            let (cur, trans, scrolled, _, pres_b_2) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, None, "read-line-case");
            let expected_read_line_2 = pres_b_2.expect("long drive presentation in batch 2").with(("read-line", 1usize));
            assert_ne!(read_line_1, expected_read_line_2);
            assert_eq!(cur, Some(expected_read_line_2), "read-line focus must follow same physical volume across refresh at scale {scale}");
            assert_eq!(trans, Some(expected_read_line_2));
            assert!(scrolled, "restored offscreen read-line must trigger scroll_to_rect at scale {scale}");
            assert_eq!(focus_proof.as_ref().and_then(|p| p.read_line), Some(1));
            assert!(!picker.marks_selected(&chosen, &long_path, &probe_b_2), "navigation recovery must never authorize disk selection");

            // 2) Physical volume replaced at the same path -> focus returns to Recheck, no auto-selection.
            picker.rows = Arc::new(Results::new());
            picker.rows.set(vec![(main.clone(), probe_a.clone()), (long_path.clone(), probe_b_replaced.clone())]).unwrap();
            frame_nr += 1;
            first_batch_nr = frame_nr;
            let (cur, trans, _, _, _) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, None, "read-line-case");
            assert_eq!(cur, Some(refresh), "replaced physical volume must fall back to Recheck");
            assert_eq!(trans, Some(refresh));
            assert!(focus_proof.is_none());
            assert!(!picker.marks_selected(&chosen, &long_path, &probe_b_replaced));

            // 3) Clipped main drive row (!fully_revealed) survives refresh when volume is unchanged,
            //    triggers scroll_to_rect, and returns to Recheck when volume disappears.
            picker.rows = Arc::new(Results::new());
            picker.rows.set(vec![(main.clone(), probe_a.clone()), (long_path.clone(), probe_b_1.clone())]).unwrap();
            frame_nr += 1;
            first_batch_nr = frame_nr;
            let clipped_row_1 = Id::unique(("bp-install-lib", owner, app_id, first_batch_nr, long_path.as_path()));
            let (cur, _, _, fully_revealed_b, _) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, Some(clipped_row_1), "clipped-row-case");
            assert_eq!(cur, Some(clipped_row_1));
            assert!(!fully_revealed_b, "drive B row must start clipped in compact list_rect at scale {scale}");
            assert!(focus_proof.as_ref().is_some_and(|p| p.read_line.is_none() && p.key == clipped_row_1));

            picker.rows = Arc::new(Results::new());
            picker.rows.set(vec![(main.clone(), probe_a.clone()), (long_path.clone(), probe_b_2.clone())]).unwrap();
            frame_nr += 1;
            first_batch_nr = frame_nr;
            let clipped_row_2 = Id::unique(("bp-install-lib", owner, app_id, first_batch_nr, long_path.as_path()));
            let (cur, trans, scrolled, _, _) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, None, "clipped-row-case");
            assert_eq!(cur, Some(clipped_row_2), "clipped main row focus must survive refresh on same volume at scale {scale}");
            assert_eq!(trans, Some(clipped_row_2));
            assert!(scrolled, "restored clipped row must trigger scroll_to_rect at scale {scale}");
            assert!(!picker.marks_selected(&chosen, &long_path, &probe_b_2));

            // Disappearing physical volume returns focus to Recheck without selecting Drive A.
            picker.rows = Arc::new(Results::new());
            picker.rows.set(vec![(main.clone(), probe_a.clone())]).unwrap();
            frame_nr += 1;
            first_batch_nr = frame_nr;
            let (cur, trans, _, _, _) = render_frame(&mut bp, &picker, &mut focus_proof, first_batch_nr, frame_nr, None, "clipped-row-case");
            assert_eq!(cur, Some(refresh), "removed physical volume must fall back to Recheck");
            assert_eq!(trans, Some(refresh));
            assert!(focus_proof.is_none());
            assert!(!picker.marks_selected(&chosen, &main, &probe_a));
            assert!(chosen.as_os_str().is_empty());
        }
    }
}


#[cfg(test)]
mod install_readable_tests {
    use super::*;

    #[test]
    fn w52_install_long_path_retains_middle_identity_and_full_status_at_scaled_widths() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let common = "same_shared_prefix_".repeat(8);
            let a = PathBuf::from(format!("/media/{common}/left-secret/{common}/steamapps"));
            let b = PathBuf::from(format!("/media/{common}/right-secret/{common}/steamapps"));
            let mut numbers = InstallOrdinals::default();
            let a_number = numbers.number(&a);
            let b_number = numbers.number(&b);
            assert_ne!(a_number, b_number);
            assert_eq!(numbers.number(&b), b_number);
            assert_eq!(numbers.number(&a), a_number);
            let unavailable = Err(StorageError::Unavailable);
            let title = |path: &Path, number| {
                install_target_title(path, Path::new("/not-this-library"), &unavailable, number)
            };
            for scale in [1.25, 1.5] {
                let width = 218.0;
                let note = "Storage changed. Select the library again.";
                for (text, different) in [(title(&a, a_number), "left-secret"), (title(&b, b_number), "right-secret")] {
                    let g = install_readable_galley(ui.painter(), &text, note, width, scale);
                    assert!(!g.elided && g.rows.len() > 2);
                    assert_eq!(g.text(), format!("{text}\n{note}"));
                    let painted: String = g.rows.iter().map(|row| row.text()).collect();
                    assert!(painted.contains(different) && painted.ends_with("again."));
                    let rects = install_line_bounds(&g, pos2(12.0, 2.0));
                    assert_eq!(rects.len(), g.rows.len());
                    assert!(rects.iter().all(|rect| rect.is_finite() && rect.is_positive()
                        && rect.left() >= 10.0 && rect.right() <= 12.0 + width + 2.0));
                }
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_install_readable_receipt_needs_every_complete_line_and_never_crosses_remount() {
        let a = Arc::new(Results::new());
        let remount = Arc::new(Results::new());
        let key = Id::unique("one mounted destination and layout");
        let rows = [
            Rect::from_min_max(pos2(3.0, 0.0), pos2(80.0, 17.0)),
            Rect::from_min_max(pos2(3.0, 17.0), pos2(84.0, 34.0)),
            Rect::from_min_max(pos2(3.0, 34.0), pos2(76.0, 51.0)),
        ];
        let clip = |top, bottom| Rect::from_min_max(pos2(0.0, top), pos2(90.0, bottom));
        let first = InstallReadableProof::observe(None, key, &a, 10, &rows, clip(0.0, 32.0));
        assert_eq!(first.seen_lines, [true, false, false]);
        assert!(!first.complete());
        let complete = InstallReadableProof::observe(Some(&first), key, &a, 11, &rows, clip(17.0, 51.0));
        assert!(complete.complete(), "real scroll exposes remaining lines without a second approval");
        let corrupt = clip(17.0, 51.0).intersect(Rect::from_min_max(pos2(0.0, 0.0), pos2(81.0, 51.0)));
        assert!(!InstallReadableProof::observe(Some(&first), key, &a, 11, &rows, corrupt).complete());
        for (other, batch, frame) in [
            (key.with("different layout or receipt"), &a, 11),
            (key, &remount, 11),
            (key, &a, 12),
        ] {
            assert!(!InstallReadableProof::observe(
                Some(&first), other, batch, frame, &rows, clip(17.0, 51.0),
            ).complete());
        }
    }

    #[test]
    fn w52_install_unknown_total_preserves_conservative_space_bound() {
        let app = model::OwnedApp {
            depots: vec![
                model::DepotInfo {
                    os: "windows".into(), manifests: vec![("public".into(), 1, 96 << 20)],
                    ..Default::default()
                },
                model::DepotInfo { os: "windows".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        let readout = install_location_readout(Some(&app), "windows", &Picker::default(),
            Path::new(""), false);
        assert_eq!(readout.estimated_bytes, 0, "header must show Unknown");
        assert_eq!(readout.required_bytes, install_required_bytes(96 << 20).ok());
        assert!(!readout.ready && readout.available_bytes.is_none());
        let overflow = InstallDepotEstimate { lower_bound: u64::MAX, total: None };
        let full = install_location_readout_with(overflow, &Picker::default(), Path::new(""), false);
        assert_eq!(full.estimated_bytes, 0);
        assert_eq!(full.required_bytes, None);
        assert!(!full.ready);
    }
}

#[cfg(test)]
#[test]
fn w50_install_long_status_owns_its_row_without_covering_following_actions() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for s in [1.0_f32, 1.42, 1.5] {
            let width = 320.0;
            let minimum = (46.0 * s).max(paint::MIN_HIT_TARGET_PX);
            assert!(install_status_stack(ui.painter(), width, s, "").is_none());
            let status = "Not enough space: need 123.4 GB, 12.3 GB free. Review the exact replacement mount.";
            let galley = install_status_stack(ui.painter(), width, s, status).expect("long status");
            assert!(!galley.elided && galley.rows.len() >= 2);
            let height = install_status_row_height(minimum, s, Some(&galley));
            assert!(height >= galley.size().y + 36.0*s);
            assert!(install_stack_in_row(height, height, false));
            assert!(!install_stack_in_row(height, minimum, false));
            assert!(install_stack_in_row(height, minimum, true));
            let row = Rect::from_min_size(pos2(4.0, 20.0), vec2(width, height));
            let next = Rect::from_min_size(pos2(4.0, row.bottom()+6.0*s), vec2(width, minimum));
            assert!(!row.intersects(next));
            assert!(!install_row_fully_visible(row, row.shrink(1.0)));
            assert!(install_row_fully_visible(row, row));
        }
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w52_m27y_install_disk_choice_readout_summary_and_150_percent_recheck() {
    let root = Path::new("/synthetic/library");
    let readonly = Path::new("/synthetic/readonly");
    let probe = |path: &Path, mount: u64, available: u64, allocation_unit: u64| -> Probe {
        Ok((serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "fixture", "mount": mount,
            "unique_mount": mount, "mount_point": path, "device": 1,
            "root_inode": 2, "apps_inode": 3, "apps_device": 1
        })).unwrap(), Space { available, allocation_unit }))
    };
    let mut app = model::OwnedApp::default();
    app.depots.push(model::DepotInfo {
        os: "windows".to_owned(),
        manifests: vec![("public".to_owned(), 1, 96 << 20)],
        ..Default::default()
    });
    let need = install_required_bytes(96 << 20).unwrap();

    // Unknown allocation unit must not report a numeric available_bytes alongside SpaceUnknown.
    let mut picker = Picker::default();
    let mut chosen = PathBuf::new();
    let unknown_space = probe(root, 2, need * 4, 0);
    picker.select(&mut chosen, root, &unknown_space);
    picker.rows.set(vec![
        (root.to_owned(), unknown_space),
        (readonly.to_owned(), Err(StorageError::ReadOnly)),
    ]).unwrap();
    let readout = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
    assert!(!readout.ready);
    assert_eq!(readout.available_bytes, None);
    assert_eq!(readout.issue.as_deref(), Some(install_storage::message(StorageError::SpaceUnknown)));

    // Selecting a read-only disk keeps its specific error and never becomes ready.
    let ro_readout = install_location_readout(Some(&app), "windows", &picker, readonly, false);
    assert!(!ro_readout.ready);
    assert_eq!(ro_readout.available_bytes, None);
    assert_eq!(ro_readout.issue.as_deref(), Some(install_storage::message(StorageError::ReadOnly)));

    // Empty-detail summary must distinguish non-empty drives awaiting selection from empty drives.
    assert_eq!(install_summary_empty_message(true, Some(2)), t!("Free space is unknown"));
    assert_eq!(install_summary_empty_message(false, Some(2)), t!("Choose an install location"));
    assert_eq!(install_summary_empty_message(false, Some(0)), t!("No library folders found"));
    assert_eq!(install_summary_empty_message(false, None), t!("Checking storage…"));

    // At 100% and 150% scale, the Recheck button width accommodates the actual icon + label.
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        for ms in [1.0_f32, 1.5] {
            let card_w = 672.0 * ms;
            let pad_x = (12.0 * ms).min(card_w * 0.04);
            let label = t!("Recheck storage");
            let btn_w = install_recheck_button_width(ui.painter(), label, card_w, pad_x, ms);
            let text = format!("{}  {label}", icons::DRIVES);
            let text_w = paint::text_width(ui.painter(), &text, w::font(16.0 * ms));
            let inner_pad = (super::super::steam_ui::modals::zoo::BUTTON_PAD_X_CSS * ms).min(btn_w * 0.25);
            assert!(btn_w - 2.0 * inner_pad + 0.5 >= text_w, "recheck button too narrow at scale {ms}");
        }
    });
    textures.finish(&mut out);
}

#[cfg(test)]
#[test]
fn w53_m28w_install_same_volume_multi_library_insufficient_and_removal() {
    let lib_a = Path::new("/fixture/shared/LibA");
    let lib_b = Path::new("/fixture/shared/LibB");
    let main = Path::new("/fixture/internal");
    let probe = |root: &Path, mount: u64, mount_point: &Path, inode: u64, available: u64| -> Probe {
        Ok((
            serde_json::from_value(serde_json::json!({
                "root": root,
                "canonical": root,
                "boot": "fixture",
                "mount": mount,
                "unique_mount": mount,
                "mount_point": mount_point,
                "device": mount,
                "root_inode": inode,
                "apps_inode": inode + 1,
                "apps_device": mount
            }))
            .unwrap(),
            Space { available, allocation_unit: 4096 },
        ))
    };

    // No mount or disk I/O: the same measured root must explain its denial
    // identically in the picker and in the delayed, path-redacted receipt.
    let free = 4_u64 << 30;
    let estimated = 4_090_445_045;
    assert_eq!(install_required_bytes(estimated), Ok(free + 1));
    let real_measurement = probe(lib_a, 2, Path::new("/fixture/shared"), 10, free);
    let (device, _) = real_measurement.as_ref().unwrap();
    let unknown_unit = Ok((device.clone(), Space { available: free, allocation_unit: 0 }));
    for (target, estimate, cause) in [
        (real_measurement.clone(), estimated, StorageError::Insufficient { required: free + 1, available: free }),
        (unknown_unit, estimated, StorageError::SpaceUnknown),
        (real_measurement, u64::MAX, StorageError::SizeOverflow),
        (Err(StorageError::Occupied), estimated, StorageError::Occupied),
    ] {
        let (allowed, reason) = preflight_target_status(false, &target, estimate);
        assert!(!allowed);
        let receipt = crate::builtin::downloads::format_download_error(&format!("disk error: {cause}"));
        assert_eq!(reason, receipt);
    }

    let mut app = model::OwnedApp::default();
    app.depots.push(model::DepotInfo {
        os: "windows".to_owned(),
        manifests: vec![("public".to_owned(), 1, 96 << 20)],
        ..Default::default()
    });
    let need = install_required_bytes(96 << 20).unwrap();

    // 1. Two distinct libraries on the same volume are both uniquely admitted,
    //    keep distinct selection binding, and expose capacity.
    let shared_mp = Path::new("/fixture/shared");
    let pa = probe(lib_a, 42, shared_mp, 10, need + 4096);
    let pb = probe(lib_b, 42, shared_mp, 20, need + 4096);
    let mut picker = Picker::default();
    let mut chosen = PathBuf::new();
    picker.select(&mut chosen, lib_a, &pa);
    picker.rows.set(vec![(lib_a.to_owned(), pa.clone()), (lib_b.to_owned(), pb.clone())]).unwrap();

    assert!(picker.marks_selected(&chosen, lib_a, &pa));
    assert!(!picker.marks_selected(&chosen, lib_b, &pb));
    let ra = install_location_readout(Some(&app), "windows", &picker, lib_a, false);
    assert!(ra.ready && ra.available_bytes == Some(need + 4096) && ra.issue.is_none());

    let mut ordinals = InstallOrdinals::default();
    let title_a = install_target_title(lib_a, main, &pa, ordinals.number(lib_a));
    let title_b = install_target_title(lib_b, main, &pb, ordinals.number(lib_b));
    assert_ne!(title_a, title_b);

    // 2. One byte short on the shared volume blocks BOTH libraries, withdraws approval,
    //    and preserves distinct rounded need/free strings.
    let short_a = probe(lib_a, 42, shared_mp, 10, need - 1);
    let short_b = probe(lib_b, 42, shared_mp, 20, need - 1);
    picker.rows = Arc::new(Results::new());
    picker.rows.set(vec![(lib_a.to_owned(), short_a.clone()), (lib_b.to_owned(), short_b.clone())]).unwrap();
    let short_ra = install_location_readout(Some(&app), "windows", &picker, lib_a, false);
    let short_rb = install_location_readout(Some(&app), "windows", &picker, lib_b, false);
    assert!(!short_ra.ready && !short_rb.ready);
    assert_eq!(short_ra.available_bytes, Some(need - 1));
    assert_eq!(short_rb.available_bytes, Some(need - 1));
    let issue = short_ra.issue.as_deref().unwrap();
    assert!(issue.contains(&capacity_bound(need, true)));
    assert!(issue.contains(&capacity_bound(need - 1, false)));
    withdraw_unavailable_approval(&mut picker, &mut chosen, Some(&short_a), false);
    assert!(!picker.marks_selected(&chosen, lib_a, &short_a));
    assert_eq!(confirmation(None, true, false, "windows"), Location::Review);

    // 3. Removing the shared volume revokes approval without falling back to internal.
    let internal = probe(main, 1, Path::new("/"), 1, need * 4);
    picker.rows = Arc::new(Results::new());
    picker.rows.set(vec![(main.to_owned(), internal.clone())]).unwrap();
    withdraw_unavailable_approval(&mut picker, &mut chosen, None, false);
    assert_eq!(chosen.as_path(), lib_a);
    assert!(!picker.marks_selected(&chosen, main, &internal));
    let removed = install_location_readout(Some(&app), "windows", &picker, &chosen, false);
    assert!(!removed.ready && removed.available_bytes.is_none());
    assert_eq!(removed.issue.as_deref(), Some(t!("Target unavailable")));
    let mut details = Details::default();
    details.observe("1 · Main", "4.0 GB free", None, true, false, false);
    assert_eq!(details.resolve(true), None);
}

#[cfg(test)]
mod m46q_install_space_regression {
    use super::*;

    fn probe(path: &Path, mount: u64, available: u64, allocation_unit: u64) -> Probe {
        Ok((serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "m46q-synthetic",
            "mount": mount, "unique_mount": mount, "mount_point": path,
            "device": mount, "root_inode": 2, "apps_inode": 3, "apps_device": mount,
        })).unwrap(), Space { available, allocation_unit }))
    }

    fn observe(picker: &mut Picker, rows: Vec<(PathBuf, Probe)>) {
        picker.rows = Arc::new(Results::new());
        picker.rows.set(rows).unwrap();
    }

    #[test]
    fn largest_exact_peak_and_one_byte_short_or_overflow_stay_distinct() {
        let root = Path::new("/synthetic/m46q/A");
        let estimated = u64::MAX - INSTALL_MAX_SAFETY_MARGIN;
        let complete = InstallDepotEstimate { lower_bound: estimated, total: Some(estimated) };
        let equal = probe(root, 11, u64::MAX, 4096);
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        picker.select(&mut chosen, root, &equal);
        observe(&mut picker, vec![(root.to_owned(), equal.clone())]);

        let exact = install_location_readout_with(complete, &picker, &chosen, false);
        assert_eq!((exact.estimated_bytes, exact.required_bytes, exact.available_bytes),
            (estimated, Some(u64::MAX), Some(u64::MAX)));
        assert!(exact.ready && exact.issue.is_none());
        let (usable, status) = preflight_target_status(false, &equal, estimated);
        assert!(usable);
        assert_eq!(status, t!("{free} free", free = capacity_bound(u64::MAX, false)));

        let short = probe(root, 11, u64::MAX - 1, 4096);
        observe(&mut picker, vec![(root.to_owned(), short.clone())]);
        let denied = install_location_readout_with(complete, &picker, &chosen, false);
        assert!(!denied.ready);
        let why = denied.issue.unwrap();
        let need = capacity_bound(u64::MAX, true);
        let free = capacity_bound(u64::MAX - 1, false);
        assert_ne!(need, free);
        assert!(why.contains(&need) && why.contains(&free));
        withdraw_unavailable_approval(&mut picker, &mut chosen, Some(&short), denied.ready);

        observe(&mut picker, vec![(root.to_owned(), equal.clone())]);
        assert!(!install_location_readout_with(complete, &picker, &chosen, false).ready);
        picker.select(&mut chosen, root, &equal);
        let too_large = InstallDepotEstimate { lower_bound: estimated + 1, total: Some(estimated + 1) };
        let overflow = install_location_readout_with(too_large, &picker, &chosen, false);
        assert_eq!((overflow.required_bytes, overflow.available_bytes), (None, Some(u64::MAX)));
        assert!(!overflow.ready);
        assert_eq!(overflow.issue.as_deref(), Some(install_storage::message(StorageError::SizeOverflow)));
    }

    #[test]
    fn exact_known_subtotal_does_not_approve_unknown_total_or_unmeasured_drive() {
        let root = Path::new("/synthetic/m46q/A");
        let partial = InstallDepotEstimate { lower_bound: 97 << 20, total: None };
        let needed = install_required_bytes(partial.lower_bound).unwrap();
        let known_free = probe(root, 11, needed, 4096);
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        picker.select(&mut chosen, root, &known_free);
        observe(&mut picker, vec![(root.to_owned(), known_free)]);
        let read = install_location_readout_with(partial, &picker, &chosen, false);
        assert_eq!((read.estimated_bytes, read.required_bytes, read.available_bytes), (0, Some(needed), Some(needed)));
        assert_eq!(read.issue.as_deref(), Some(t!("Unknown")));
        assert_eq!(confirmation(Some(Id::unique("m46q-painted")), read.ready, false, "windows"), Location::Review);

        let unmeasured = probe(root, 11, needed, 0);
        observe(&mut picker, vec![(root.to_owned(), unmeasured)]);
        let complete = InstallDepotEstimate { lower_bound: partial.lower_bound, total: Some(partial.lower_bound) };
        let read = install_location_readout_with(complete, &picker, &chosen, false);
        assert_eq!(read.available_bytes, None);
        assert_eq!(read.issue.as_deref(), Some(install_storage::message(StorageError::SpaceUnknown)));
        assert_eq!(confirmation(Some(Id::unique("m46q-painted")), read.ready, false, "windows"), Location::Review);
    }

    #[test]
    fn same_size_reordered_disks_need_a_new_painted_footer_witness_without_retargeting() {
        let a = Path::new("/synthetic/m46q/A");
        let b = Path::new("/synthetic/m46q/B");
        let mut estimate = CurrentInstallEstimate { owner: 7, login: 11, app: 42, ..Default::default() };
        estimate.request.lower_bound = 100 << 20;
        estimate.request.total = Some(100 << 20);
        let needed = install_required_bytes(estimate.bytes().lower_bound).unwrap();
        let pa = probe(a, 11, needed, 4096);
        let pb = probe(b, 12, needed, 4096);
        let mut picker = Picker::default();
        let mut chosen = PathBuf::new();
        picker.select(&mut chosen, a, &pa);
        observe(&mut picker, vec![(a.to_owned(), pa.clone()), (b.to_owned(), pb.clone())]);
        let mut ordinals = InstallOrdinals::default();
        let initial: Vec<_> = picker.rows.get().unwrap().iter().map(|(p, _)| ordinals.number(p)).collect();
        assert_eq!(initial, [1, 2]);
        let presentation = |frame, path: &Path, probe: &Probe, number| {
            let row = Id::unique(("bp-install-lib", estimate.owner, estimate.app, frame, path));
            let title = install_target_title(path, a, probe, number);
            let (_, status) = preflight_target_status(false, probe, estimate.bytes().lower_bound);
            install_readable_presentation(row, &title, &status, 580.0, 1.0, 1.0, &estimate, false)
        };
        let old_batch = picker.rows.clone();
        let old_a = presentation(20_u64, a, &pa, 1);
        let old = Seen {
            owner: estimate.owner, app: estimate.app, review: (11, 7, "windows", 100 << 20),
            estimate: estimate.clone(), frame: 20, first: 20, batch: Arc::downgrade(&old_batch),
            presented: Some(old_a), target_rows: Arc::default(),
        };
        let old_reviewed = reviewed_footer_target(Some(old_a), old.presented, false, true);
        assert!(matches!(confirmation(old_reviewed, true, false, "windows"), Location::Stable(_)));

        observe(&mut picker, vec![(b.to_owned(), pb.clone()), (a.to_owned(), pa.clone())]);
        let rows = picker.rows.get().unwrap();
        assert_eq!(rows.iter().map(|(p, _)| ordinals.number(p)).collect::<Vec<_>>(), [2, 1]);
        assert!(picker.marks_selected(&chosen, a, &pa));
        assert!(!picker.marks_selected(&chosen, b, &pb));
        let read = scoped_install_location_readout(estimate.clone(), &picker, &chosen, false);
        assert!(read.ready, "same confirmed location remains a capacity candidate only");
        let mut next = Seen {
            frame: 21, first: 21, batch: Arc::downgrade(&picker.rows), presented: None, ..old.clone()
        };
        next.follow(&old);
        assert_eq!(next.presented, None);
        assert_eq!(next.first, 21);
        assert!(old_batch.set(vec![(b.to_owned(), pb.clone())]).is_err());
        let new_a = presentation(next.first, a, &pa, 1);
        let new_b = presentation(next.first, b, &pb, 2);
        assert_ne!(old_a, new_a);
        assert_ne!(new_a, new_b);
        assert_eq!(confirmation(
            reviewed_footer_target(Some(new_a), next.presented, false, true),
            read.ready, false, "windows"), Location::Review);
        next.presented = Some(new_a); // synthetic frame supplies the reviewed row
        let mut adjacent = Seen { frame: 22, first: 22, presented: None, ..next.clone() };
        adjacent.follow(&next);
        assert!(matches!(confirmation(
            reviewed_footer_target(Some(new_a), adjacent.presented, false, true),
            read.ready, false, "windows"), Location::Stable(_)));
        assert_eq!(reviewed_footer_target(Some(new_b), adjacent.presented, false, true), None);

        observe(&mut picker, vec![(b.to_owned(), pb)]);
        let removed = scoped_install_location_readout(estimate, &picker, &chosen, false);
        withdraw_unavailable_approval(&mut picker, &mut chosen, None, removed.ready);
        assert_eq!(&chosen, a);
        assert!(!removed.ready);
        assert_eq!(confirmation(Some(new_b), removed.ready, false, "windows"), Location::Review);
    }
}

#[cfg(test)]
mod m51u_steam_readable_tests {
    use super::*;

    // This fixture uses Steam's actual long-row shaping, clipping, review
    // state and footer key. It never dispatches an Install or a disk probe.
    #[test]
    fn clipped_intervening_steam_layout_retires_old_review_until_fresh_read() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let cell = Arc::new(Results::new());
        let next_cell = Arc::new(Results::new());
        let drive = Id::unique("fixture long Steam destination");
        let alternate = drive.with("same-volume different target");
        let estimate = CurrentInstallEstimate::default();
        let mut next_estimate = estimate.clone();
        next_estimate.request.lower_bound = 144 << 20;
        next_estimate.request.total = Some(144 << 20);
        let title = format!("/run/media/fixture/{}/SteamLibrary", "Long-test-path_".repeat(11));
        let status = "Storage checked. 28.5 GB free.";
        let mut old: Option<Seen> = None;
        let mut old_lines: Option<InstallReadableProof> = None;
        let mut step = |frame, visit, batch: &Arc<Results>, drive: Id, width: f32, scale: f32, ppp: f32,
                        estimate: &CurrentInstallEstimate, clip_kind, paint_footer| {
            ctx.set_pixels_per_point(ppp);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 560.0));
            let mut result = Location::Review;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut seen = Seen { owner: 7, app: 42, review: (11, visit, "windows", estimate.bytes().lower_bound),
                    estimate: estimate.clone(), frame, first: frame, batch: Arc::downgrade(batch),
                    presented: None, target_rows: Arc::default() };
                if let Some(old) = old.as_ref() { seen.follow(old); }
                let previous = seen.take_steam_presentation();
                let pad = (12.0_f32 * scale).min(width * 0.1);
                let galley = install_readable_galley(ui.painter(), &title, status, width - pad * 2.0, scale);
                assert!(!galley.elided && galley.rows.len() >= 4);
                let origin = pos2(24.0 + pad, 40.0);
                let lines = install_line_bounds(&galley, origin);
                assert_eq!(lines.len(), galley.rows.len());
                let last = *lines.last().unwrap();
                let clip = Rect::from_min_max(
                    pos2(0.0, if clip_kind == 2 { last.top() - 0.1 } else { 0.0 }),
                    pos2(600.0, if clip_kind == 1 { last.center().y } else { 560.0 }),
                );
                if clip_kind == 1 {
                    assert!(last.intersect(clip).is_positive() && !install_row_fully_visible(last, clip));
                    assert!(lines[..lines.len() - 1].iter().all(|line| install_row_fully_visible(*line, clip)));
                }
                let key = install_readable_presentation(
                    drive.with(seen.first), &title, status, width, scale, ui.ctx().pixels_per_point(), estimate, true,
                );
                ui.painter().with_clip_rect(clip).galley(origin, galley, egui::Color32::WHITE);
                if paint_footer {
                    let proof = InstallReadableProof::observe(old_lines.as_ref(), key, batch, frame, &lines, clip);
                    let painted = proof.complete().then_some(key);
                    seen.finish_steam_presentation(previous, Some(key), painted);
                    result = confirmation(reviewed_footer_target(Some(key), previous, true, false),
                        frame != seen.first, false, "windows");
                    old_lines = Some(proof);
                }
                old = Some(seen);
            });
            textures.finish(&mut out);
            result
        };

        let withheld = Location::Review;
        let stable = |x| assert!(matches!(x, Location::Stable(_)));
        assert_eq!(step(10, 3, &cell, drive, 324.0, 1.25, 1.0, &estimate, 0, true), withheld);
        stable(step(11, 3, &cell, drive, 324.0, 1.25, 1.0, &estimate, 1, true));
        assert_eq!(step(12, 3, &cell, drive, 374.0, 1.5, 1.0, &estimate, 1, true), withheld);
        assert_eq!(step(13, 3, &cell, drive, 324.0, 1.25, 1.0, &estimate, 1, true), withheld,
            "a half-clipped final line cannot inherit the first layout's old proof after B");
        assert_eq!(step(14, 3, &cell, drive, 324.0, 1.25, 1.0, &estimate, 2, true), withheld);
        stable(step(15, 3, &cell, drive, 324.0, 1.25, 1.0, &estimate, 1, true));

        // A physical density change alone also exchanges the rendered text proof.
        assert_eq!(step(16, 3, &cell, drive, 324.0, 1.25, 1.5, &estimate, 1, true), withheld);
        assert_eq!(step(17, 3, &cell, drive, 324.0, 1.25, 1.5, &estimate, 0, true), withheld);
        stable(step(18, 3, &cell, drive, 324.0, 1.25, 1.5, &estimate, 1, true));

        // Recheck/estimate, target, and the new visit created by B/reopen each need their own read.
        assert_eq!(step(19, 3, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, true), withheld);
        assert_eq!(step(20, 3, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 0, true), withheld);
        stable(step(21, 3, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, true));
        assert_eq!(step(22, 4, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, true), withheld);
        assert_eq!(step(23, 4, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 0, true), withheld);
        stable(step(24, 4, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, true));

        // Simulates the production short-card early exit before footer paint.
        assert_eq!(step(25, 4, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, false), withheld);
        assert_eq!(step(26, 4, &next_cell, alternate, 324.0, 1.25, 1.5, &next_estimate, 1, true), withheld);
    }


    #[test]
    fn clipped_and_reopened_steam_destinations_reject_old_touch_release() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let row = Rect::from_min_size(pos2(24.0, 40.0), vec2(320.0, 70.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 560.0));
        let clipped = screen.intersect(Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, row.bottom() - 1.0)));
        let old_key = Id::unique(("bp-install-lib", 7, 42, 10, "fixture B"));
        let new_key = Id::unique(("bp-install-lib", 7, 42, 12, "fixture B"));
        let ev = |id, phase| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(id),
            phase, pos: row.center(), force: None };
        let mut last: Option<InstallTargetRow> = None;
        let mut step = |key, clip, events| {
            let mut accepted = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let mut state = InstallTargetRow { key, rect: row, clip, usable: true, contact: None };
                let paint_response = ui.interact(row.intersect(clip), key, egui::Sense::click());
                let current_full = install_row_fully_visible(row, clip)
                    && paint_response.enabled() && paint_response.interact_rect == row;
                let same = last.filter(|old| state.same_presentation(*old));
                let (down, released) = ui.input(|input| crate::bigpicture::recording_contact_edges(
                    &input.events, row, same.and_then(|previous| previous.contact), current_full && same.is_some(),
                ));
                state.contact = down;
                last = current_full.then_some(state);
                accepted = released;
            });
            textures.finish(&mut out);
            accepted
        };
        assert!(!step(old_key, screen, vec![]));
        assert!(!step(old_key, screen, vec![ev(9, TouchPhase::Start)]));
        assert!(!step(old_key, clipped, vec![ev(9, TouchPhase::Move)]));
        assert!(!step(new_key, screen, vec![ev(9, TouchPhase::End)]),
            "old touch cannot land on the rechecked/reopened destination");
        assert!(!step(new_key, screen, vec![ev(10, TouchPhase::Start)]));
        assert!(step(new_key, screen, vec![ev(10, TouchPhase::End)]));
    }
}

#[cfg(test)]
mod m55x_install_storage_return_tests {
    use super::*;
    use crate::builtin::library::install_storage::launcher_fixture;

    fn probe(path: &Path, mount: u64, available: u64) -> Probe {
        Ok((serde_json::from_value(serde_json::json!({
            "root": path, "canonical": path, "boot": "m55x-synthetic",
            "mount": mount, "unique_mount": mount, "mount_point": path,
            "device": mount, "root_inode": 2, "apps_inode": 3, "apps_device": mount,
        })).unwrap(), Space { available, allocation_unit: 4096 }))
    }

    #[test]
    fn storage_back_retains_removed_intent_not_approval_and_explicit_switch_owns_space() {
        launcher_fixture::run(|| {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let root = Path::new("/fixture/m55x/internal");
            let card = Path::new("/fixture/m55x/card");
            let other = Path::new("/fixture/m55x/other");
            let known = [root.to_owned(), other.to_owned()];
            let mut estimate = CurrentInstallEstimate { owner: 7, login: 11, app: 42, ..Default::default() };
            estimate.request.lower_bound = 100 << 20;
            estimate.request.total = Some(100 << 20);
            let need = install_required_bytes(estimate.bytes().lower_bound).unwrap();
            let internal = probe(root, 1, need * 4);
            let original = probe(card, 2, need * 2);
            let alternative = probe(other, 3, need + 1);
            let mut choice = PathBuf::new();
            let mut picker = Picker::default();
            let mut old = Picker::default();
            let mut step = |picker: &mut Picker, choice: &mut PathBuf, visit, force, returning| {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    refresh_install_probe_intent(picker, ui, visit, root, &known,
                        choice, force, true, returning);
                });
                textures.finish(&mut out);
                let mut jobs = launcher_fixture::take();
                assert_eq!(jobs.len(), 1);
                jobs.pop().unwrap()
            };
            let v1 = Some((7, 11, 20, 42));
            let v2 = Some((7, 11, 22, 42));
            assert!(step(&mut old, &mut choice, v1, false, false)
                .publish(vec![(root.to_owned(), internal.clone()), (card.to_owned(), original.clone())]));
            old.select(&mut choice, card, &original);
            assert!(scoped_install_location_readout(estimate.clone(), &old, &choice, false).ready);
            let old_pending = step(&mut old, &mut choice, v1, true, false);
            assert_eq!(choice, card);
            // Recovery clears the old plan. Direct Back gets a new visit.
            let fresh = step(&mut picker, &mut choice, v2, false, true);
            assert_eq!(choice, card, "direct Storage Back must retain the missing path");
            let busy = scoped_install_location_readout(estimate.clone(), &picker, &choice, false);
            assert_eq!((busy.available_bytes, busy.ready), (None, false));
            assert!(old_pending.publish(vec![(card.to_owned(), original.clone())]));
            assert!(picker.rows.get().is_none(), "retired worker cannot fill returned visit");
            assert!(fresh.publish(vec![(root.to_owned(), internal.clone()), (other.to_owned(), alternative.clone())]));
            let missing = scoped_install_location_readout(estimate.clone(), &picker, &choice, false);
            assert_eq!((missing.available_bytes, missing.ready), (None, false));
            assert_eq!(missing.issue.as_deref(), Some(t!("Target unavailable")));
            withdraw_unavailable_approval(&mut picker, &mut choice, None, false);
            assert_eq!(choice, card);
            assert!(!picker.marks_selected(&choice, root, &internal));
            assert!(!picker.marks_selected(&choice, other, &alternative));
            assert_eq!(confirmation(Some(Id::new("old-footer")), missing.ready, false, "windows"), Location::Review);
            picker.select(&mut choice, other, &alternative);
            let switched = scoped_install_location_readout(estimate.clone(), &picker, &choice, false);
            assert_eq!((choice.as_path(), switched.available_bytes, switched.ready), (other, Some(need + 1), true));
            let short = probe(other, 3, need - 1);
            let next = step(&mut picker, &mut choice, v2, true, false);
            assert_eq!(next.choice, other);
            assert!(next.publish(vec![(other.to_owned(), short.clone()), (root.to_owned(), internal.clone())]));
            let shrunk = scoped_install_location_readout(estimate.clone(), &picker, &choice, false);
            assert_eq!((shrunk.available_bytes, shrunk.ready), (Some(need - 1), false));
            withdraw_unavailable_approval(&mut picker, &mut choice, Some(&short), false);
            assert_eq!(choice, other);
            assert!(!picker.marks_selected(&choice, other, &short));
            assert!(!picker.marks_selected(&choice, root, &internal));
            let recovered = step(&mut picker, &mut choice, v2, true, false);
            assert!(recovered.publish(vec![(root.to_owned(), internal.clone()), (other.to_owned(), alternative.clone())]));
            assert!(!scoped_install_location_readout(estimate.clone(), &picker, &choice, false).ready);
            picker.select(&mut choice, other, &alternative);
            assert!(scoped_install_location_readout(estimate.clone(), &picker, &choice, false).ready);
            let unrelated = step(&mut picker, &mut choice, Some((8, 12, 23, 42)), false, false);
            assert!(choice.as_os_str().is_empty());
            assert!(unrelated.publish(vec![(other.to_owned(), alternative.clone())]));
            assert!(!scoped_install_location_readout(estimate, &picker, &choice, false).ready);
        });
    }
}
