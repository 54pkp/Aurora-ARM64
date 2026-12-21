//! Big Picture Downloads only. A missing card may block one reader, never
//! rendering or a second reader. No periodic worker and no filesystem writes.
use model::{AppId, InstallState, InstalledGame, SteamId};
use std::path::PathBuf;
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(10);
type Builds = Vec<(Instant, (u64, String))>;
type Volume = Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>;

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
    input: Arc<Vec<InstalledGame>>,
    volumes: Vec<(PathBuf, Volume)>,
    ready: Option<(Instant, Builds)>,
    flight: Option<mpsc::Receiver<(Instant, Builds)>>,
    retry: Option<Instant>,
}

struct Request {
    input: Weak<Vec<InstalledGame>>,
    send: mpsc::Sender<(Instant, Builds)>,
}

impl Request {
    fn run(self, read: impl Fn(&InstalledGame) -> (u64, String)) {
        let Some(games) = self.input.upgrade() else { return };
        let mut values = Vec::with_capacity(games.len());
        for game in games.iter() {
            if Arc::strong_count(&games) == 1 {
                return;
            }
            // Stalling on one card must not renew the ages of earlier reads.
            let at = Instant::now();
            values.push((at, read(game)));
        }
        let _ = self.send.send((Instant::now(), values));
    }
}

impl Probe {
    pub(super) fn invalidate(&mut self) {
        // Keep the receiver until the old reader exits. Its response cannot
        // publish into a replacement snapshot, even if paths match again.
        self.owner = None;
        self.input = Arc::default();
        self.volumes.clear();
        self.ready = None;
        self.retry = None;
    }

    fn poll(&mut self, owner: SteamId, rows: &[&InstalledGame], now: Instant, submit: impl FnOnce(Request)) {
        if self.owner.is_some()
            && (self.owner != Some(owner)
                || self.input.len() != rows.len()
                || self.input.iter().zip(rows).any(|(a, b)| !same_copy(a, b))
                // Cached discovery identity only. No filesystem work on the UI thread.
                || self.volumes.iter().any(|(root, seen)| &local::odin_storage::scanned_library(root) != seen))
        {
            self.invalidate();
        }
        if let Some(rx) = &self.flight {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                Ok(result) if self.owner.is_some() => {
                    self.ready = Some(result);
                    self.retry = None;
                }
                Err(_) if self.owner.is_some() => self.retry = Some(now + FRESH),
                _ => {}
            }
            self.flight = None;
        }
        if owner == 0
            || rows.is_empty()
            || self.retry.is_some_and(|t| now < t)
            || self.ready.as_ref().is_some_and(|(t, values)| {
                // Request::run reads sequentially. Its first item is the oldest.
                let oldest = values.first().map_or(*t, |(at, _)| *at);
                now.saturating_duration_since(oldest) < FRESH
            })
        {
            return;
        }
        if self.owner.is_none() {
            self.owner = Some(owner);
            self.input = Arc::new(rows.iter().map(|g| (*g).clone()).collect());
            for game in rows {
                if !self.volumes.iter().any(|(root, _)| *root == game.library) {
                    self.volumes.push((game.library.clone(), local::odin_storage::scanned_library(&game.library)));
                }
            }
        }
        let (send, recv) = mpsc::channel();
        self.flight = Some(recv);
        submit(Request {
            input: Arc::downgrade(&self.input),
            send,
        });
    }

    fn get(&self, owner: SteamId, index: usize, game: &InstalledGame, now: Instant) -> Option<&(u64, String)> {
        if owner == 0 || self.owner != Some(owner) || !same_copy(self.input.get(index)?, game) {
            return None;
        }
        let (_, rows) = self.ready.as_ref()?;
        let (at, value) = rows.get(index)?;
        (now.saturating_duration_since(*at) < FRESH + Duration::from_secs(2)).then_some(value)
    }
}

// A held press on "Update all" must not authorize a revised list or a
// replacement volume. The existing queue still checks the live target.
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
    pub(crate) fn update_controls(
        ctx: &egui::Context, state: &client::State, active: bool,
        rows: &[(AppId, String, u64, PathBuf, bool)],
    ) -> (egui::Id, bool) {
        let active = active && state.online() && state.steam_id != 0 && state.account != "demo"
            && state.phase == client::state::Phase::LoggedIn;
        let scope = egui::Id::unique(("bp-update-list", state.steam_id, state.held.visit(), state.online(), active, rows));
        let mut seen = std::collections::HashSet::new();
        let volumes = rows.iter().map(|row| row.3.as_path()).filter(|path| seen.insert(*path))
            .map(local::odin_storage::scanned_library).collect();
        let frame = ctx.cumulative_frame_nr();
        let mut view = UpdateView { scope, volumes, first: frame, frame };
        let first = ctx.data_mut(|data| {
            let key = egui::Id::unique("bp-update-view");
            if let Some(old) = data.get_temp::<UpdateView>(key) { view.follow(&old); }
            let first = view.first;
            data.insert_temp(key, view);
            first
        });
        if active && first == frame { ctx.request_repaint(); }
        (scope.with(first), active && frame > first)
    }

    pub(crate) fn games_needing_update(&mut self, ctx: &extensions::Ctx) -> Vec<(AppId, String, u64, PathBuf, bool)> {
        let state = ctx.state;
        let now = Instant::now();
        let mut out = Vec::new();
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
            if g.state == InstallState::UpdateRequired {
                out.push(push(g));
            } else if g.state == InstallState::Installed && state.steam_id != 0 && state.account != "demo"
                && state.apps.as_ref().and_then(|apps| apps.get(&id)).is_some_and(|app| !app.is_dlc())
            {
                rows.push(g);
            }
        }
        let egui = self.egui.as_ref();
        self.download_builds.poll(state.steam_id, &rows, now, |request| {
            let repaint = egui.cloned();
            let _ = std::thread::Builder::new().name("download-builds".into()).spawn(move || {
                request.run(local::manage::installed_build);
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            });
        });
        for (index, game) in rows.iter().enumerate() {
            let Some((build, branch)) = self.download_builds.get(state.steam_id, index, game, now) else {
                continue;
            };
            let Some(app) = state.apps.as_ref().and_then(|apps| apps.get(&game.app_id)) else {
                continue;
            };
            // Compare borrowed metadata every frame so a catalog refresh is
            // visible immediately without allocating one Release per title.
            if *build != 0 && super::visible_release(&app.branches, branch).is_some_and(|b| b.build_id != *build) {
                out.push(push(game));
            }
        }
        out.sort_by(|a, b| {
            model::cmp_ignore_case(&a.1, &b.1)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.3.cmp(&b.3))
        });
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
    fn stalled_reader_does_not_queue_more_work_or_publish_to_a_replacement() {
        let mut p = Probe::default();
        let g = game(1);
        let now = Instant::now();
        let mut held = None;
        p.poll(7, &[&g], now, |job| held = Some(job));
        for _ in 0..1000 {
            p.poll(7, &[&g], now, |_| panic!("duplicate job"));
        }
        p.poll(8, &[&g], now, |_| panic!("concurrent job"));
        held.unwrap().run(|_| panic!("obsolete work"));
        p.poll(8, &[&g], now, |job| job.run(|_| (12, "beta".into())));
        assert!(p.get(8, 0, &g, now).is_none());
        p.poll(8, &[&g], now, |_| panic!("unexpected retry"));
        assert_eq!(p.get(8, 0, &g, now).unwrap().0, 12);
        let mut moved = g.clone();
        moved.library = "other".into();
        p.poll(8, &[&moved], now, drop);
        assert!(p.get(8, 0, &moved, now).is_none());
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
            input: Arc::new(vec![first.clone(), card.clone()]),
            ready: Some((later, vec![(at, (101, "public".into())), (later, (202, "beta".into()))])),
            ..Default::default()
        };
        assert!(p.get(7, 0, &first, later).is_none());
        assert_eq!(p.get(7, 1, &card, later).unwrap().0, 202);
        assert!(p.get(7, 1, &first, later).is_none());
        assert!(p.get(8, 1, &card, later).is_none());
        card.last_update_bytes = Some(17);
        assert!(p.get(7, 1, &card, later).is_none());
    }

    #[test]
    fn slow_refresh_expires_and_disconnected_reader_backs_off() {
        let mut p = Probe::default();
        let g = game(1);
        p.poll(7, &[&g], Instant::now(), |job| job.run(|_| (1, "public".into())));
        let at = Instant::now();
        p.poll(7, &[&g], at, |_| panic!("still fresh"));
        let mut slow = None;
        p.poll(7, &[&g], at + FRESH, |job| slow = Some(job));
        assert!(p.get(7, 0, &g, at + FRESH).is_some());
        assert!(p.get(7, 0, &g, at + FRESH + Duration::from_secs(2)).is_none());
        drop(slow);
        p.poll(7, &[&g], at + FRESH, |_| panic!("immediate retry"));
        p.poll(7, &[&g], at + FRESH + Duration::from_secs(1), |_| panic!("busy retry"));
        let mut retried = false;
        p.poll(7, &[&g], at + FRESH * 2, |_| retried = true);
        assert!(retried);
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
    fn slow_card_does_not_delay_refresh_for_older_items_and_zero_owner_skips_probe() {
        let first = game(42);
        let mut card = first.clone();
        card.library = "card".into();
        card.install_dir = "card/game".into();
        let at = Instant::now();
        let later = at + FRESH + Duration::from_secs(2);
        let mut p = Probe {
            owner: Some(7),
            input: Arc::new(vec![first.clone(), card.clone()]),
            volumes: vec![
                (first.library.clone(), local::odin_storage::scanned_library(&first.library)),
                (card.library.clone(), local::odin_storage::scanned_library(&card.library)),
            ],
            ready: Some((later, vec![(at, (101, "public".into())), (later, (202, "beta".into()))])),
            ..Default::default()
        };
        let mut refreshed = false;
        p.poll(7, &[&first, &card], later, |request| {
            refreshed = true;
            request.run(|_| (303, "late".into()));
        });
        assert!(refreshed);
        assert!(p.get(7, 0, &first, later).is_none());
        assert_eq!(p.get(7, 1, &card, later).unwrap().0, 202);

        p.poll(0, &[&first], later, |_| panic!("signed-out probe"));
        assert!(p.get(7, 1, &card, later).is_none());
        p.poll(0, &[&first], later, |_| panic!("signed-out probe"));
        p.poll(8, &[&first], later, |request| request.run(|_| (404, "new".into())));
        assert!(p.get(8, 0, &first, later).is_none());
    }
}
