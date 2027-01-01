//! Big Picture Downloads only. A missing card may block one reader, never
//! rendering or a second reader. No periodic worker and no filesystem writes.
use model::{AppId, InstallState, InstalledGame, SteamId};
use std::path::PathBuf;
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(10);
const VISIBLE_FOR: Duration = Duration::from_secs(12);
type BuildSample = (Instant, (u64, String));
type Volume = Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>;

fn public_beta_release<'a>(app: &'a model::OwnedApp, id: AppId, name: &str) -> Option<&'a model::Branch> {
    super::copy_update_plans::public_release_for_branch(app, id, name)
}

// A private metadata-only code check does not authorize an install. Only the
// live public catalog can identify a release; no fallback to public manifests.
fn public_beta_manifests(app: &model::OwnedApp, branch: &str) -> Option<Vec<(u32, u64, u64)>> {
    let mut exact = Vec::new();
    for depot in app.depots.iter().filter(|d| d.dlc_app.is_none() && !d.shared_install
        && !d.low_violence && d.is_global_realm()) {
        let mut entries = depot.manifests.iter().filter(|m| m.0 == branch);
        if let Some((_, gid, bytes)) = entries.next() {
            if *gid == 0 || depot.id == 0 || entries.next().is_some() { return None; }
            exact.push((depot.id, *gid, *bytes));
        }
    }
    exact.sort_unstable();
    (!exact.is_empty() && !exact.windows(2).any(|pair| pair[0].0 == pair[1].0)).then_some(exact)
}

fn current_beta_scope(state: &client::State, library_owner: Option<SteamId>,
    owner: SteamId, epoch: u64) -> bool {
    let live = owner != 0 && epoch != 0 && library_owner == Some(owner)
        && state.steam_id == owner && state.launch_epoch == epoch
        && state.online() && state.phase == client::state::Phase::LoggedIn
        && !state.account.is_empty() && state.account != "demo";
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let live = live && state.held.catalog_ready;
    live
}

fn exact_beta_copy(copies: &[InstalledGame], expected: &InstalledGame) -> bool {
    let mut matches = copies.iter().filter(|g| g.app_id == expected.app_id
        && (g.library == expected.library || g.install_dir == expected.install_dir));
    matches.next().is_some_and(|g| same_copy(g, expected)) && matches.next().is_none()
}

fn same_copy(a: &InstalledGame, b: &InstalledGame) -> bool {
    a.app_id == b.app_id
        && a.library == b.library
        && a.install_dir == b.install_dir
        && a.state == b.state
        && a.last_updated == b.last_updated
        && a.last_update_bytes == b.last_update_bytes
        && a.size_on_disk == b.size_on_disk
}

#[derive(Default)]
pub(super) struct Probe {
    owner: Option<SteamId>,
    epoch: u64,
    input: Arc<Vec<InstalledGame>>,
    volumes: Vec<(PathBuf, Volume)>,
    ready: Vec<Option<BuildSample>>,
    flight: Option<Flight>,
    retry: Option<Instant>,
}

struct Publication {
    index: usize,
    sample: BuildSample,
}

struct Flight {
    receive: mpsc::Receiver<Publication>,
    accepted: usize,
}

struct Request {
    input: Weak<Vec<InstalledGame>>,
    send: mpsc::Sender<Publication>,
}

impl Request {
    fn run(
        self,
        mut read: impl FnMut(&InstalledGame) -> (u64, String),
        mut now: impl FnMut() -> Instant,
        mut published: impl FnMut(),
    ) {
        let Some(games) = self.input.upgrade() else { return };
        for (index, game) in games.iter().enumerate() {
            if Arc::strong_count(&games) == 1 {
                return;
            }
            // A slow card cannot renew earlier evidence or delay its delivery.
            let sample = (now(), read(game));
            if Arc::strong_count(&games) == 1 || self.send.send(Publication { index, sample }).is_err() {
                return;
            }
            published();
        }
    }
}

impl Probe {
    pub(super) fn invalidate(&mut self) {
        // Keep the receiver until the old reader exits. Its response cannot
        // publish into a replacement snapshot, even if paths match again.
        self.owner = None;
        self.epoch = 0;
        self.input = Arc::default();
        self.volumes.clear();
        self.ready.clear();
        self.retry = None;
    }

    fn poll(&mut self, owner: SteamId, epoch: u64, rows: &[&InstalledGame], now: Instant, submit: impl FnOnce(Request)) {
        if self.owner.is_some()
            && (self.owner != Some(owner) || self.epoch != epoch
                || self.input.len() != rows.len()
                || self.input.iter().zip(rows).any(|(a, b)| !same_copy(a, b))
                // Cached discovery identity only. No filesystem work on the UI thread.
                || self.volumes.iter().any(|(root, seen)| &local::odin_storage::scanned_library(root) != seen))
        {
            self.invalidate();
        }
        if let Some(flight) = &mut self.flight {
            loop {
                match flight.receive.try_recv() {
                    Ok(item) => {
                        // Check the current snapshot above before merging any item.
                        // After invalidation, drain without letting the old lane
                        // repopulate a replacement, even if the paths match.
                        if self.owner.is_some() && item.index == flight.accepted {
                            if let Some(row) = self.ready.get_mut(item.index) {
                                *row = Some(item.sample);
                                flight.accepted += 1;
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => return,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
            if self.owner.is_some() {
                self.retry = (flight.accepted != self.input.len()).then(|| now + FRESH);
            }
            // A partial publication does not end the flight or queue more work.
            self.flight = None;
        }
        if owner == 0 || epoch == 0
            || rows.is_empty()
            || self.retry.is_some_and(|t| now < t)
            || (self.ready.len() == rows.len() && self.ready.iter().all(|row| {
                row.as_ref().is_some_and(|(at, _)| now.saturating_duration_since(*at) < FRESH)
            }))
        {
            return;
        }
        if self.owner.is_none() {
            self.owner = Some(owner);
            self.epoch = epoch;
            self.input = Arc::new(rows.iter().map(|g| (*g).clone()).collect());
            self.ready = vec![None; rows.len()];
            for game in rows {
                if !self.volumes.iter().any(|(root, _)| *root == game.library) {
                    self.volumes.push((game.library.clone(), local::odin_storage::scanned_library(&game.library)));
                }
            }
        }
        let (send, recv) = mpsc::channel();
        self.flight = Some(Flight { receive: recv, accepted: 0 });
        submit(Request {
            input: Arc::downgrade(&self.input),
            send,
        });
    }

    fn get(&self, owner: SteamId, epoch: u64, index: usize, game: &InstalledGame, now: Instant) -> Option<&(u64, String)> {
        if owner == 0 || epoch == 0 || self.owner != Some(owner) || self.epoch != epoch || !same_copy(self.input.get(index)?, game) {
            return None;
        }
        let (at, value) = self.ready.get(index)?.as_ref()?;
        (now.saturating_duration_since(*at) < VISIBLE_FOR).then_some(value)
    }

    pub(super) fn get_fresh(&self, owner: SteamId, epoch: u64, game: &InstalledGame, now: Instant) -> Option<&(u64, String)> {
        if owner == 0 || epoch == 0 || self.owner != Some(owner) || self.epoch != epoch {
            return None;
        }
        let mut matches = self.input.iter().enumerate().filter(|(_, row)| same_copy(row, game));
        let (index, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let (at, value) = self.ready.get(index)?.as_ref()?;
        (now.saturating_duration_since(*at) < VISIBLE_FOR).then_some(value)
    }

    fn expiry_repaint_after(&self, now: Instant) -> Option<Duration> {
        self.ready.iter().flatten().filter_map(|(at, _)| {
            VISIBLE_FOR.checked_sub(now.saturating_duration_since(*at))
                .filter(|delay| !delay.is_zero())
        }).min()
    }
}

type UpdateRow = (AppId, String, u64, PathBuf, bool);

// The generic queue uses the saved branch preference, or the installed branch
// when there is no preference. A different selection belongs to Properties'
// explicit branch-switch review, not the generic update button.
fn generic_branch_matches(selected: &str, observed: Option<&(u64, String)>) -> bool {
    super::copy_update_plans::generic_branch_matches(selected, observed)
}

// Presentation-only identity. A changed build, preference, manifest or copy
// may leave all five visible update-row fields unchanged.
fn update_target_id(game: &InstalledGame, selected: &str,
    observed: Option<&(u64, String)>, app: Option<&model::OwnedApp>) -> egui::Id {
    let branch = observed.map(|(_, branch)| branch.as_str()).unwrap_or(selected);
    let mut release: Vec<_> = app.into_iter().flat_map(|app| app.branches.iter())
        .filter(|b| b.name == branch)
        .map(|b| (b.build_id, b.updated, b.password)).collect();
    release.sort_unstable();
    let manifests = app.and_then(|app| public_beta_manifests(app, branch));
    egui::Id::new((game.app_id, &game.library, &game.install_dir, game.state as u8,
        game.size_on_disk, game.last_updated, game.last_update_bytes, selected, observed, release, manifests))
}

#[derive(Clone, Copy)]
struct UpdateSourceReceipt {
    owner: SteamId,
    epoch: u64,
    frame: u64,
    pass: u64,
    current_library: bool,
    rows: egui::Id,
    targets: egui::Id,
}

impl UpdateSourceReceipt {
    fn matches(self, owner: SteamId, epoch: u64, frame: u64, pass: u64, rows: &[UpdateRow]) -> bool {
        self.current_library && self.owner == owner && self.epoch == epoch
            && self.frame == frame && self.pass == pass && self.rows == egui::Id::new(rows)
    }
}

fn update_source_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("bp-update-source", ctx.viewport_id()))
}

// A held press on "Update all" must not authorize a revised list, release,
// preference or replacement volume. The existing queue still checks the live target.
#[derive(Clone)]
struct UpdateView {
    scope: egui::Id,
    volumes: Vec<Volume>,
    first: u64,
    frame: u64,
}

impl UpdateView {
    fn follow(&mut self, old: &Self) {
        if old.scope == self.scope && old.volumes == self.volumes
            && (old.frame..=old.frame.saturating_add(1)).contains(&self.frame)
        {
            self.first = old.first;
        }
    }
}

// The actor's accepted scoped move owns this app, not one selected library
// path. State retains terminal snapshots for readback; only its active moving
// membership is authority to suppress scheduling. Keep the terminal ticket in
// the presentation identity so even an accepted+completed move between paints
// retires an old gesture. Progress within that ticket is not a new identity.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn update_move_identity(state: &client::State, app_id: AppId) -> Option<(u64, bool)> {
    if state.steam_id == 0 || state.launch_epoch == 0 || state.phase != client::state::Phase::LoggedIn { return None; }
    let snapshot = state.move_status(app_id)?;
    let ticket = &snapshot.ticket;
    if ticket.app() != app_id || !ticket.matches_session(state.steam_id, state.launch_epoch) { return None; }
    Some((ticket.job(), state.moving.contains_key(&app_id) && !snapshot.phase.is_terminal()))
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn update_move_identity(_state: &client::State, _app_id: AppId) -> Option<(u64, bool)> {
    None
}

fn update_move_scope(state: &client::State, rows: &[UpdateRow]) -> Vec<(AppId, u64, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut moves: Vec<_> = rows.iter().filter_map(|row| {
        if !seen.insert(row.0) { return None; }
        update_move_identity(state, row.0).map(|(ticket, active)| (row.0, ticket, active))
    }).collect();
    moves.sort_unstable_by_key(|row| row.0);
    moves
}

// Same app-wide filtering as the authority above, independent of copy paths,
// names, elapsed progress or the asynchronous scheduler sweep. None in the
// output is the one unambiguous available window (not a fictitious booking).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn project_deferred_update_labels<T>(
    candidates: impl IntoIterator<Item = (AppId, PathBuf, Option<T>)>,
    moving: impl Fn(AppId) -> bool,
) -> std::collections::HashMap<(AppId, PathBuf), Option<T>> {
    let mut out = std::collections::HashMap::new();
    let mut planned_apps = std::collections::HashSet::new();
    let mut unbooked_by_app: std::collections::HashMap<AppId, Vec<PathBuf>> =
        std::collections::HashMap::new();
    for (id, library, booked) in candidates {
        if moving(id) { continue; }
        if let Some(at) = booked {
            planned_apps.insert(id);
            out.insert((id, library), Some(at));
        } else {
            unbooked_by_app.entry(id).or_default().push(library);
        }
    }
    // Only advertise an unbooked window on a copy when no sibling copy is
    // already booked and the automatic target copy is unambiguous.
    for (id, libs) in unbooked_by_app {
        if !planned_apps.contains(&id) && libs.len() == 1 {
            out.insert((id, libs[0].clone()), None);
        }
    }
    out
}

impl super::Library {
    /// Same accepted per-App move identity used by Downloads. A terminal
    /// ticket remains receipt evidence even if no active move was ever painted.
    pub(crate) fn detail_move_stamp(state: &client::State, app_id: AppId) -> Option<(u64, bool)> {
        update_move_identity(state, app_id)
    }

    /// Read-only per-App eligibility for the Downloads projection and the
    /// subsequent screen's single/batch controls. No scan or storage action.
    pub(crate) fn update_blocked_by_move(state: &client::State, app_id: AppId) -> bool {
        update_move_identity(state, app_id).is_some_and(|(_, active)| active)
    }

    /// Read back the actual preference in the current Library, never the
    /// selection painted by the previous frame. This changes no installed files.
    pub(crate) fn select_public_beta(&mut self, ctx: &extensions::Ctx, owner: SteamId, epoch: u64,
        id: AppId, previous: &str, name: &str, build: u64, updated: u64) -> bool {
        if !current_beta_scope(ctx.state, self.account, owner, epoch)
            || self.is_app_busy(ctx, id) || self.launch_dialog_pending() || ctx.state.download_held(id)
            || self.game_manage_snapshot(id).dlc_pending
            || self.game_manage_snapshot(id).branch != previous
            || !ctx.state.apps.as_ref().and_then(|apps| apps.get(&id))
                .and_then(|app| public_beta_release(app, id, name))
                .is_some_and(|branch| branch.build_id == build && branch.updated == updated) {
            return false;
        }
        self.try_set_game_branch(owner, id, previous, name)
            && self.game_manage_snapshot(id).branch == name
    }

    /// Use the existing install-plan admission, not the older void Apply
    /// helper (which can cancel an existing task and then return early).
    /// True means a local request was issued, not a worker/installation receipt.
    pub(crate) fn submit_public_beta_switch(&mut self, ctx: &mut extensions::Ctx,
        owner: SteamId, epoch: u64, game: &InstalledGame, installed_build: &(u64, String),
        name: &str, build: u64, updated: u64, manifests: &[(u32, u64, u64)],
        expected_volume: Option<&local::odin_storage::LibraryId>) -> bool {
        let id = game.app_id;
        if !current_beta_scope(ctx.state, self.account, owner, epoch)
            || self.is_app_busy(ctx, id) || self.launch_dialog_pending()
            || ctx.state.download_held(id)
            || self.game_manage_snapshot(id).dlc_pending
            || self.game_manage_snapshot(id).branch != name
            || installed_build.0 == 0 || installed_build.1 == name
            || ctx.local.incomplete_scans.contains(&game.library) {
            return false;
        }
        let Some(app) = ctx.state.apps.as_ref().and_then(|apps| apps.get(&id)) else { return false; };
        if !public_beta_release(app, id, name)
            .is_some_and(|branch| branch.build_id == build && branch.updated == updated)
            || public_beta_manifests(app, name).as_deref() != Some(manifests) {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let copies = if ctx.local.installations.iter().any(|g| g.app_id == id) {
            &ctx.local.installations
        } else { &ctx.local.games };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let copies = &ctx.local.games;
        if !exact_beta_copy(copies, game) { return false; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !ctx.state.held.catalog_ready || expected_volume.is_none()
            || local::odin_storage::scanned_library(&game.library).ok().as_ref() != expected_volume {
            return false;
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = expected_volume;
        // Manifest readback at the explicit Apply edge, never a desired build
        // or an earlier cached value. The existing queue validates Target too.
        if &local::manage::installed_build(game) != installed_build { return false; }
        // This is an explicit update of the exact existing copy, not a new
        // installation picker. Its current build/manifest/volume evidence was
        // checked above; a new-install estimate is neither available nor a
        // substitute for that evidence.
        self.queue_install_as(ctx, id, Some(game.library.clone()), String::new(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None)
    }

    /// Pure projection of the existing Downloads build probe and actor booking.
    /// Do not schedule a scan, read a manifest, or issue an install from rendering.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn deferred_update_labels(&self, state: &client::State)
        -> std::collections::HashMap<(AppId, PathBuf), super::DownloadTiming> {
        let out = std::collections::HashMap::new();
        let Some(flags) = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| *f)) else { return out; };
        let Some(rules) = self.auto_update_rules(state, flags) else { return out; };
        if !rules.gate || !current_beta_scope(state, self.account, rules.owner, rules.epoch) { return out; }
        let Some((from, to)) = rules.window.filter(|&(a,b)| a < 24 && b < 24 && a != b) else { return out; };
        let window = client::download::ScheduleWindow::from_hours(from, to);
        let live = client::download::active_throttle_policy();
        if !live.auto_updates_enabled || live.allowed_window != Some(window) { return out; }
        let now = Instant::now();
        let probe = &self.download_builds;
        let mut candidates = Vec::new();
        for (index, game) in probe.input.iter().enumerate() {
            let id = game.app_id;
            let pref = self.games.get(&id);
            if Self::update_blocked_by_move(state, id)
                || !Self::automatic_update_intent(pref.map_or(0, |s| s.auto_update), rules.inherited)
                || state.download_held(id) || state.download_queue.contains(&id)
                || state.held.worker().is_some_and(|(a, _)| a == id) { continue; }
            let Some((installed, branch)) = probe.get(rules.owner, rules.epoch, index, game, now) else { continue; };
            if *installed == 0 || pref.is_some_and(|s| !s.branch.is_empty() && s.branch != *branch) { continue; }
            let Some(app) = state.apps.as_ref().and_then(|apps| apps.get(&id)).filter(|a| a.app_id == id && !a.is_dlc()) else { continue; };
            let Some(release) = client::download::auto_guard::Release::lookup(branch, &app.branches) else { continue; };
            if game.state != InstallState::UpdateRequired && release.build_id == *installed { continue; }
            if state.held.skip_auto(id, Some(&release)) { continue; }
            let Some(volume) = probe.volumes.iter().find(|(p, _)| p == &game.library).and_then(|(_, vol)| vol.as_ref().ok()) else { continue; };
            let booking = self.auto_queued.planned_local_time(
                rules.owner, rules.epoch, id, &game.library, &release, window, volume);
            candidates.push((id, game.library.clone(), booking));
        }
        project_deferred_update_labels(candidates, |id| Self::update_blocked_by_move(state, id))
            .into_iter().map(|(copy, booking)| (copy, match booking {
                Some(at) => super::DownloadTiming::Planned(at),
                None => super::DownloadTiming::AvailableWindow(from, to),
            })).collect()
    }

    pub(crate) fn update_controls(
        ctx: &egui::Context, state: &client::State, active: bool,
        rows: &[(AppId, String, u64, PathBuf, bool)],
    ) -> (egui::Id, bool) {
        Self::update_controls_with_volumes(ctx, state, active, rows,
            |path| local::odin_storage::scanned_library(path))
    }

    // Isolate the existing volume lookup for offline fixture replay of the
    // actual source/gesture control (no filesystem access in the fixture).
    fn update_controls_with_volumes(
        ctx: &egui::Context, state: &client::State, active: bool, rows: &[UpdateRow],
        volume_lookup: impl FnMut(&std::path::Path) -> Volume,
    ) -> (egui::Id, bool) {
        let frame = ctx.cumulative_frame_nr();
        let pass = ctx.cumulative_pass_nr();
        let key = update_source_key(ctx);
        let source = ctx.data(|data| data.get_temp::<UpdateSourceReceipt>(key))
            .filter(|receipt| receipt.matches(state.steam_id, state.launch_epoch, frame, pass, rows));
        let interactive = ctx.current_pass_index() == 0 && !ctx.will_discard();
        // Keep the painted row identity across a non-interactive extra pass.
        let active = active && source.is_some() && state.online()
            && ctx.viewport_id() == egui::ViewportId::ROOT
            && state.steam_id != 0 && state.launch_epoch != 0
            && state.account != "demo" && state.phase == client::state::Phase::LoggedIn;
        let scope = egui::Id::unique(("bp-update-list", state.steam_id, state.launch_epoch,
            state.held.visit(), state.online(), active, rows, source.map(|receipt| receipt.targets)));
        // No unrelated app, or per-byte progress tick, retires this list.
        // Relevant start/end (including an entire move between frames) does.
        let moves = update_move_scope(state, rows);
        let scope = if moves.is_empty() { scope } else { scope.with(moves) };
        let mut seen = std::collections::HashSet::new();
        let volumes = rows.iter().map(|row| row.3.as_path()).filter(|path| seen.insert(*path))
            .map(volume_lookup).collect();
        let mut view = UpdateView { scope, volumes, first: frame, frame };
        let first = ctx.data_mut(|data| {
            let key = egui::Id::unique("bp-update-view");
            if let Some(old) = data.get_temp::<UpdateView>(key) { view.follow(&old); }
            let first = view.first;
            data.insert_temp(key, view);
            first
        });
        if active && first == frame { ctx.request_repaint(); }
        (scope.with(first), active && interactive && frame > first)
    }

    pub(crate) fn games_needing_update(&mut self, ctx: &extensions::Ctx) -> Vec<(AppId, String, u64, PathBuf, bool)> {
        let state = ctx.state;
        let now = Instant::now();
        let inventory = if !ctx.local.installations.is_empty() {
            &ctx.local.installations
        } else {
            &ctx.local.games
        };
        let mut volume_ids: std::collections::HashMap<&std::path::Path, local::odin_storage::LibraryId> =
            std::collections::HashMap::new();
        for g in inventory {
            if !volume_ids.contains_key(g.library.as_path())
                && let Ok(vol) = local::odin_storage::scanned_library(&g.library)
            {
                volume_ids.insert(g.library.as_path(), vol);
            }
        }
        let volume_of = |root: &std::path::Path| {
            volume_ids.get(root).map(super::copy_update_plans::volume_witness)
        };
        let is_excluded_app = |id: AppId| {
            crate::builtin::is_soundtrack_app(&ctx.state, &ctx.local, id)
                || state.download_queue.contains(&id)
                || state.download_held(id)
                || state.held.worker().is_some_and(|(app, _)| app == id)
                || state
                    .downloads
                    .get(&id)
                    .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
        };
        let mut rows = Vec::new();
        for g in inventory {
            let id = g.app_id;
            if is_excluded_app(id) {
                continue;
            }
            if super::copy_update_plans::validate_copy_identity(
                inventory,
                &ctx.local.libraries,
                &ctx.local.incomplete_scans,
                g,
                true,
                true,
                &volume_of,
            )
            .is_err()
            {
                continue;
            }
            if g.state == InstallState::UpdateRequired || (g.state == InstallState::Installed
                && state.steam_id != 0 && state.account != "demo"
                && state.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|app| !app.is_dlc()))
            {
                // Required rows need the same copy/branch witness as optional
                // catalog updates whenever explicit alternative selection exists.
                rows.push(g);
            }
        }
        let egui = self.egui.as_ref();
        let (probe_owner, probe_epoch) = if current_beta_scope(state, self.account, state.steam_id, state.launch_epoch) {
            (state.steam_id, state.launch_epoch)
        } else { (0, 0) };
        self.download_builds.poll(probe_owner, probe_epoch, &rows, now, |request| {
            let repaint = egui.cloned();
            let _ = std::thread::Builder::new().name("download-builds".into()).spawn(move || {
                request.run(local::manage::installed_build, Instant::now, || {
                    if let Some(ctx) = &repaint {
                        ctx.request_repaint();
                    }
                });
                // Wake once more after the sender closes so the UI can retire it.
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            });
        });
        if let Some(ctx) = egui {
            if let Some(delay) = self.download_builds.expiry_repaint_after(now) {
                // Withdraw stale evidence even if its successor is still blocked.
                ctx.request_repaint_after(delay);
            }
        }
        let probe_index: std::collections::HashMap<(AppId, &std::path::Path, &std::path::Path), usize> = rows
            .iter()
            .enumerate()
            .map(|(idx, g)| ((g.app_id, g.library.as_path(), g.install_dir.as_path()), idx))
            .collect();
        let plan_input = super::copy_update_plans::CopyPlanInput {
            all_copies: inventory,
            preferred_games: &ctx.local.games,
            libraries: &ctx.local.libraries,
            incomplete_scans: &ctx.local.incomplete_scans,
            steam_root: &ctx.local.steam_root,
            online: state.online(),
            strict_layout: true,
            require_volume: true,
            allow_catalog_available: probe_owner != 0,
        };
        let candidates = super::copy_update_plans::plan_copy_updates(
            &plan_input,
            is_excluded_app,
            |id| state.apps.as_ref().and_then(|apps| apps.get(&id)),
            |id, fallback| state.app_name(id).unwrap_or(fallback).to_owned(),
            |id| self.games.get(&id).map(|settings| settings.branch.as_str()).unwrap_or(""),
            &volume_of,
            |game| {
                probe_index
                    .get(&(game.app_id, game.library.as_path(), game.install_dir.as_path()))
                    .and_then(|&idx| self.download_builds.get(probe_owner, probe_epoch, idx, game, now))
                    .cloned()
            },
        );
        let mut out = Vec::with_capacity(candidates.len());
        let mut targets = Vec::with_capacity(candidates.len());
        for candidate in &candidates {
            out.push(candidate.to_update_row());
            let target_id = probe_index
                .get(&(candidate.app_id, candidate.library.as_path(), candidate.install_dir.as_path()))
                .map(|&idx| {
                    let game = rows[idx];
                    let observed = self.download_builds.get(probe_owner, probe_epoch, idx, game, now);
                    let app = state.apps.as_ref().and_then(|apps| apps.get(&game.app_id));
                    let selected = self.games.get(&game.app_id).map(|s| s.branch.as_str()).unwrap_or("");
                    egui::Id::new((
                        update_target_id(game, selected, observed, app),
                        candidate.receipt_fingerprint(),
                    ))
                })
                .unwrap_or_else(|| candidate.receipt_fingerprint());
            targets.push(target_id);
        }
        if let Some(ctx) = egui {
            let frame = ctx.cumulative_frame_nr();
            let pass = ctx.cumulative_pass_nr();
            let key = update_source_key(ctx);
            let receipt = UpdateSourceReceipt {
                owner: state.steam_id, epoch: state.launch_epoch, frame, pass,
                current_library: probe_owner != 0,
                rows: egui::Id::new(out.as_slice()),
                targets: egui::Id::new(&targets),
            };
            ctx.data_mut(|data| data.insert_temp(key, receipt));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(id: AppId) -> InstalledGame {
        InstalledGame {
            app_id: id,
            name: String::new(),
            library: "sample".into(),
            install_dir: "sample/game".into(),
            size_on_disk: 1,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn w40_beta_exact_public_catalog_and_copy_are_not_private_access_receipts() {
        let public = model::Branch { name: "public".into(), build_id: 100, ..Default::default() };
        let preview = model::Branch { name: "preview".into(), build_id: 101, ..Default::default() };
        let mut app = model::OwnedApp { app_id: 42, branches: vec![public.clone(), preview.clone()],
            depots: vec![model::DepotInfo { id: 11, manifests: vec![("public".into(), 30, 99),
                ("preview".into(), 31, 100)], ..Default::default() }], ..Default::default() };
        assert_eq!(public_beta_release(&app, 42, "public").unwrap().build_id, 100);
        assert_eq!(public_beta_manifests(&app, "preview"), Some(vec![(11, 31, 100)]));
        app.branches.push(model::Branch { password: true, ..preview.clone() });
        assert!(public_beta_release(&app, 42, "preview").is_none());
        assert!(public_beta_release(&app, 43, "public").is_none());
        app.branches.pop();
        app.branches[1].password = true;
        assert!(public_beta_release(&app, 42, "preview").is_none());
        assert!(public_beta_manifests(&app, "missing").is_none());
        app.depots[0].manifests[1].1 = 0;
        assert!(public_beta_manifests(&app, "preview").is_none());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.launch_epoch = 11;
        state.link = client::Link::Online;
        state.account = "fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            state.held.catalog_ready = true;
        }
        assert!(current_beta_scope(&state, Some(7), 7, 11));
        assert!(!current_beta_scope(&state, Some(8), 7, 11));
        assert!(!current_beta_scope(&state, Some(7), 7, 10));
        state.link = client::Link::Offline;
        assert!(!current_beta_scope(&state, Some(7), 7, 11));
        let g = game(42);
        assert!(exact_beta_copy(std::slice::from_ref(&g), &g));
        let mut other = g.clone();
        other.install_dir = "sample/replacement".into();
        assert!(!exact_beta_copy(&[other.clone()], &g));
        assert!(!exact_beta_copy(&[g.clone(), other], &g));
    }

    #[test]
    fn w40_beta_build_probe_retires_same_owner_relogin_and_old_worker() {
        let mut p = Probe::default();
        let g = game(42);
        let now = Instant::now();
        let mut old = None;
        p.poll(7, 10, &[&g], now, |job| old = Some(job));
        p.poll(7, 11, &[&g], now, |_| panic!("old worker still owns lane"));
        old.unwrap().run(|_| panic!("retired generation cannot read"), || now, || {});
        p.poll(7, 11, &[&g], now, |job| job.run(|_| (20, "public".into()), || now, || {}));
        p.poll(7, 11, &[&g], now, |_| panic!("already observed"));
        assert!(p.get(7, 10, 0, &g, now).is_none());
        assert_eq!(p.get(7, 11, 0, &g, now).unwrap().0, 20);
    }

    #[test]
    fn stalled_reader_does_not_queue_more_work_or_publish_to_a_replacement() {
        let mut p = Probe::default();
        let g = game(1);
        let now = Instant::now();
        let mut held = None;
        p.poll(7, 1, &[&g], now, |job| held = Some(job));
        for _ in 0..1000 {
            p.poll(7, 1, &[&g], now, |_| panic!("duplicate job"));
        }
        p.poll(8, 1, &[&g], now, |_| panic!("concurrent job"));
        held.unwrap().run(|_| panic!("obsolete work"), || now, || {});
        p.poll(8, 1, &[&g], now, |job| job.run(|_| (12, "beta".into()), || now, || {}));
        assert!(p.get(8, 1, 0, &g, now).is_none());
        p.poll(8, 1, &[&g], now, |_| panic!("unexpected retry"));
        assert_eq!(p.get(8, 1, 0, &g, now).unwrap().0, 12);
        let mut moved = g.clone();
        moved.library = "other".into();
        p.poll(8, 1, &[&moved], now, drop);
        assert!(p.get(8, 1, 0, &moved, now).is_none());
    }

    #[test]
    fn download_probe_never_borrows_another_copys_build_or_refresh_time() {
        let first = game(42);
        let mut card = first.clone();
        card.library = "card".into();
        card.install_dir = "card/game".into();
        let at = Instant::now();
        let later = at + FRESH + Duration::from_secs(2);
        let p = Probe {
            owner: Some(7),
            epoch: 1,
            input: Arc::new(vec![first.clone(), card.clone()]),
            ready: vec![Some((at, (101, "public".into()))), Some((later, (202, "beta".into())))],
            ..Default::default()
        };
        assert!(p.get(7, 1, 0, &first, later).is_none());
        assert_eq!(p.get(7, 1, 1, &card, later).unwrap().0, 202);
        assert!(p.get(7, 1, 1, &first, later).is_none());
        assert!(p.get(8, 1, 1, &card, later).is_none());
        card.last_update_bytes = Some(17);
        assert!(p.get(7, 1, 1, &card, later).is_none());
    }

    #[test]
    fn slow_refresh_expires_and_disconnected_reader_backs_off() {
        let mut p = Probe::default();
        let g = game(1);
        let at = Instant::now();
        p.poll(7, 1, &[&g], at, |job| job.run(|_| (1, "public".into()), || at, || {}));
        p.poll(7, 1, &[&g], at, |_| panic!("still fresh"));
        let mut slow = None;
        p.poll(7, 1, &[&g], at + FRESH, |job| slow = Some(job));
        assert!(p.get(7, 1, 0, &g, at + FRESH).is_some());
        assert!(p.get(7, 1, 0, &g, at + FRESH + Duration::from_secs(2)).is_none());
        drop(slow);
        p.poll(7, 1, &[&g], at + FRESH, |_| panic!("immediate retry"));
        p.poll(7, 1, &[&g], at + FRESH + Duration::from_secs(1), |_| panic!("busy retry"));
        let mut retried = false;
        p.poll(7, 1, &[&g], at + FRESH * 2, |_| retried = true);
        assert!(retried);
    }

    #[test]
    fn w52_generic_update_does_not_apply_a_different_selected_branch_or_reuse_copy() {
        let installed = (101, "public".to_owned());
        assert!(generic_branch_matches("", None)); // existing local required marker
        assert!(generic_branch_matches("public", Some(&installed)));
        assert!(!generic_branch_matches("preview", Some(&installed)));
        assert!(!generic_branch_matches("public", None));
        assert!(!generic_branch_matches("public", Some(&(0, "public".into()))));
        let g = game(42);
        let mut app = model::OwnedApp { app_id: 42, branches: vec![
            model::Branch { name: "public".into(), build_id: 102, updated: 6, ..Default::default() },
        ], depots: vec![model::DepotInfo { id: 11, manifests: vec![("public".into(), 31, 100)],
            ..Default::default() }], ..Default::default() };
        let old = update_target_id(&g, "", Some(&installed), Some(&app));
        let same = update_target_id(&g.clone(), "", Some(&installed), Some(&app));
        assert_eq!(old, same);
        assert_ne!(old, update_target_id(&g, "public", Some(&installed), Some(&app)));
        let mut replacement = g.clone();
        replacement.install_dir = "synthetic/replacement".into();
        assert_ne!(old, update_target_id(&replacement, "", Some(&installed), Some(&app)));
        app.branches[0].build_id += 1;
        assert_ne!(old, update_target_id(&g, "", Some(&installed), Some(&app)));
        app.branches[0].build_id -= 1;
        app.depots[0].manifests[0].1 += 1;
        assert_ne!(old, update_target_id(&g, "", Some(&installed), Some(&app)));

        let rows = vec![(42, "sample".into(), 1, g.library, false)];
        let receipt = UpdateSourceReceipt { owner: 7, epoch: 9, frame: 11, pass: 12, current_library: true,
            rows: egui::Id::new(rows.as_slice()), targets: old };
        assert!(!(UpdateSourceReceipt { current_library: false, ..receipt }).matches(7, 9, 11, 12, &rows));
        assert!(receipt.matches(7, 9, 11, 12, &rows));
        assert!(!receipt.matches(7, 9, 12, 12, &rows));
        assert!(!receipt.matches(7, 9, 11, 13, &rows));
        assert!(!receipt.matches(7, 10, 11, 12, &rows));
        assert!(!receipt.matches(8, 9, 11, 12, &rows));
        let mut other = rows.clone();
        other[0].4 = true;
        assert!(!receipt.matches(7, 9, 11, 12, &other));
    }

    #[test]
    fn update_controls_do_not_transfer_a_press_between_accounts_lists_or_disks() {
        let make = |owner: u64, apps: &[u32], frame| UpdateView {
            scope: egui::Id::unique((owner, apps)), volumes: vec![Err(local::odin_storage::StorageError::Unavailable)],
            first: frame, frame,
        };
        let before = make(7, &[1, 2], 10);
        let mut same = make(7, &[1, 2], 11);
        same.follow(&before);
        assert_eq!(same.first, 10);
        let mut changed_disk = make(7, &[1, 2], 11);
        changed_disk.volumes[0] = Err(local::odin_storage::StorageError::LibraryChanged);
        for mut next in [make(8, &[1, 2], 11), make(7, &[1, 3], 11), make(7, &[1, 2], 13), changed_disk] {
            next.follow(&before);
            assert_eq!(next.first, next.frame);
        }
    }

    #[test]
    fn m38x_deferred_projection_retires_all_copies_not_other_apps() {
        let first = PathBuf::from("fixture/P");
        let sibling = PathBuf::from("fixture/Q");
        let same_title_other_app = PathBuf::from("fixture/R");
        let other_window = PathBuf::from("fixture/S");
        let candidates = vec![
            (42,first.clone(),Some(123u64)), (42,sibling.clone(),None),
            (43,same_title_other_app.clone(),Some(456)),
            (44,other_window.clone(),None),
        ];
        let before = project_deferred_update_labels(candidates.clone(), |_|false);
        assert_eq!(before.get(&(42,first.clone())),Some(&Some(123)));
        assert!(!before.contains_key(&(42,sibling.clone())),"booked copy suppresses an ambiguous sibling window");
        assert_eq!(before.get(&(43,same_title_other_app.clone())),Some(&Some(456)));
        assert_eq!(before.get(&(44,other_window.clone())),Some(&None));
        let moved = project_deferred_update_labels(candidates, |id|id==42);
        assert_eq!(moved.len(),2);
        assert!(!moved.contains_key(&(42,first.clone())) && !moved.contains_key(&(42,sibling.clone())));
        assert_eq!(moved.get(&(43,same_title_other_app)),Some(&Some(456)));
        assert_eq!(moved.get(&(44,other_window)),Some(&None));
        let both_booked = vec![(42,first.clone(),Some(1)),(42,sibling.clone(),Some(2))];
        assert_eq!(project_deferred_update_labels(both_booked.clone(), |_|false).len(),2);
        assert!(project_deferred_update_labels(both_booked, |id|id==42).is_empty());
        let unbooked = vec![(42,sibling.clone(),None::<u64>)];
        assert_eq!(project_deferred_update_labels(unbooked.clone(), |_|false).get(&(42,sibling)),Some(&None));
        assert!(project_deferred_update_labels(unbooked, |id|id==42).is_empty());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn m38x_accepted_move_retires_projection_and_actual_control_version() {
        use client::odin_storage::{MoveTicket, MoveSnapshot, Selection};
        use local::manage::{MovePhase, Progress};
        // Only in-memory synthetic identities, not Selection::capture or
        // scanned_library. This is the existing actor's real State reducer.
        let volume = |root: &str, mount: u64| -> local::odin_storage::LibraryId {
            serde_json::from_value(serde_json::json!({
                "root":root,"canonical":root,"boot":"fixture-boot","mount":mount,
                "unique_mount":mount,"mount_point":"/fixture","device":mount,
                "root_inode":1,"apps_inode":2,"apps_device":mount
            })).unwrap()
        };
        let mut a = game(42);
        a.name="Same title".into();
        a.library="/fixture/P".into();
        a.install_dir="/fixture/P/steamapps/common/Title".into();
        a.state=InstallState::UpdateRequired;
        let mut q=a.clone();
        q.library="/fixture/Q".into();
        q.install_dir="/fixture/Q/steamapps/common/Title".into();
        let mut b=q.clone();
        b.app_id=43;
        b.library="/fixture/B".into();
        b.install_dir="/fixture/B/steamapps/common/Title".into();
        let mut c=game(44);
        c.library="/fixture/C".into();c.install_dir="/fixture/C/steamapps/common/Other".into();
        let mut other=game(77);
        other.library="/fixture/other".into();other.install_dir="/fixture/other/steamapps/common/Other".into();
        let ticket = |owner,epoch,job,source:&InstalledGame| {
            let source_root=source.library.to_str().unwrap();
            MoveTicket::new(owner,epoch,source.app_id,job,
                Selection::selected(volume(source_root,10),volume("/fixture/destination",20)).unwrap(),source)
        };
        let snap = |ticket:MoveTicket,phase:MovePhase,done_bytes:u64| {
            let mut s=MoveSnapshot::read(ticket,&Progress::default());
            s.phase=phase;s.done_bytes=done_bytes;s.total_bytes=64;s
        };
        let mut state=client::State::default();
        state.steam_id=7;state.launch_epoch=9;state.account="fixture".into();
        state.phase=client::state::Phase::LoggedIn;state.link=client::Link::Online;
        let rows=vec![
            (a.app_id,a.name.clone(),a.size_on_disk,a.library.clone(),true),
            (q.app_id,q.name.clone(),q.size_on_disk,q.library.clone(),true),
            (b.app_id,b.name.clone(),b.size_on_disk,b.library.clone(),true),
            (c.app_id,c.name.clone(),c.size_on_disk,c.library.clone(),true),
        ];
        assert_eq!(rows[0].1,rows[2].1,"homonymous different AppID");
        let project = |state:&client::State| project_deferred_update_labels(vec![
            (a.app_id,a.library.clone(),Some(100u64)),(q.app_id,q.library.clone(),Some(200)),
            (b.app_id,b.library.clone(),None),(c.app_id,c.library.clone(),Some(300)),
        ], |id|super::super::Library::update_blocked_by_move(state,id));
        let ctx=egui::Context::default();
        ctx.options_mut(|o|o.max_passes=1.try_into().unwrap());
        let mut textures=crate::test_textures::FrameTextures::default();
        let targets=egui::Id::new("same exact synthetic update targets");
        let mut frame=|state:&client::State| {
            let mut actual=None;
            let mut out=ctx.run_ui(egui::RawInput {
                screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(800.,600.))),
                focused:true,..Default::default()
            },|ui|{
                let ctx=ui.ctx();
                let key=update_source_key(ctx);
                let receipt=UpdateSourceReceipt {
                    owner:state.steam_id,epoch:state.launch_epoch,frame:ctx.cumulative_frame_nr(),
                    pass:ctx.cumulative_pass_nr(),current_library:true,
                    rows:egui::Id::new(rows.as_slice()),targets,
                };
                ctx.data_mut(|d|d.insert_temp(key,receipt));
                // The public entry calls exactly this implementation with
                // the original lookup. Here a fixed synthetic provider
                // proves geometry/control identity without any storage I/O.
                actual=Some(super::super::Library::update_controls_with_volumes(
                    ctx,state,true,&rows, |_|Err(local::odin_storage::StorageError::Unavailable)));
            });
            textures.finish(&mut out);
            actual.unwrap()
        };
        let before=project(&state);
        assert_eq!(before.len(),4);
        assert_eq!(before.get(&(a.app_id,a.library.clone())),Some(&Some(100)));
        assert_eq!(before.get(&(q.app_id,q.library.clone())),Some(&Some(200)));
        assert_eq!(before.get(&(b.app_id,b.library.clone())),Some(&None));
        let (baseline,enabled)=frame(&state);assert!(!enabled);
        assert_eq!(frame(&state),(baseline,true));

        // Progress without an accepted current ticket is not move authority.
        let unsolicited=ticket(7,9,78,&a);
        state.apply(&client::Event::MoveProgressScoped(snap(unsolicited,MovePhase::Copying,4)));
        assert!(!super::super::Library::update_blocked_by_move(&state,42));
        assert_eq!(project(&state),before);
        assert_eq!(frame(&state),(baseline,true));

        // Wrong login, wrong owner and zero job accepted messages cannot
        // replace the real current actor's evidence or retire these gestures.
        for bad in [ticket(7,8,90,&a),ticket(8,9,91,&a),ticket(7,9,0,&a)] {
            state.apply(&client::Event::MoveAccepted(snap(bad,MovePhase::Preparing,0)));
            assert!(!super::super::Library::update_blocked_by_move(&state,42));
            assert_eq!(project(&state),before);
            assert_eq!(frame(&state),(baseline,true));
        }

        // An unrelated accepted move must not reset the visible list.
        let unrelated=ticket(7,9,10,&other);
        state.apply(&client::Event::MoveAccepted(snap(unrelated,MovePhase::Preparing,0)));
        assert!(super::super::Library::update_blocked_by_move(&state,77));
        assert_eq!(frame(&state),(baseline,true));
        assert_eq!(project(&state),before);

        let move_a=ticket(7,9,11,&a);
        state.apply(&client::Event::MoveAccepted(snap(move_a.clone(),MovePhase::Preparing,0)));
        assert!(super::super::Library::update_blocked_by_move(&state,42));
        assert!(!super::super::Library::update_blocked_by_move(&state,43));
        let blocked=project(&state);
        assert_eq!(blocked.len(),2,"both copies' stale reservations are suppressed before any sweep");
        assert!(!blocked.contains_key(&(a.app_id,a.library.clone())) && !blocked.contains_key(&(q.app_id,q.library.clone())));
        assert_eq!(blocked.get(&(b.app_id,b.library.clone())),Some(&None));
        assert_eq!(blocked.get(&(c.app_id,c.library.clone())),Some(&Some(300)));
        // The existing gesture observes the same list/volume/targets but the
        // old action ID cannot be borrowed once move admission changes.
        let (moving,enabled)=frame(&state);
        assert_ne!(moving,baseline);assert!(!enabled);
        assert_eq!(frame(&state),(moving,true),"fresh stable list remains usable for unaffected app");
        state.apply(&client::Event::MoveProgressScoped(snap(move_a.clone(),MovePhase::Copying,12)));
        assert_eq!(frame(&state),(moving,true),"byte progress does not retire the action identity");
        assert_eq!(project(&state),blocked);

        let old_epoch=ticket(7,8,99,&a);
        state.apply(&client::Event::MoveTerminal {
            snapshot:snap(old_epoch,MovePhase::Cancelled,15),result:Err("fixture old epoch".into())
        });
        assert_eq!(frame(&state),(moving,true));
        assert_eq!(project(&state),blocked);

        state.apply(&client::Event::MoveTerminal {
            snapshot:snap(move_a.clone(),MovePhase::Cancelled,12),result:Err("fixture stop".into())
        });
        assert!(state.move_status(42).is_some(),"retained terminal is visible readback, not active movement");
        assert!(!super::super::Library::update_blocked_by_move(&state,42));
        assert_eq!(project(&state),before,"current still-qualified bookings can be projected after terminal");
        let (ended,enabled)=frame(&state);assert_ne!(ended,moving);assert_ne!(ended,baseline);assert!(!enabled);
        assert_eq!(frame(&state),(ended,true));
        state.apply(&client::Event::MoveProgressScoped(snap(move_a.clone(),MovePhase::Copying,25)));
        assert_eq!(frame(&state),(ended,true),"late progress cannot revive terminal");
        assert_eq!(project(&state),before);

        // Even when an entire accepted/terminal pair happens between paints,
        // the retained current ticket prevents a preceding gesture reuse.
        let next=ticket(7,9,12,&a);
        state.apply(&client::Event::MoveAccepted(snap(next.clone(),MovePhase::Preparing,0)));
        state.apply(&client::Event::MoveTerminal {
            snapshot:snap(next,MovePhase::Cancelled,0),result:Err("fixture stop".into())
        });
        assert!(!super::super::Library::update_blocked_by_move(&state,42));
        assert_eq!(project(&state),before);
        let (between,enabled)=frame(&state);assert_ne!(between,ended);assert!(!enabled);
        assert_eq!(frame(&state),(between,true));
    }

    #[test]
    fn build_publication_is_visible_and_expires_while_the_tail_is_blocked() {
        let first = game(42);
        let mut card = first.clone();
        card.library = "fixture-card".into();
        card.install_dir = "fixture-card/game".into();
        let at = Instant::now();
        let second = Duration::from_secs(1);
        let mut probe = Probe::default();
        let mut request = None;
        let notify = std::cell::Cell::new(0);
        let reads = std::cell::Cell::new(0);
        probe.poll(7, 1, &[&first, &card], at, |job| request = Some(job));
        request.unwrap().run(
            |game| {
                reads.set(reads.get() + 1);
                if same_copy(game, &first) {
                    return (101, "public".into());
                }
                // Exercise the production sender with no sleeping, device or file
                // calls. The tail's read cannot return until these assertions run.
                assert_eq!(notify.get(), 1);
                let near = at + VISIBLE_FOR - second;
                probe.poll(7, 1, &[&first, &card], near, |_| panic!("second flight"));
                assert_eq!(probe.get(7, 1, 0, &first, near).unwrap().0, 101);
                assert!(probe.get(7, 1, 1, &card, near).is_none());
                assert!(probe.get(7, 1, 0, &card, near).is_none());
                assert_eq!(probe.expiry_repaint_after(near), Some(second));
                let expired = at + VISIBLE_FOR;
                probe.poll(7, 1, &[&first, &card], expired, |_| panic!("second flight"));
                assert!(probe.get(7, 1, 0, &first, expired).is_none());
                assert_eq!(probe.expiry_repaint_after(expired), None);
                (202, "beta".into())
            },
            || at + second * reads.get(),
            || notify.set(notify.get() + 1),
        );
        assert_eq!(notify.get(), 2);
        let expired = at + VISIBLE_FOR + second;
        probe.poll(7, 1, &[&first, &card], expired, drop);
        assert!(probe.get(7, 1, 0, &first, expired).is_none());
        assert!(probe.get(7, 1, 1, &card, expired).is_none());
    }

    #[test]
    fn queued_partial_read_cannot_cross_a_same_owner_relogin() {
        let first = game(1);
        let second = game(2);
        let at = Instant::now();
        let mut probe = Probe::default();
        let mut request = None;
        let notify = std::cell::Cell::new(0);
        probe.poll(7, 1, &[&first, &second], at, |job| request = Some(job));
        request.unwrap().run(
            |game| {
                if game.app_id == second.app_id {
                    assert_eq!(notify.get(), 1);
                    probe.poll(7, 2, &[&first, &second], at, |_| panic!("retired lane still occupied"));
                    assert!(probe.get(7, 1, 0, &first, at).is_none());
                    assert!(probe.get(7, 2, 0, &first, at).is_none());
                }
                (99, "old".into())
            },
            || at,
            || notify.set(notify.get() + 1),
        );
        assert_eq!(notify.get(), 1); // The invalidated tail cannot publish.
        probe.poll(7, 2, &[&first, &second], at,
            |job| job.run(|g| (200 + u64::from(g.app_id), "new".into()), || at, || {}));
        probe.poll(7, 2, &[&first, &second], at, |_| panic!("new evidence is fresh"));
        assert!(probe.get(7, 1, 0, &first, at).is_none());
        assert_eq!(probe.get(7, 2, 0, &first, at).unwrap().0, 201);
        assert_eq!(probe.get(7, 2, 1, &second, at).unwrap().0, 202);
    }

    #[test]
    fn m49u_returned_copy_does_not_restore_the_retired_build_publication() {
        let first = game(41);
        let tail = game(42);
        let replacement = InstalledGame {
            install_dir: "sample/replacement".into(), ..first.clone()
        };
        let original = [&first, &tail];
        let replaced = [&replacement, &tail];
        let at = Instant::now();
        let mut probe = Probe::default();
        let mut request = None;
        probe.poll(7, 12, &original, at, |job| request = Some(job));
        request.unwrap().run(
            |g| {
                if g.app_id == tail.app_id {
                    assert!(probe.get_fresh(7, 12, &first, at).is_none(),
                        "first build is still queued, not published by poll");
                    probe.poll(7, 12, &replaced, at, |_| panic!("old reader still owns the lane"));
                    probe.poll(7, 12, &original, at, |_| panic!("return must wait for old reader retirement"));
                    assert!(probe.get_fresh(7, 12, &first, at).is_none());
                    assert!(probe.get_fresh(7, 12, &replacement, at).is_none());
                }
                (101, "old-branch".into())
            },
            || at,
            || {},
        );
        probe.poll(7, 12, &original, at, |job| {
            job.run(|g| (200 + u64::from(g.app_id), "new-branch".into()), || at, || {});
        });
        probe.poll(7, 12, &original, at, |_| panic!("new build evidence is fresh"));
        assert_eq!(probe.get_fresh(7, 12, &first, at), Some(&(241, "new-branch".into())));
        assert!(probe.get_fresh(7, 12, &replacement, at).is_none());
    }

    #[test]
    fn slow_card_does_not_delay_refresh_for_older_items_and_zero_owner_skips_probe() {
        let first = game(42);
        let mut card = first.clone();
        card.library = "card".into();
        card.install_dir = "card/game".into();
        let at = Instant::now();
        let later = at + FRESH + Duration::from_secs(2);
        let mut p = Probe {
            owner: Some(7),
            epoch: 1,
            input: Arc::new(vec![first.clone(), card.clone()]),
            volumes: vec![
                (first.library.clone(), local::odin_storage::scanned_library(&first.library)),
                (card.library.clone(), local::odin_storage::scanned_library(&card.library)),
            ],
            ready: vec![Some((at, (101, "public".into()))), Some((later, (202, "beta".into())))],
            ..Default::default()
        };
        let mut refreshed = false;
        p.poll(7, 1, &[&first, &card], later, |request| {
            refreshed = true;
            request.run(|_| (303, "late".into()), || later, || {});
        });
        assert!(refreshed);
        assert!(p.get(7, 1, 0, &first, later).is_none());
        assert_eq!(p.get(7, 1, 1, &card, later).unwrap().0, 202);

        p.poll(0, 0, &[&first], later, |_| panic!("signed-out probe"));
        assert!(p.get(7, 1, 1, &card, later).is_none());
        p.poll(0, 0, &[&first], later, |_| panic!("signed-out probe"));
        p.poll(8, 1, &[&first], later, |request| request.run(|_| (404, "new".into()), || later, || {}));
        assert!(p.get(8, 1, 0, &first, later).is_none());
    }

    #[test]
    fn m29d_probe_get_fresh_and_receipt_fingerprint_track_each_copy_and_volume() {
        let main_lib = PathBuf::from("/fixture/main");
        let sd_lib = PathBuf::from("/run/media/player/SD1/SteamLibrary");
        let copy_a = InstalledGame {
            app_id: 42,
            name: "Game".into(),
            library: main_lib.clone(),
            install_dir: main_lib.join("steamapps/common/Game"),
            size_on_disk: 40_000_000_000,
            last_updated: Some(10),
            last_update_bytes: Some(500_000),
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        let copy_b = InstalledGame {
            library: sd_lib.clone(),
            install_dir: sd_lib.join("steamapps/common/Game"),
            state: InstallState::UpdateRequired,
            ..copy_a.clone()
        };
        let at = Instant::now();
        let probe = Probe {
            owner: Some(7),
            epoch: 3,
            input: Arc::new(vec![copy_a.clone(), copy_b.clone()]),
            ready: vec![
                Some((at, (200, "public".into()))),
                Some((at, (300, "beta".into()))),
            ],
            ..Default::default()
        };
        assert_eq!(probe.get_fresh(7, 3, &copy_a, at), Some(&(200, "public".into())));
        assert_eq!(probe.get_fresh(7, 3, &copy_b, at), Some(&(300, "beta".into())));
        assert!(probe.get_fresh(7, 4, &copy_b, at).is_none());
        assert!(probe.get_fresh(7, 3, &copy_b, at + VISIBLE_FOR).is_none());

        // Duplicate entries in probe fail closed rather than picking one arbitrarily.
        let dup_probe = Probe {
            owner: Some(7),
            epoch: 3,
            input: Arc::new(vec![copy_b.clone(), copy_b.clone()]),
            ready: vec![Some((at, (300, "beta".into()))), Some((at, (301, "beta".into())))],
            ..Default::default()
        };
        assert!(dup_probe.get_fresh(7, 3, &copy_b, at).is_none());

        // Candidate receipt fingerprint distinguishes volumes, preferred bit, and delta evidence.
        let vol_a: local::odin_storage::LibraryId = serde_json::from_value(serde_json::json!({
            "root": "/fixture/main",
            "canonical": "/fixture/main",
            "boot": "boot-1",
            "mount": 11,
            "unique_mount": 101,
            "mount_point": "/",
            "device": 1,
            "root_inode": 2,
            "apps_inode": 3,
            "apps_device": 1
        })).unwrap();
        let vol_b: local::odin_storage::LibraryId = serde_json::from_value(serde_json::json!({
            "root": "/run/media/player/SD1/SteamLibrary",
            "canonical": "/run/media/player/SD1/SteamLibrary",
            "boot": "boot-1",
            "mount": 22,
            "unique_mount": 202,
            "mount_point": "/run/media/player/SD1",
            "device": 9,
            "root_inode": 4,
            "apps_inode": 5,
            "apps_device": 9
        })).unwrap();
        let cand_b = super::super::copy_update_plans::CopyUpdateCandidate {
            app_id: 42,
            base_title: "Game".into(),
            display_title: "Game · Additional library · SD1".into(),
            library: sd_lib.clone(),
            install_dir: copy_b.install_dir.clone(),
            volume_label: "Additional library · SD1".into(),
            volume: Some(super::super::copy_update_plans::volume_witness(&vol_b)),
            preferred_copy: false,
            required: true,
            installed_build: Some((300, "beta".into())),
            target_build: Some(305),
            delta_bytes: None,
        };
        assert_eq!(cand_b.to_update_row().2, 0);
        let fp1 = cand_b.receipt_fingerprint();
        let mut moved_vol = cand_b.clone();
        moved_vol.volume = Some(super::super::copy_update_plans::volume_witness(&vol_a));
        assert_ne!(fp1, moved_vol.receipt_fingerprint());
        let mut pref_flipped = cand_b.clone();
        pref_flipped.preferred_copy = true;
        assert_ne!(fp1, pref_flipped.receipt_fingerprint());
    }

    #[test]
    fn m29d_arm64_update_all_rejects_unmounted_duplicate_held_and_active_conflicts() {
        let main_lib = PathBuf::from("/fixture/main");
        let sd_lib = PathBuf::from("/run/media/player/SD1/SteamLibrary");
        let dup_lib = PathBuf::from("/run/media/player/SD2/SteamLibrary");
        let copy_main = InstalledGame {
            app_id: 42,
            name: "Game".into(),
            library: main_lib.clone(),
            install_dir: main_lib.join("steamapps/common/Game"),
            size_on_disk: 10_000,
            last_updated: Some(1),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::UpdateRequired,
        };
        let copy_sd = InstalledGame {
            library: sd_lib.clone(),
            install_dir: sd_lib.join("steamapps/common/Game"),
            ..copy_main.clone()
        };
        let copy_dup = InstalledGame {
            app_id: 55,
            name: "Dup".into(),
            library: dup_lib.clone(),
            install_dir: dup_lib.join("steamapps/common/Dup"),
            ..copy_main.clone()
        };

        let mut lib = super::super::Library::default();
        let mut state = client::State::default();
        state.steam_id = 7;
        state.launch_epoch = 5;
        state.link = client::Link::Online;
        state.account = "fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.download_queue.push(99);
        let mut local = local::LocalState::default();
        local.steam_root = main_lib.clone();
        local.libraries = vec![main_lib.clone(), dup_lib.clone()];
        local.incomplete_scans = vec![main_lib.clone()];
        local.games = vec![copy_main.clone(), copy_dup.clone()];
        local.installations = vec![copy_main.clone(), copy_sd.clone(), copy_dup.clone(), copy_dup.clone()];

        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let outcomes = lib.queue_update_all(
            &mut ctx,
            &[
                (42, "Game · Main".into(), 0, main_lib.clone(), true),
                (42, "Game · SD1".into(), 0, sd_lib.clone(), true),
                (55, "Dup".into(), 0, dup_lib.clone(), true),
                (99, "Queued".into(), 0, main_lib.clone(), true),
            ],
        );
        assert_eq!(
            outcomes,
            vec![
                super::super::CopyUpdateOutcome::Rejected {
                    app_id: 42,
                    library: main_lib.clone(),
                    reason: super::super::CopyUpdateReject::IncompleteScan,
                },
                super::super::CopyUpdateOutcome::Rejected {
                    app_id: 42,
                    library: sd_lib,
                    reason: super::super::CopyUpdateReject::MissingMount,
                },
                super::super::CopyUpdateOutcome::Rejected {
                    app_id: 55,
                    library: dup_lib,
                    reason: super::super::CopyUpdateReject::DuplicateOrAmbiguousCopy,
                },
                super::super::CopyUpdateOutcome::DeferredSameAppActive {
                    app_id: 99,
                    library: main_lib,
                    active_library: None,
                },
            ]
        );
        assert!(commands.try_recv().is_err(), "rejected and deferred copies must dispatch zero Install commands");
    }

    #[test]
    fn w53_select_public_beta_persists_readback_fails_closed_and_isolates_accounts() {
        use extensions::Extension;
        let dir = tempfile::tempdir().unwrap();
        let theme = ui::Theme::default();
        let local = local::LocalState::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);

        let owned = model::OwnedApp {
            app_id: 42,
            branches: vec![
                model::Branch { name: "public".into(), build_id: 100, updated: 10, ..Default::default() },
                model::Branch { name: "beta".into(), build_id: 101, updated: 20, ..Default::default() },
            ],
            depots: vec![model::DepotInfo {
                id: 11,
                manifests: vec![("public".into(), 31, 100), ("beta".into(), 32, 120)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let make_state = |steam_id: SteamId, account: &str, epoch: u64| {
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id, account: account.to_owned() });
            state.apply(&client::Event::LaunchEpoch { owner: steam_id, epoch });
            state.apply(&client::Event::Link(client::Link::Online));
            state.held.catalog_ready = true;
            state.apps = Some(std::collections::BTreeMap::from([(42, owned.clone())]));
            state
        };

        let state_a = make_state(7, "alice", 5);
        let mut lib = super::super::Library::default();
        lib.set_branch_store_dir(dir.path().to_path_buf());
        {
            let mut ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() }, &mut ctx);
            assert!(lib.select_public_beta(&ctx, 7, 5, 42, "", "beta", 101, 20));
            assert_eq!(lib.game_manage_snapshot(42).branch, "beta");
            // Stale expected previous value fails closed.
            assert!(!lib.select_public_beta(&ctx, 7, 5, 42, "", "public", 100, 10));
            assert_eq!(lib.game_manage_snapshot(42).branch, "beta");
        }

        // Simulated restart without eframe save: fresh Library reads back owner A's persisted choice.
        let mut restarted = super::super::Library::default();
        restarted.set_branch_store_dir(dir.path().to_path_buf());
        {
            let mut ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            restarted.on_event(&client::Event::LoggedIn { steam_id: 7, account: "alice".into() }, &mut ctx);
        }
        assert_eq!(restarted.game_manage_snapshot(42).branch, "beta");

        // Write failure (target path blocked by a directory) returns false and leaves memory untouched.
        std::fs::remove_file(dir.path().join("game-branches-7.json")).unwrap();
        std::fs::create_dir(dir.path().join("game-branches-7.json")).unwrap();
        {
            let ctx = extensions::Ctx::new(&state_a, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(!restarted.select_public_beta(&ctx, 7, 5, 42, "beta", "public", 100, 10));
            assert_eq!(restarted.game_manage_snapshot(42).branch, "beta");
        }

        // Switching to owner B yields zero cross-read from owner A.
        let state_b = make_state(8, "bob", 6);
        {
            let mut ctx = extensions::Ctx::new(&state_b, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&client::Event::LoggedIn { steam_id: 8, account: "bob".into() }, &mut ctx);
            assert_eq!(lib.game_manage_snapshot(42).branch, "");
            assert!(lib.select_public_beta(&ctx, 8, 6, 42, "", "public", 100, 10));
            assert_eq!(lib.game_manage_snapshot(42).branch, "public");
        }
    }

    // Private manifest files and a memory-only command receiver: exercise the
    // Library edge used by Betas without starting a downloader or mounting a
    // volume. Linux/ARM64 adds the real mounted-volume admission below this edge.
    #[cfg(target_os = "windows")]
    #[test]
    fn w53_m47r_beta_apply_rechecks_same_name_release_and_exact_installed_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let mut g = game(42);
        g.library = tmp.path().join("synthetic-library");
        g.install_dir = g.library.join("steamapps/common/Game");
        std::fs::create_dir_all(&g.install_dir).unwrap();
        let manifest = g.library.join("steamapps/appmanifest_42.acf");
        let first = r#""AppState" { "appid" "42" "installdir" "Game" "StateFlags" "4"
            "buildid" "100" "UserConfig" { "language" "english" }
            "MountedConfig" { "language" "english" }
            "InstalledDepots" { "11" { "manifest" "31" } } }"#;
        std::fs::write(&manifest, first).unwrap();

        let mut local = local::LocalState::default();
        local.steam_root = g.library.clone();
        local.libraries = vec![g.library.clone()];
        local.games.push(g.clone());
        let mut state = client::State::default();
        state.steam_id = 7;
        state.launch_epoch = 5;
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        state.apps = Some(std::collections::BTreeMap::from([(42, model::OwnedApp {
            app_id: 42,
            branches: vec![
                model::Branch { name: "public".into(), build_id: 100, updated: 10, ..Default::default() },
                model::Branch { name: "beta".into(), build_id: 101, updated: 20, ..Default::default() },
            ],
            depots: vec![model::DepotInfo { id: 11,
                manifests: vec![("public".into(), 31, 100), ("beta".into(), 32, 120)],
                ..Default::default() }],
            ..Default::default()
        })]));
        let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(sender);
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut lib = super::super::Library::default();
        lib.account = Some(7);
        lib.set_branch_store_dir(tmp.path().to_path_buf());
        {
            let ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(lib.select_public_beta(&ctx, 7, 5, 42, "", "beta", 101, 20));
        }
        assert_eq!(lib.game_manage_snapshot(42).branch, "beta");
        assert!(commands.try_recv().is_err(), "choice must not dispatch a download");

        // Same UI labels and depot GID do not make either a superseded build
        // or its prior byte evidence current.
        let app = state.apps.as_mut().unwrap().get_mut(&42).unwrap();
        app.branches[1].build_id = 102;
        app.branches[1].updated = 21;
        app.depots[0].manifests[1].2 = 121;
        let installed = (100, "public".to_owned());
        let mut submit = |lib: &mut super::super::Library, state: &client::State,
                          local: &local::LocalState, observed: &(u64, String),
                          build: u64, updated: u64, bytes: u64| {
            let mut ctx = extensions::Ctx::new(state, local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.submit_public_beta_switch(&mut ctx, 7, 5, &g, observed,
                "beta", build, updated, &[(11, 32, bytes)], None)
        };
        assert!(!submit(&mut lib, &state, &local, &installed, 101, 20, 121), "reviewed build was replaced");
        assert!(!submit(&mut lib, &state, &local, &installed, 102, 21, 120), "reviewed byte evidence changed");
        assert!(!submit(&mut lib, &state, &local, &(99, "public".into()), 102, 21, 121), "installed build receipt is stale");

        let mut other = g.clone();
        other.install_dir = g.library.join("steamapps/common/Replacement");
        local.games.push(other);
        assert!(!submit(&mut lib, &state, &local, &installed, 102, 21, 121), "ambiguous copy cannot be selected");
        local.games.pop();
        local.incomplete_scans.push(g.library.clone());
        assert!(!submit(&mut lib, &state, &local, &installed, 102, 21, 121), "incomplete inventory is not current");
        local.incomplete_scans.clear();
        assert!(commands.try_recv().is_err(), "all rejected attempts issue zero commands");
        assert_eq!(lib.game_manage_snapshot(42).branch, "beta");
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), first);

        assert!(submit(&mut lib, &state, &local, &installed, 102, 21, 121), "fresh exact review may retry");
        let request = match commands.try_recv().unwrap() {
            client::Command::Install(request) => request,
            _ => panic!("not an install request"),
        };
        assert_eq!(request.app_id, 42);
        assert_eq!(request.library, g.library);
        assert_eq!(request.branch, "beta");
        assert_eq!(request.language, "english");
        assert!(commands.try_recv().is_err(), "one fresh action issues one request");
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), first);
    }
}
