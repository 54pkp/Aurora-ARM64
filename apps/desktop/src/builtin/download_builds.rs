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
    if id == 0 || app.app_id != id || app.is_dlc() || name.is_empty() || name.trim() != name {
        return None;
    }
    let mut matches = app.branches.iter().filter(|b| b.name == name);
    matches.next().filter(|b| !b.password && b.build_id != 0 && matches.next().is_none())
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
    selected.is_empty() || observed.is_some_and(|(build, branch)| *build != 0 && branch == selected)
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

impl super::Library {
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
        self.set_game_branch(id, name.to_owned());
        self.game_manage_snapshot(id).branch == name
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
        let mut out = std::collections::HashMap::new();
        let Some(flags) = self.flags.as_ref().and_then(|f| f.lock().ok().map(|f| *f)) else { return out; };
        let Some(rules) = self.auto_update_rules(state, flags) else { return out; };
        if !rules.gate || !current_beta_scope(state, self.account, rules.owner, rules.epoch) { return out; }
        let Some((from, to)) = rules.window.filter(|&(a,b)| a < 24 && b < 24 && a != b) else { return out; };
        let window = client::download::ScheduleWindow::from_hours(from, to);
        let live = client::download::active_throttle_policy();
        if !live.auto_updates_enabled || live.allowed_window != Some(window) { return out; }
        let now = Instant::now();
        let probe = &self.download_builds;
        for (index, game) in probe.input.iter().enumerate() {
            let id = game.app_id;
            let pref = self.games.get(&id);
            if !Self::automatic_update_intent(pref.map_or(0, |s| s.auto_update), rules.inherited)
                || state.download_held(id) || state.download_queue.contains(&id)
                || state.held.worker().is_some_and(|(a, _)| a == id) { continue; }
            let Some((installed, branch)) = probe.get(rules.owner, rules.epoch, index, game, now) else { continue; };
            if *installed == 0 || pref.is_some_and(|s| !s.branch.is_empty() && s.branch != *branch) { continue; }
            let Some(app) = state.apps.as_ref().and_then(|apps| apps.get(&id)).filter(|a| a.app_id == id && !a.is_dlc()) else { continue; };
            let Some(release) = client::download::auto_guard::Release::lookup(branch, &app.branches) else { continue; };
            if state.held.skip_auto(id, Some(&release)) { continue; }
            let Some(volume) = probe.volumes.iter().find(|(p, _)| p == &game.library).and_then(|(_, vol)| vol.as_ref().ok()) else { continue; };
            let timing = self.auto_queued.planned_local_time(rules.owner, rules.epoch, id, &game.library, &release, window, volume)
                .map(super::DownloadTiming::Planned).unwrap_or(super::DownloadTiming::AvailableWindow(from, to));
            out.insert((id, game.library.clone()), timing);
        }
        out
    }

    pub(crate) fn update_controls(
        ctx: &egui::Context, state: &client::State, active: bool,
        rows: &[(AppId, String, u64, PathBuf, bool)],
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
        let mut seen = std::collections::HashSet::new();
        let volumes = rows.iter().map(|row| row.3.as_path()).filter(|path| seen.insert(*path))
            .map(local::odin_storage::scanned_library).collect();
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
        let mut observed_rows: Vec<(UpdateRow, egui::Id)> = Vec::new();
        let mut rows = Vec::new();
        let push = |g: &InstalledGame| {
            let name = state.app_name(g.app_id).unwrap_or(&g.name).to_owned();
            (g.app_id, name, g.size_on_disk, g.library.clone(), g.state == InstallState::UpdateRequired)
        };
        for g in &ctx.local.games {
            let id = g.app_id;
            if crate::builtin::is_soundtrack_app(&ctx.state, &ctx.local, id) {
                continue;
            }
            if state.download_queue.contains(&id)
                || state.download_held(id)
                || state.held.worker().is_some_and(|(app, _)| app == id)
                || state
                    .downloads
                    .get(&id)
                    .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
                || (ctx.local.incomplete_scans.contains(&g.library) && !ctx.local.libraries.contains(&g.library))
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
        for (index, game) in rows.iter().enumerate() {
            let observed = self.download_builds.get(probe_owner, probe_epoch, index, game, now);
            let app = state.apps.as_ref().and_then(|apps| apps.get(&game.app_id));
            let selected = self.games.get(&game.app_id).map(|settings| settings.branch.as_str()).unwrap_or("");
            let required = game.state == InstallState::UpdateRequired;
            // The explicit local required marker is still truthful offline,
            // where update_controls cannot admit any action. Online, a
            // different/unconfirmed selected branch must use Properties review.
            if state.online() {
                let copies = if ctx.local.installations.iter().any(|g| g.app_id == game.app_id) {
                    &ctx.local.installations
                } else { &ctx.local.games };
                if !exact_beta_copy(copies, game) || ctx.local.incomplete_scans.contains(&game.library)
                    || !generic_branch_matches(selected, observed) {
                    continue;
                }
            }
            // Compare current catalog metadata to the actual installed release,
            // never the desired branch. Unknown is not a positive update.
            let available = observed.is_some_and(|(build, branch)| {
                probe_owner != 0 && *build != 0
                    && app.and_then(|app| public_beta_release(app, game.app_id, branch))
                        .is_some_and(|release| release.build_id != *build)
            });
            if required || available {
                observed_rows.push((push(game), update_target_id(game, selected, observed, app)));
            }
        }
        observed_rows.sort_by(|(a, _), (b, _)| {
            model::cmp_ignore_case(&a.1, &b.1)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.3.cmp(&b.3))
        });
        let (out, targets): (Vec<_>, Vec<_>) = observed_rows.into_iter().unzip();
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
}
