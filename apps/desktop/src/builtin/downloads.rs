//! Downloads: update queue, recently updated games, and download settings.
//! The transfer engine itself (depot downloader) plugs in here next; until
//! then the queue shows what Steam has marked as needing an update.

use egui::{Align, Layout, Rect, Sense, Ui, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{InstallState, art};
use serde::{Deserialize, Serialize};
use ui::{Theme, icons, widgets as w};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    pub region: String,
    pub limit_bandwidth: bool,
    /// KB/s
    pub limit_kbps: u32,
    pub while_playing: bool,
    pub schedule: bool,
    pub schedule_from: u8,
    pub schedule_to: u8,
    pub show_bits: bool,
    /// Parallel chunk downloads.
    pub connections: u32,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            region: "auto".into(),
            limit_bandwidth: false,
            limit_kbps: 10_000,
            while_playing: false,
            schedule: false,
            schedule_from: 1,
            schedule_to: 7,
            show_bits: false,
            connections: 16,
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct PlayPolicy {
    owner: u64,
    games: Vec<model::AppId>,
    bound: Option<u64>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PlayPolicy {
    // Bind once per worker. Repeated progress must respect a manual resume.
    fn sync(&mut self, worker: Option<u64>, allow: bool, edge: Option<(model::AppId, bool)>, mut send: impl FnMut(u64, model::AppId, bool)) {
        let next = worker.filter(|_| !allow);
        let changed = self.bound != next;
        if changed && self.bound.is_some() && self.bound == worker {
            // Permission changed on the same worker. Never resume a replacement.
            if let Some(job) = worker {
                for &game in &self.games { send(job, game, false); }
            }
        }
        if let Some((game, started)) = edge {
            if self.games.contains(&game) != started {
                if started { self.games.push(game); } else { self.games.retain(|&id| id != game); }
                if !changed {
                    if let Some(job) = next { send(job, game, started); }
                }
            }
        }
        if changed {
            self.bound = next;
            if let Some(job) = next {
                for &game in &self.games { send(job, game, true); }
            }
        }
    }
}

#[test]
fn play_policy_tracks_late_workers_and_live_settings() {
    let mut policy = PlayPolicy::default();
    let mut events = Vec::new();
    let mut send = |job, game, playing| events.push((job, game, playing));
    policy.sync(None, false, Some((10, true)), &mut send);
    policy.sync(Some(1), false, None, &mut send);
    policy.sync(Some(1), false, Some((10, true)), &mut send);
    policy.sync(Some(1), false, Some((11, true)), &mut send);
    policy.sync(Some(2), false, None, &mut send);
    policy.sync(Some(2), true, None, &mut send);
    policy.sync(Some(2), true, Some((10, false)), &mut send);
    policy.sync(Some(2), false, None, &mut send);
    policy.sync(Some(2), false, Some((11, false)), &mut send);
    assert_eq!(events, [(1,10,true), (1,11,true), (2,10,true), (2,11,true),
                        (2,10,false), (2,11,false), (2,11,true), (2,11,false)]);
}

pub struct Downloads {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    play: PlayPolicy,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    queue_revision: u64,
    flags: super::settings::SharedFlags,
    /// Regions measured from this PC, fastest first.
    regions: Option<Vec<model::DownloadRegion>>,
    probing: bool,
    region_sent: bool,
    settings: DownloadSettings,
    /// Last limits sent to the engine.
    sent: Option<(u64, u32)>,
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    /// Downloads we paused because a game started.
    auto_paused: Vec<model::AppId>,
    /// Network and disk speed (bytes/s), one sample a second, for the graph.
    history: std::collections::VecDeque<(u64, u64)>,
    last_sample: Option<std::time::Instant>,
    /// Queued game being dragged to a new place.
    dragging: Option<model::AppId>,
    /// Order just sent to the engine, shown until the engine reports it.
    pending_order: Option<Vec<model::AppId>>,
}

/// Seconds of speed history the graph shows.
const HISTORY: usize = 120;

fn is_running(d: &model::DownloadStatus) -> bool {
    !matches!(
        d.phase,
        model::DownloadPhase::Queued | model::DownloadPhase::Done | model::DownloadPhase::Failed
    )
}

fn is_finished_result(
    d: &model::DownloadStatus,
    queue: &[model::AppId],
    held: bool,
    worker_active: bool,
) -> bool {
    !worker_active
        && !held
        && !queue.contains(&d.app_id)
        && matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed)
}

fn queued_apps(queue: &[model::AppId], active: &[model::DownloadStatus]) -> Vec<model::AppId> {
    queue
        .iter()
        .copied()
        .filter(|id| !active.iter().any(|d| d.app_id == *id))
        .collect()
}

fn all_paused(active: &[&model::DownloadStatus]) -> bool {
    !active.is_empty()
        && active
            .iter()
            .all(|d| d.paused && d.phase != model::DownloadPhase::Finishing)
}

/// Downloads that are still running (not queued, finished, or failed).
fn running(state: &client::State) -> impl Iterator<Item = &model::DownloadStatus> {
    state.downloads.values().filter(|d| is_running(d))
}

impl Downloads {
    pub fn new(flags: super::settings::SharedFlags) -> Self {
        Self { flags, regions: None, probing: false, region_sent: false, settings: Default::default(), sent: None,
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            auto_paused: Vec::new(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            play: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            queue_revision: 0,
            history: Default::default(), last_sample: None, dragging: None, pending_order: None }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn invalidate_queue(&mut self) {
        // An engine response wins even if it lists the same apps in another
        // order. A removed and requeued app must not inherit the old click.
        self.queue_revision = self.queue_revision.wrapping_add(1);
        self.pending_order = None;
        self.dragging = None;
    }

    /// Record the current speeds once a second while anything runs; the
    /// graph starts over when downloads stop.
    fn sample(&mut self, ctx: &Ctx) {
        let mut any = false;
        let (mut net, mut disk) = (0u64, 0u64);
        for d in running(ctx.state).filter(|d| !d.paused) {
            any = true;
            net += d.speed;
            disk += d.disk_speed;
        }
        if !any && running(ctx.state).next().is_none() {
            self.history.clear();
            self.last_sample = None;
            return;
        }
        let now = std::time::Instant::now();
        if self.last_sample.is_some_and(|t| now.duration_since(t).as_secs_f32() < 1.0) {
            return;
        }
        self.last_sample = Some(now);
        self.history.push_back((net, disk));
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }
    }
}

impl Extension for Downloads {
    fn manifest(&self) -> Manifest {
        Manifest { id: "downloads", name: "Downloads", author: "Aurora", description: "Download queue and settings", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("downloads", "Downloads", icons::DOWNLOAD).hidden().order(900)]
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if self.play.owner != ctx.state.steam_id {
                self.play = PlayPolicy { owner: ctx.state.steam_id, ..Default::default() };
                self.invalidate_queue();
                self.history.clear();
                self.last_sample = None;
            } else if matches!(event, client::Event::DownloadQueue(_)) {
                self.invalidate_queue();
            }
            let edge = match event {
                client::Event::GameStarted { app_id } => Some((*app_id, true)),
                client::Event::GameStopped { app_id } => Some((*app_id, false)),
                _ => None,
            };
            self.sync_play(ctx, edge);
        }
        match event {
            client::Event::LoggedIn { .. } => {
                self.sent = None;
                self.region_sent = false;
                self.history.clear();
                self.last_sample = None;
                self.pending_order = None;
                self.dragging = None;
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                self.auto_paused.clear();
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            client::Event::DownloadQueue(_) => {
                self.pending_order = None;
                self.dragging = None;
            }
            client::Event::Regions(list) => {
                self.regions = Some(list.clone());
                self.probing = false;
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            client::Event::GameStarted { .. } if !self.settings.while_playing => {
                for (id, d) in &ctx.state.downloads {
                    if matches!(d.phase, model::DownloadPhase::Downloading | model::DownloadPhase::Checking) && !d.paused {
                        ctx.send(client::Command::PauseDownload { app_id: *id });
                        self.auto_paused.push(*id);
                    }
                }
                if !self.auto_paused.is_empty() {
                    ctx.toast(t!("Downloads paused while you play"));
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            client::Event::GameStopped { .. } => {
                for id in self.auto_paused.drain(..) {
                    ctx.send(client::Command::ResumeDownload { app_id: id });
                }
            }
            client::Event::Download(_) => self.sample(ctx),
            _ => {}
        }
        self.sync_limits(ctx);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        self.sync_limits(ctx);
        self.sample(ctx);
        if running(ctx.state).next().is_some() {
            // Keep the speed and graph moving while the page is open.
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(26.0);
            w::centered(ui, 1100.0, 32.0, |ui| {
                w::page_title(ui, &t, t!("Downloads"), None);
                self.speed_card(ui, &t, ctx);
                ui.add_space(20.0);
                self.active(ui, &t, ctx);

                // Games already downloading or queued are listed above, not here.
                let busy = |id: model::AppId| {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if held_ui::worker_active(ctx.state, id) { return true; }
                    ctx.state.download_held(id) || running(ctx.state).any(|d| d.app_id == id) || ctx.state.download_queue.contains(&id)
                };
                let mut queue: Vec<_> = ctx.local.games.iter().filter(|g| matches!(g.state, InstallState::UpdateRequired | InstallState::Downloading) && !busy(g.app_id)).collect();
                queue.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name));
                w::section(ui, &t, &t!("Up next ({n})", n = queue.len()), None);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let clear = held_ui::all_clear(ctx.state);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let clear = true;
                if queue.is_empty() && clear {
                    w::card(&t).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(w::text(icons::CHECK, 22.0, t.play));
                            ui.vertical(|ui| {
                                ui.label(w::text_semibold(t!("Everything is up to date"), 15.0, t.text));
                                ui.label(w::text(t!("Updates show up here when a game needs one."), 13.0, t.text_dim));
                            });
                        });
                    });
                }
                for g in &queue {
                    let label = if g.state == InstallState::Downloading {
                        // The active worker and queue are excluded above. A manifest
                        // flag alone does not establish an ongoing transfer.
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { t!("The last download did not finish.") }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        { t!("Downloading") }
                    } else { t!("Update required") };
                    row(ui, &t, ctx, g.app_id, &g.name, label, &ui::bytes(g.size_on_disk), true);
                }
                ui.add_space(20.0);

                let mut recent: Vec<_> = ctx.local.games.iter().filter(|g| g.last_updated.is_some()).collect();
                recent.sort_by_key(|g| std::cmp::Reverse(g.last_updated));
                w::section(ui, &t, t!("Recently updated"), None);
                if recent.is_empty() {
                    ui.label(w::text(t!("No games installed on this PC yet."), 13.5, t.text_faint));
                }
                for g in recent.iter().take(12) {
                    let when = g.last_updated.map(ui::ago).unwrap_or_default();
                    let mut detail = t!("Updated {when}", when = when);
                    if let Some(b) = g.last_update_bytes {
                        detail = format!("{detail}  ·  {}", t!("{size} downloaded", size = ui::bytes(b)));
                    }
                    row(ui, &t, ctx, g.app_id, &g.name, &detail, &t!("{size} on disk", size = ui::bytes(g.size_on_disk)), false);
                }
                ui.add_space(40.0);
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui, ctx: &mut Ctx) -> bool {
        let t = ctx.theme.clone();
        self.settings_card(ui, &t, ctx);
        self.sync_limits(ctx);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.flags.lock().unwrap().auto_window = self.settings.auto_window();
            self.sync_play(ctx, None);
        }
        true
    }

    fn as_any(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn save(&self) -> Option<String> {
        serde_json::to_string(&self.settings).ok()
    }

    fn load(&mut self, data: &str) {
        self.settings = serde_json::from_str(data).unwrap_or_default();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.flags.lock().unwrap().auto_window = self.settings.auto_window(); }
    }
}

impl Downloads {
    /// The settings, for Big Picture's settings page.
    pub(crate) fn tv_settings(&self) -> DownloadSettings {
        self.settings.clone()
    }

    /// Apply settings changed in Big Picture, like this page would.
    pub(crate) fn tv_apply(&mut self, ctx: &Ctx, s: DownloadSettings) {
        let moved = s.region != self.settings.region;
        self.settings = s;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.sync_play(ctx, None);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.flags.lock().unwrap().auto_window = self.settings.auto_window(); }
        self.sync_limits(ctx);
        if moved {
            ctx.send(region_command(&self.settings.region));
        }
    }

    /// Format a transfer speed using the user's bytes/bits preference.
    pub(crate) fn tv_rate(&self, bytes_per_sec: u64) -> String {
        self.rate(bytes_per_sec)
    }

    /// The regions to pick from, fastest first: (id, name). Measures them
    /// the first time.
    pub(crate) fn tv_regions(&mut self, ctx: &Ctx) -> Vec<(String, String)> {
        if self.regions.is_none() && !self.probing {
            self.probing = true;
            ctx.send(client::Command::ProbeRegions);
        }
        self.regions.iter().flatten().map(|r| (if r.cell_id == 0 { format!("host:{}", r.host) } else { r.cell_id.to_string() }, r.name.clone())).collect()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn sync_play(&mut self, ctx: &Ctx, edge: Option<(model::AppId, bool)>) {
        let worker = ctx.state.held.worker().map(|(_, job)| job);
        self.play.sync(worker, self.settings.while_playing, edge, |job, game, playing| {
            ctx.send(client::Command::GameDownloadPause { job, game, playing });
        });
    }

    fn sync_limits(&mut self, ctx: &Ctx) {
        if !self.region_sent && ctx.state.steam_id != 0 {
            self.region_sent = true;
            ctx.send(region_command(&self.settings.region));
        }
        let want = (if self.settings.limit_bandwidth { self.settings.limit_kbps as u64 } else { 0 }, self.settings.connections);
        if self.sent != Some(want) {
            ctx.send(client::Command::DownloadLimits { limit_kbps: want.0, concurrency: want.1 });
            self.sent = Some(want);
        }
    }

    fn rate(&self, bytes_per_sec: u64) -> String {
        if self.settings.show_bits {
            format!("{:.1} Mbps", bytes_per_sec as f64 * 8.0 / 1_000_000.0)
        } else {
            format!("{}/s", ui::bytes(bytes_per_sec))
        }
    }

    /// The running download, the queue, and what finished this session.
    fn active(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let visit = held_ui::enter(ui.ctx(), ctx.state, false);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !visit.continued { self.invalidate_queue(); }
        let mut running: Vec<model::DownloadStatus> = running(ctx.state).cloned().collect();
        running.sort_by_key(|d| d.app_id);
        if !running.is_empty() || !ctx.state.download_queue.is_empty() {
            w::section(ui, t, t!("Downloading"), None);
        }
        for d in &running {
            let name = ctx.state.app_name(d.app_id).unwrap_or_default().to_string();
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(184.0, 86.0), Sense::hover());
                    w::image_or_skeleton(ui, t, r, &art::header(d.app_id), t.corner_small());
                    ui.vertical(|ui| {
                        ui.label(w::text_bold(&name, 17.0, t.text));
                        // Downloading / Writing to disk / Checking existing files…
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let activity = held_ui::activity(d);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let activity = d.activity();
                        ui.label(w::text_semibold(i18n::tr_dyn(activity), 13.5, t.accent));
                        let width = (ui.available_width() - 120.0).max(80.0);
                        // Like Steam: an update shows only its own size (0 / 6 GB),
                        // a verification how much of the game it has checked.
                        let (done, total) = d.shown();
                        w::progress(ui, t, d.fraction(), width);
                        let line = if d.verifying() {
                            format!("{} / {}   ·   {}%", ui::bytes(done), ui::bytes(total), (d.fraction() * 100.0) as u32)
                        } else {
                            let left = d.download_total.saturating_sub(d.downloaded);
                            let eta = if d.speed > 0 && !d.paused { ui::playtime(left / d.speed / 60 + 1) } else { "—".into() };
                            format!(
                                "{} / {}   ·   {}   ·   {}   ·   {}",
                                ui::bytes(done),
                                ui::bytes(total),
                                t!("network {rate}", rate = self.rate(d.speed)),
                                // Disk in MB/s like Steam; network in the unit picked in settings.
                                t!("disk {rate}", rate = format!("{}/s", ui::bytes(d.disk_speed))),
                                t!("{time} left", time = eta)
                            )
                        };
                        ui.label(w::text(line, 12.5, t.text_dim));
                        notes(ui, t, d);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if d.paused && d.phase != model::DownloadPhase::Finishing {
                            if let Some(reason) = held_ui::pause_error(&ctx.state.held, d.app_id) {
                                let color = if ctx.state.held.paused_for_game(d.app_id) { t.text_dim } else { t.danger };
                                ui.label(w::text(reason, 13.0, color));
                            }
                        }
                    });
                    let layout = egui::UiBuilder::new().layout(Layout::right_to_left(Align::Center));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let layout = layout.id_salt(visit.control_key(d, ctx.state.held.worker()));
                    ui.scope_builder(layout, |ui| {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let send = |cmd| { visit.send(cmd, |cmd| ctx.send(cmd)); };
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let send = |cmd| ctx.send(cmd);
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        if !held_ui::active_controls(d, ctx.state.held.worker()) { return; }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        if d.phase == model::DownloadPhase::Finishing { return; }
                        if w::icon_button(ui, t, ui::icons::X, t!("Cancel"), false, 0).clicked() {
                            send(if d.verifying() { client::Command::CancelVerify { app_id: d.app_id } } else { client::Command::CancelDownload { app_id: d.app_id } });
                        }
                        if d.verifying() {
                        } else if d.paused {
                            if w::icon_button(ui, t, ui::icons::PLAY, t!("Resume"), false, 0).clicked() {
                                send(client::Command::ResumeDownload { app_id: d.app_id });
                            }
                        } else if w::icon_button(ui, t, "\u{E39E}", t!("Pause"), false, 0).clicked() {
                            send(client::Command::PauseDownload { app_id: d.app_id });
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        held_ui::desktop(ui, t, ctx, &visit);
        self.queued(ui, t, ctx, &running,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            &visit,
        );
        let mut finished: Vec<model::DownloadStatus> = ctx.state.downloads.values().filter(|d| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let worker = held_ui::worker_active(ctx.state, d.app_id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let worker = false;
            is_finished_result(d, &ctx.state.download_queue, ctx.state.download_held(d.app_id), worker)
        }).cloned().collect();
        finished.sort_by_key(|d| d.app_id);
        if !finished.is_empty() {
            ui.add_space(12.0);
            w::section(ui, t, t!("Download results"), None);
            for d in finished {
                let name = ctx.state.app_name(d.app_id).unwrap_or_default().to_string();
                ui.horizontal_wrapped(|ui| {
                    let failed = d.phase == model::DownloadPhase::Failed || d.error.is_some();
                    let (icon, color) = if failed { (ui::icons::WARNING, t.danger) } else { (ui::icons::CHECK, t.play) };
                    ui.label(w::text(icon, 16.0, color));
                    ui.label(w::text_medium(name, 14.0, t.text));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if failed && d.app_id != 0 && ctx.state.steam_id != 0
                        && ctx.state.apps.as_ref().is_some_and(|apps| apps.contains_key(&d.app_id))
                        && ui.push_id(("failed", visit.id, d.app_id), |ui| {
                            w::button(ui, t, Some(icons::SLIDERS), t!("Properties…"), w::Kind::Ghost, w::Size::Sm)
                        }).inner.clicked()
                    {
                        // Use an explicit, non-mutating route. A bare app id can
                        // inherit an older pending action while the library loads.
                        ctx.navigate("library", Some(format!("props:{}", d.app_id)));
                    }
                    if let Some(e) = &d.error {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let detail = held_ui::failure_detail(e);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let detail = i18n::tr_dyn(e);
                        ui.label(w::text(detail, 12.5, t.danger));
                    } else if failed {
                        ui.label(w::text(t!("Failed"), 12.5, t.danger));
                    } else {
                        // What came over the network (an update's own size).
                        let size = if d.download_total > 0 { d.download_total } else { d.disk_total };
                        ui.label(w::text(ui::bytes(size), 12.5, t.text_faint));
                    }
                });
                notes(ui, t, &d);
            }
        }
        ui.add_space(20.0);
    }

    /// Queued games, in download order; the one downloading is never listed
    /// twice. Drag a row by its handle, or use the arrows, to reorder.
    fn queued(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, running: &[model::DownloadStatus],
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        visit: &held_ui::Visit,
    ) {
        let engine = queued_apps(&ctx.state.download_queue, running);
        // Until the engine reports the order we sent, show that one.
        let queue = match &self.pending_order {
            Some(p) if *p == engine => {
                self.pending_order = None;
                engine
            }
            Some(p) if p.len() == engine.len() && p.iter().all(|id| engine.contains(id)) => p.clone(),
            _ => {
                self.pending_order = None;
                engine
            }
        };
        if self.dragging.is_some_and(|d| !queue.contains(&d)) {
            self.dragging = None;
        }
        let n = queue.len();
        let mut rects = Vec::with_capacity(n);
        let mut moved: Option<Vec<model::AppId>> = None;
        for (i, &id) in queue.iter().enumerate() {
            let name = ctx.state.app_name(id).unwrap_or_default().to_string();
            let dragged = self.dragging == Some(id);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let key = ("queued", visit.id, self.queue_revision, id, i);
            let item = |ui: &mut Ui| {
                let handle = ui
                    .add(egui::Label::new(w::text(icons::DOTS, 18.0, if dragged { t.accent } else { t.text_faint })).sense(Sense::drag()))
                    .on_hover_cursor(egui::CursorIcon::Grab)
                    .on_hover_text(t!("Drag to change the order"));
                if handle.drag_started_by(egui::PointerButton::Primary) {
                    self.dragging = Some(id);
                }
                let (r, _) = ui.allocate_exact_size(vec2(92.0, 43.0), Sense::hover());
                w::image_or_skeleton(ui, t, r, &art::header(id), t.corner_small());
                ui.label(w::text_medium(name, 14.0, t.text));
                ui.label(w::text(t!("Queued · #{n}", n = i + 1), 12.5, t.text_faint));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::icon_button(ui, t, ui::icons::X, t!("Remove from queue"), false, 0).clicked() {
                        let cmd = client::Command::CancelDownload { app_id: id };
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let sent = visit.send(cmd, |cmd| ctx.send(cmd));
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let sent = { ctx.send(cmd); true };
                        if sent {
                            self.pending_order = None;
                            self.dragging = None;
                        }
                        return;
                    }
                    if ui.add_enabled_ui(i + 1 < n, |ui| w::icon_button(ui, t, icons::CARET_DOWN, t!("Move down"), false, 0)).inner.clicked() {
                        let mut order = queue.clone();
                        order.swap(i, i + 1);
                        moved = Some(order);
                    }
                    if ui.add_enabled_ui(i > 0, |ui| w::icon_button(ui, t, icons::CARET_UP, t!("Move up"), false, 0)).inner.clicked() {
                        let mut order = queue.clone();
                        order.swap(i, i - 1);
                        moved = Some(order);
                    }
                    if i > 1 && w::icon_button(ui, t, icons::LIGHTNING, t!("Download next"), false, 0).clicked() {
                        let mut order = queue.clone();
                        order.remove(i);
                        order.insert(0, id);
                        moved = Some(order);
                    }
                });
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let row = ui.push_id(key, |ui| ui.horizontal(item));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let row = ui.horizontal(item);
            let rect = row.response.rect;
            if dragged {
                ui.painter().rect_filled(rect.expand(3.0), t.corner_small(), t.accent.gamma_multiply(0.12));
            }
            rects.push((id, rect));
            ui.add_space(4.0);
        }
        // Dragging: a line shows where the game will land; letting go moves it.
        if let Some(d) = self.dragging {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            let others: Vec<(model::AppId, egui::Rect)> = rects.iter().copied().filter(|(id, _)| *id != d).collect();
            if let Some(pos) = ui.ctx().pointer_latest_pos() {
                let at = others.iter().filter(|(_, r)| r.center().y < pos.y).count();
                if let (Some(first), Some(last)) = (rects.first(), rects.last()) {
                    let y = match others.get(at) {
                        Some((_, r)) => r.top() - 2.0,
                        None => others.last().map(|(_, r)| r.bottom() + 2.0).unwrap_or(last.1.bottom()),
                    };
                    ui.painter().hline(first.1.left()..=first.1.right(), y, egui::Stroke::new(2.0, t.accent));
                }
                if ui.input(|i| i.pointer.primary_released()) {
                    let mut order: Vec<model::AppId> = others.iter().map(|(id, _)| *id).collect();
                    order.insert(at.min(order.len()), d);
                    if order != queue {
                        moved = Some(order);
                    }
                    self.dragging = None;
                }
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                self.dragging = None;
            }
        }
        if let Some(order) = moved {
            let cmd = client::Command::ReorderDownloads(order.clone());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !visit.send(cmd, |cmd| ctx.send(cmd)) { return; }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            ctx.send(cmd);
            self.pending_order = Some(order);
        }
    }

    fn speed_card(&self, ui: &mut Ui, t: &Theme, ctx: &Ctx) {
        let installed = local::summarize_installed_with(ctx.local.games.iter(), |game| {
            super::is_soundtrack_app(&ctx.state, &ctx.local, game.app_id)
        });
        let total = installed.bytes();
        let installed_label = if installed.soundtracks == 0 {
            t!("{n} games · {size}", n = installed.games, size = ui::bytes(total))
        } else {
            t!("{n} games · {m} soundtracks · {size}", n = installed.games, m = installed.soundtracks, size = ui::bytes(total))
        };
        let active: Vec<&model::DownloadStatus> = running(ctx.state).collect();
        let speed: u64 = active.iter().filter(|d| !d.paused).map(|d| d.speed).sum();
        let disk: u64 = active.iter().filter(|d| !d.paused).map(|d| d.disk_speed).sum();
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                w::stat(ui, t, t!("Current speed"), &self.rate(speed));
                ui.add_space(28.0);
                w::stat(ui, t, t!("Disk"), &format!("{}/s", ui::bytes(disk)));
                ui.add_space(28.0);
                w::stat(ui, t, t!("Installed"), &installed_label);
                ui.add_space(28.0);
                w::stat(ui, t, t!("Libraries"), &ctx.local.libraries.len().to_string());
            });
            ui.add_space(8.0);
            // Network speed over the last two minutes (disk speed as a fainter line).
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 70.0), Sense::hover());
            let p = ui.painter_at(rect);
            p.rect_filled(rect, t.corner_small(), t.raised);
            for i in 1..4 {
                let y = rect.top() + rect.height() * i as f32 / 4.0;
                p.hline(rect.x_range(), y, egui::Stroke::new(1.0, t.border));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let starting = ctx.state.held.worker().is_some();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let starting = false;
            let message = if active.is_empty() {
                Some(if starting { t!("Preparing…") } else { t!("No active downloads") }.to_string())
            } else if all_paused(&active) {
                Some(t!("Paused").to_string())
            } else {
                None
            };
            if self.history.len() >= 2 && message.is_none() {
                let peak = self.history.iter().map(|(n, d)| (*n).max(*d)).max().unwrap_or(0).max(1_000_000) as f32;
                let inner = rect.shrink2(vec2(0.0, 6.0));
                let x_of = |i: usize| rect.right() - (self.history.len() - 1 - i) as f32 * rect.width() / (HISTORY - 1) as f32;
                let y_of = |v: u64| inner.bottom() - inner.height() * (v as f32 / peak);
                let line = |pick: fn(&(u64, u64)) -> u64| -> Vec<egui::Pos2> {
                    self.history.iter().enumerate().map(|(i, s)| egui::pos2(x_of(i), y_of(pick(s)))).collect()
                };
                let net = line(|s| s.0);
                // Filled area under the network line, one quad per sample.
                let fill = t.accent.gamma_multiply(0.18);
                for pair in net.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let quad = vec![a, b, egui::pos2(b.x, rect.bottom()), egui::pos2(a.x, rect.bottom())];
                    p.add(egui::Shape::convex_polygon(quad, fill, egui::Stroke::NONE));
                }
                p.add(egui::Shape::line(line(|s| s.1), egui::Stroke::new(1.0, t.text_faint)));
                p.add(egui::Shape::line(net, egui::Stroke::new(1.5, t.accent)));
            } else {
                // Checking files (no transfer yet) shows what it is doing.
                let text = message.unwrap_or_else(|| {
                    active.first().map(|d| {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let act = held_ui::activity(d);
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let act = d.activity();
                        i18n::tr_dyn(act).to_string()
                    }).unwrap_or_default()
                });
                p.text(rect.center(), egui::Align2::CENTER_CENTER, text, w::font(12.5), t.text_faint);
            }
        });
    }

    /// Settings → Downloads (below the automatic updates switch there).
    fn settings_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        if self.regions.is_none() && !self.probing {
            self.probing = true;
            ctx.send(client::Command::ProbeRegions);
        }
        ui.add_space(10.0);
        self.region_card(ui, t, ctx);
        ui.add_space(10.0);
        let s = &mut self.settings;
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::Grid::new("dl-settings").num_columns(2).spacing(vec2(32.0, 14.0)).show(ui, |ui| {

                ui.label(w::text_medium(t!("Limit bandwidth"), 14.0, t.text));
                ui.horizontal(|ui| {
                    ui.add(super::settings::toggle(&mut s.limit_bandwidth));
                    ui.add_enabled(s.limit_bandwidth, egui::Slider::new(&mut s.limit_kbps, 256..=100_000).logarithmic(true).suffix(" KB/s"));
                });
                ui.end_row();

                ui.label(w::text_medium(t!("Allow downloads while playing"), 14.0, t.text));
                ui.add(super::settings::toggle(&mut s.while_playing));
                ui.end_row();

                ui.label(w::text_medium(t!("Only auto-update games between"), 14.0, t.text));
                ui.horizontal(|ui| {
                    ui.add(super::settings::toggle(&mut s.schedule));
                    ui.add_enabled_ui(s.schedule, |ui| {
                        ui.add(egui::DragValue::new(&mut s.schedule_from).range(0..=23).suffix(":00"));
                        ui.label("—");
                        ui.add(egui::DragValue::new(&mut s.schedule_to).range(0..=23).suffix(":00"));
                    });
                });
                ui.end_row();

                ui.label(w::text_medium(t!("Show speeds in bits per second"), 14.0, t.text));
                ui.add(super::settings::toggle(&mut s.show_bits));
                ui.end_row();

                ui.label(w::text_medium(t!("Parallel connections"), 14.0, t.text));
                ui.add(egui::Slider::new(&mut s.connections, 4..=48));
                ui.end_row();
            });
            ui.add_space(6.0);
            ui.label(w::text(t!("Aurora measures Steam's content servers and uses the fastest one, reuses unchanged parts of games when updating, and checks every piece as it arrives."), 12.5, t.text_faint));
        });
    }
}

impl Downloads {
    /// Every download region, measured from this PC, fastest first.
    fn region_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(w::text_semibold(t!("Download region"), 14.5, t.text));
                    ui.label(w::text(t!("Measured from this PC: each region downloads a piece of a real game, fastest first."), 12.5, t.text_dim));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(!self.probing, |ui| {
                        if w::button(ui, t, Some(icons::REFRESH), if self.probing { t!("Measuring…") } else { t!("Measure again") }, w::Kind::Ghost, w::Size::Sm).clicked() {
                            self.probing = true;
                            ctx.send(client::Command::ProbeRegions);
                        }
                    });
                });
            });
            ui.add_space(8.0);
            let mut pick: Option<String> = None;
            let current = self.settings.region.clone();
            let mut option = |ui: &mut Ui, id: String, name: String, ping: Option<u32>, speed: Option<u32>, tier: Option<u8>| {
                let on = current == id;
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                if on || resp.hovered() {
                    ui.painter().rect_filled(r, t.corner_small(), if on { t.accent.gamma_multiply(0.16) } else { t.surface_hover });
                }
                let dot = egui::pos2(r.left() + 14.0, r.center().y);
                ui.painter().circle_stroke(dot, 6.5, egui::Stroke::new(1.5, if on { t.accent } else { t.text_faint }));
                if on {
                    ui.painter().circle_filled(dot, 3.5, t.accent);
                }
                ui.painter().text(egui::pos2(r.left() + 30.0, r.center().y), egui::Align2::LEFT_CENTER, &name, w::font_medium(13.5), t.text);
                if let Some(tier) = tier {
                    let (label, color) = match tier {
                        3 => (t!("Fastest"), t.online),
                        2 => (t!("Fast"), t.online),
                        1 => (t!("Average"), t.away),
                        _ => (t!("Slow"), t.text_faint),
                    };
                    // Speed bars + label, then the measured speed (or ping).
                    let x = r.right() - 200.0;
                    for i in 0..4u8 {
                        let bar = Rect::from_min_size(egui::pos2(x + i as f32 * 6.0, r.center().y + 5.0 - (i as f32 + 1.0) * 3.0), vec2(4.0, (i as f32 + 1.0) * 3.0));
                        ui.painter().rect_filled(bar, 1.0, if i <= tier { color } else { t.raised });
                    }
                    ui.painter().text(egui::pos2(x + 30.0, r.center().y), egui::Align2::LEFT_CENTER, label, w::font(12.5), color);
                }
                let ping_text = match (speed, ping) {
                    (Some(0), _) => t!("didn't download").to_string(),
                    (Some(kb), _) => format!("{:.1} MB/s", kb as f32 / 1024.0),
                    (None, Some(ms)) => format!("{ms} ms"),
                    (None, None) if tier.is_some() => t!("unreachable").to_string(),
                    (None, None) => String::new(),
                };
                ui.painter().text(egui::pos2(r.right() - 12.0, r.center().y), egui::Align2::RIGHT_CENTER, ping_text, w::font(12.5), t.text_dim);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    pick = Some(id);
                }
            };
            option(ui, "auto".into(), t!("Automatic (recommended)").to_string(), None, None, None);
            match &self.regions {
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().color(t.accent));
                        ui.label(w::text(t!("Measuring every region…"), 12.5, t.text_faint));
                    });
                }
                Some(list) => {
                    // The whole list, fastest first (no tiny scroll box).
                    for r in list {
                        let id = if r.cell_id == 0 { format!("host:{}", r.host) } else { r.cell_id.to_string() };
                        option(ui, id, r.name.clone(), r.ping_ms, r.speed_kbps, Some(r.speed_tier()));
                    }
                }
            }
            if let Some(id) = pick {
                self.settings.region = id;
                ctx.send(region_command(&self.settings.region));
            }
        });
    }
}

/// "auto", a Steam cell id, or "host:<name>" for a partner CDN.
fn region_command(region: &str) -> client::Command {
    match region.strip_prefix("host:") {
        Some(host) => client::Command::DownloadRegion { cell_id: None, host: Some(host.to_string()) },
        None => client::Command::DownloadRegion { cell_id: region.parse().ok(), host: None },
    }
}

fn row(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, app_id: u32, name: &str, status: &str, size: &str, pending: bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(rect, t.corner(), w::mix(t.surface, t.surface_hover, hover));
    // Click opens the game; right-click has Steam's usual actions.
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        ctx.navigate("library", Some(app_id.to_string()));
    }
    resp.context_menu(|ui| {
        ui.set_min_width(220.0);
        let mut go = |ui: &mut Ui, icon: &str, label: &str, arg: String| {
            if ui.button(format!("{icon}   {label}")).clicked() {
                ctx.navigate("library", Some(arg));
                ui.close();
            }
        };
        go(ui, icons::BOOKS, t!("Open game page"), app_id.to_string());
        go(ui, icons::NOTE, t!("See what's new"), format!("news:{app_id}"));
        go(ui, icons::SHIELD, t!("Verify game files"), format!("verify:{app_id}"));
        go(ui, icons::SLIDERS, t!("Properties…"), format!("props:{app_id}"));
        if ui.button(format!("{}   {}", icons::FOLDER, t!("Browse local files"))).clicked() {
            if let Some(g) = ctx.local.games.iter().find(|g| g.app_id == app_id) {
                local::open_folder(&g.install_dir);
            }
            ui.close();
        }
    });
    let img = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(116.0, 54.0));
    w::image_or_skeleton(ui, t, img, &art::header(app_id), t.corner_small());
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(egui::pos2(img.right() + 16.0, rect.top()), rect.max - vec2(14.0, 0.0))).layout(Layout::left_to_right(Align::Center)));
    c.vertical(|ui| {
        ui.add_space(14.0);
        ui.label(w::text_semibold(name, 15.0, t.text));
        ui.label(w::text(format!("{status}  ·  {size}"), 12.5, if pending { t.away } else { t.text_dim }));
    });
    c.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if pending {
            if w::button(ui, t, Some(icons::DOWNLOAD), t!("Update"), w::Kind::Primary, w::Size::Sm).clicked() && !ctx.request(&format!("update:{app_id}")) {
                // No library to ask (turned off): its page does it.
                ctx.navigate("library", Some(format!("update:{app_id}")));
            }
        } else if w::button(ui, t, Some(icons::NOTE), t!("What's new"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ctx.navigate("library", Some(format!("news:{app_id}")));
        }
    });
    ui.add_space(8.0);
}

/// Things that didn't stop the download but are worth knowing, like a part
/// of the game the account's license doesn't include (Steam skips those too).
fn notes(ui: &mut Ui, t: &Theme, d: &model::DownloadStatus) {
    if d.notes.is_empty() {
        return;
    }
    let text = if d.notes.len() == 1 {
        t!("1 part of this game was skipped: {why}", why = d.notes[0])
    } else {
        t!("{n} parts of this game were skipped (your license doesn't include them)", n = d.notes.len())
    };
    ui.label(w::text(format!("{}  {text}", ui::icons::INFO), 12.0, t.text_faint)).on_hover_text(d.notes.join("\n"));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod held_ui {
    use super::*;
    use crate::builtin::library::install_storage;
    use client::download::held::{Action, Queue, Reason, Row, Step};

    // A dequeued job can own the app before its first progress event.
    pub(crate) fn worker_active(state: &client::State, id: model::AppId) -> bool {
        state.held.worker().is_some_and(|(app, _)| app == id)
    }

    fn settled<'a>(worker: bool, queued: bool, mut rows: impl Iterator<Item = &'a model::DownloadStatus>) -> bool {
        !worker && !queued && rows.all(|d| d.phase == model::DownloadPhase::Done && d.error.is_none())
    }

    pub(super) fn all_clear(state: &client::State) -> bool {
        state.online() && state.held.is_empty() && warning(&state.held).is_none()
            && settled(state.held.worker().is_some(), !state.download_queue.is_empty(), state.downloads.values())
    }

    #[test]
    fn queue_is_not_clear_until_the_last_success() {
        use model::{DownloadPhase as P, DownloadStatus};
        let mut d = DownloadStatus { phase: P::Done, ..Default::default() };
        assert!(settled(false, false, [&d].into_iter()));
        assert!(!settled(true, false, std::iter::empty()));
        assert!(!settled(false, true, [&d].into_iter()));
        d.error = Some("offline".into());
        assert!(!settled(false, false, [&d].into_iter()));
        d.error = None;
        for phase in [P::Preparing, P::Downloading, P::Verifying, P::Finishing, P::Failed] {
            d.phase = phase;
            assert!(!settled(false, false, [&d].into_iter()));
        }
    }

    // Transfer controls must not target a retired worker or a publishing job.
    pub(crate) fn active_controls(d: &model::DownloadStatus, worker: Option<(model::AppId, u64)>) -> bool {
        use model::DownloadPhase::*;
        match d.phase {
            Verifying => true, // Separate CancelVerify command.
            Preparing | Checking | Downloading => worker.is_some_and(|(id, _)| id == d.app_id),
            Queued | Finishing | Failed | Done => false,
        }
    }

    pub(crate) fn activity(d: &model::DownloadStatus) -> &'static str {
        if d.phase == model::DownloadPhase::Finishing { "Finishing…" } else { d.activity() }
    }

    #[test]
    fn publish_is_neither_paused_nor_cancellable() {
        use model::{DownloadPhase as P, DownloadStatus};
        let mut d = DownloadStatus { app_id: 9, paused: true, ..Default::default() };
        for phase in [P::Preparing, P::Checking, P::Downloading] {
            d.phase = phase;
            assert!(active_controls(&d, Some((9, 1))));
            assert!(!active_controls(&d, Some((10, 1))));
            assert!(!active_controls(&d, None));
            assert_eq!(activity(&d), "Paused");
        }
        d.phase = P::Verifying;
        assert!(active_controls(&d, None));
        for phase in [P::Queued, P::Failed, P::Done, P::Finishing] {
            d.phase = phase;
            assert!(!active_controls(&d, Some((9, 1))));
        }
        assert_eq!(activity(&d), "Finishing…");
    }

    pub(crate) fn warning(queue: &Queue) -> Option<&'static str> {
        if queue.unreadable {
            Some(t!("Cannot read the saved queue. Changes will not be saved."))
        } else if queue.unsaved {
            Some(t!("Queue not saved. Canceled downloads may return after restart."))
        } else if queue.damaged {
            Some(t!("Some saved entries could not be read. They have been kept."))
        } else {
            None
        }
    }

    pub(crate) fn pause_error(queue: &Queue, id: model::AppId) -> Option<String> {
        if queue.paused_for_game(id) { return Some(t!("Downloads paused while you play").to_owned()); }
        let (_, error) = queue.paused.filter(|(app, _)| *app == id)?;
        Some(format!("{} · {}  {}", t!("Paused"), install_storage::message(error), t!("Resume checks the original drive. Cancel may delete partial files.")))
    }

    #[derive(Clone, Copy)]
    struct Seen {
        frame: u64,
        owner: model::SteamId,
        big_picture: bool,
        stamp: Option<crate::odin_resume::InputStamp>,
        focused: bool,
    }

    impl Seen {
        fn continues(self, next: Self) -> bool {
            self.owner == next.owner && self.big_picture == next.big_picture && self.focused && next.focused
                && self.stamp == next.stamp && (self.frame..=self.frame.saturating_add(1)).contains(&next.frame)
        }
    }

    #[cfg(test)]
    #[test]
    fn confirmation_requires_same_account_mode_focus_frame_and_wake() {
        let (input, change) = crate::odin_resume::Input::test_pair();
        let old = Seen { frame: 12, owner: 50, focused: true, big_picture: true, stamp: Some(input.stamp()) };
        assert!(old.continues(Seen { frame: 13, ..old }));
        assert!(!old.continues(Seen { frame: 14, ..old }));
        assert!(!old.continues(Seen { owner: 51, ..old }));
        assert!(!old.continues(Seen { big_picture: false, ..old }));
        assert!(!old.continues(Seen { focused: false, ..old }));
        change(crate::odin_resume::Action::PrepareForSleep);
        change(crate::odin_resume::Action::Resume);
        assert!(!old.continues(Seen { stamp: Some(input.stamp()), ..old }));
    }

    pub(crate) struct Visit {
        pub id: u64,
        seen: Seen,
        pub(super) continued: bool,
        input: Option<crate::odin_resume::Input>,
    }

    // A page that did not draw this frame must not retain an in-flight
    // authorization, even when a response is still waiting in the channel.
    pub(crate) fn finish(ctx: &egui::Context, state: &client::State) {
        if state.held.is_empty() { return; }
        let frame = ctx.cumulative_frame_nr();
        let key = egui::Id::unique("download-confirmation-view");
        ctx.data_mut(|d| {
            if d.get_temp::<Seen>(key).is_some_and(|previous| previous.frame != frame) {
                d.remove::<Seen>(key);
                state.held.leave();
            }
        });
    }

    pub(crate) fn enter(ctx: &egui::Context, state: &client::State, big_picture: bool) -> Visit {
        let input = ctx.data(|d| d.get_temp::<crate::odin_resume::Input>(egui::Id::NULL));
        let seen = Seen {
            frame: ctx.cumulative_frame_nr(), owner: state.steam_id, big_picture,
            stamp: input.as_ref().map(|i| i.stamp()), focused: crate::bigpicture::handoff::focused(ctx),
        };
        let key = egui::Id::unique("download-confirmation-view");
        let continued = ctx.data_mut(|d| {
            let old = d.get_temp::<Seen>(key);
            d.insert_temp(key, seen);
            old.is_some_and(|last| last.continues(seen))
        });
        if !continued { state.held.leave(); }
        Visit { id: state.held.visit(), seen, input, continued }
    }

    impl Visit {
        // The worker ticket changes even when the same app starts again.
        // Changing from Pause to Resume must also interrupt a held click.
        pub(super) fn control_key(
            &self, d: &model::DownloadStatus, worker: Option<(model::AppId, u64)>,
        ) -> (model::SteamId, u64, model::AppId, Option<u64>, bool, bool) {
            let job = worker.filter(|(id, _)| *id == d.app_id).map(|(_, job)| job);
            (self.seen.owner, self.id, d.app_id, job, d.verifying(), d.paused)
        }

        // True only means we invoked the nonblocking sender in this visit.
        // Only an engine event can confirm a queue change.
        pub(crate) fn send(&self, cmd: client::Command, enqueue: impl FnOnce(client::Command)) -> bool {
            if !self.seen.focused || self.seen.owner == 0 { return false; }
            if let (Some(input), Some(stamp)) = (&self.input, self.seen.stamp) {
                input.if_current(stamp, || enqueue(cmd)).is_some()
            } else {
                enqueue(cmd);
                true
            }
        }
    }

    #[test]
    fn queue_snapshot_ends_drag_even_when_app_ids_match() {
        let mut page = Downloads::new(Default::default());
        page.pending_order = Some(vec![42, 17]);
        page.dragging = Some(17);
        let old = page.queue_revision;
        page.invalidate_queue();
        assert_ne!(old, page.queue_revision);
        assert!(page.pending_order.is_none());
        assert!(page.dragging.is_none());
    }

    #[cfg(test)]
    fn sample_visit() -> (Visit, impl Fn(crate::odin_resume::Action)) {
        let (input, change) = crate::odin_resume::Input::test_pair();
        let seen = Seen { frame: 20, owner: 9, focused: true, big_picture: false, stamp: Some(input.stamp()) };
        (Visit { id: 4, input: Some(input), seen, continued: true }, change)
    }

    #[test]
    fn transfer_click_follows_one_worker_and_one_button() {
        use model::{DownloadPhase, DownloadStatus};
        let (mut visit, _change) = sample_visit();
        let mut d = DownloadStatus { app_id: 17, phase: DownloadPhase::Downloading, ..Default::default() };
        let job = Some((17, 20));
        let key = visit.control_key(&d, job);
        d.downloaded = 200;
        assert_eq!(key, visit.control_key(&d, job));
        assert_ne!(key, visit.control_key(&d, Some((17, 21))));
        d.paused = true;
        assert_ne!(key, visit.control_key(&d, job));
        d.paused = false;
        d.phase = DownloadPhase::Verifying;
        assert_ne!(key, visit.control_key(&d, job));
        d.phase = DownloadPhase::Downloading;
        visit.id += 1;
        assert_ne!(key, visit.control_key(&d, job));
    }

    #[test]
    fn queue_input_rejects_late_cancel_and_accepts_fresh_resume() {
        use client::Command;
        use crate::odin_resume::Action;
        let (mut visit, change) = sample_visit();
        let mut accepted = 0;
        let mut enqueue = |_| accepted += 1;
        change(Action::PrepareForSleep);
        assert!(!visit.send(Command::CancelDownload { app_id: 17 }, &mut enqueue));
        visit.seen.stamp = visit.input.as_ref().map(|i| i.stamp());
        assert!(!visit.send(Command::PauseDownload { app_id: 17 }, &mut enqueue));
        change(Action::Resume);
        assert!(!visit.send(Command::ReorderDownloads(vec![17, 42]), &mut enqueue));
        visit.seen.stamp = visit.input.as_ref().map(|i| i.stamp());
        assert!(visit.send(Command::ResumeDownload { app_id: 17 }, &mut enqueue));
        visit.seen.focused = false;
        assert!(!visit.send(Command::CancelVerify { app_id: 17 }, &mut enqueue));
        assert_eq!(accepted, 1);
    }

    pub(crate) struct View {
        pub ticket: u64,
        pub row_id: u64,
        pub title: String,
        pub detail: String,
        pub location: String,
        pub buttons: Vec<(Action, &'static str)>,
    }

    pub(crate) fn hold_reason(reason: &Reason) -> String {
        match reason {
            Reason::Saved => t!("Waiting for the library or automatic downloads").to_string(),
            Reason::PausedFailure(reason) => {
                let text = t!("Download failed while paused. Review before resuming.");
                reason.as_ref().map_or_else(|| text.to_owned(), |r| format!("{}  {}", text, install_storage::failure(r)))
            }
            Reason::Paused => t!("Paused").to_string(),
            Reason::Legacy => t!("Original location unverified. Remove this task and choose a library again.").to_string(),
            Reason::ReleaseChanged => t!("Version changed or skipped. Check automatic updates or choose a new download.").to_string(),
            Reason::NotReady => t!("Check your connection, game access and pending file operations.").to_string(),
            Reason::Storage(text) => install_storage::failure(text),
        }
    }

    pub(crate) fn failure_detail(error: &str) -> String {
        match error.trim() {
            "" => t!("The last download did not finish.").to_owned(),
            s if s.eq_ignore_ascii_case("cancelled") || s.eq_ignore_ascii_case("canceled") => {
                t!("Download canceled.").to_owned()
            }
            reason => i18n::tr_dyn(&install_storage::failure(reason)),
        }
    }

    #[test]
    fn failure_detail_normalizes_cancelled_and_blank_reasons() {
        for raw in ["cancelled", "canceled", " Cancelled ", "CANCELED"] {
            assert_eq!(failure_detail(raw), t!("Download canceled."));
        }
        assert_eq!(failure_detail("   "), t!("The last download did not finish."));
    }

    fn view(state: &client::State, row: &Row, visit: u64) -> View {
        let req = &row.request;
        let title = format!("{}  #{}", state.app_name(req.app_id).unwrap_or_default(), req.app_id);
        let mut location = req.library.display().to_string();
        let (detail, buttons) = match row.step(visit) {
            Step::Review(target) => {
                let (canonical, mount) = target.location();
                location = format!("{} → {}   [{}]", location, canonical.join("steamapps/common").join(target.folder()).display(), mount.display());
                (t!("Check the drive and folder. Some data may need to be downloaded again.").to_string(),
                    vec![(Action::Back, t!("Back")), (Action::Confirm, t!("Confirm and queue"))])
            }
            Step::Removing => (t!("Remove the task and keep its files?").to_string(),
                vec![(Action::Back, t!("Back")), (Action::Remove, t!("Remove task"))]),
            Step::Idle => {
                let reason = hold_reason(&row.reason);
                let mut buttons = Vec::new();
                if req.target.is_some() { buttons.push((Action::Review, t!("Review location"))); }
                buttons.push((Action::AskRemove, t!("Remove task")));
                (reason, buttons)
            }
        };
        let detail = if row.commit_failed {
            format!("{}  {}", t!("Could not save. The task is still on hold. Try again."), detail)
        } else { detail };
        View { title, detail, location, buttons, ticket: row.ticket, row_id: row.row_id }
    }

    pub(crate) fn cards(state: &client::State, visit: u64) -> impl Iterator<Item = View> + '_ {
        let held = &state.held;
        let rows = held.rows.iter().map(move |row| view(state, row, visit));
        let skipped = held.skipped().map(move |item| {
            let title = format!("{}  #{}", state.app_name(item.app_id).unwrap_or_default(), item.app_id);
            let location = item.releases.iter().map(|r| format!("{} · #{}", r.branch, r.build_id))
                .collect::<Vec<_>>().join("  /  ");
            let (detail, buttons) = if item.confirming(visit) {
                (t!("Clear all skips for this game? Canceled tasks stay removed. The next check may download an update."),
                    vec![(Action::Back, t!("Back")), (Action::Enable, t!("Resume automatic updates"))])
            } else {
                let reason = if !item.unknown {
                    t!("Skipped versions are listed below. Other verified versions can update automatically.")
                } else {
                    t!("Canceled version unknown. Automatic updates for this game are paused.")
                };
                (reason, vec![(Action::AskEnable, t!("Resume automatic updates"))])
            };
            let detail = if item.commit_failed { format!("{}  {}", t!("Could not save. The task is still on hold. Try again."), detail) }
                else { detail.to_owned() };
            View { title, detail, location, buttons, ticket: item.ticket, row_id: item.row_id }
        });
        rows.chain(skipped)
    }

    pub(super) fn desktop(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, visit: &Visit) {
        let held = &ctx.state.held;
        let mut send = None;
        if let Some(msg) = warning(held) {
            ui.label(w::text(msg, 14.0, t.danger));
            if held.unsaved && !held.unreadable && ui.push_id(("save-queue", visit.id), |ui| {
                w::button(ui, t, None, t!("Retry saving"), w::Kind::Ghost, w::Size::Sm)
            }).inner.clicked() {
                send = Some(client::Command::RetryQueueSave);
            }
        }
        if !held.is_empty() {
            w::section(ui, t, t!("Downloads on hold"), None);
        }
        for card in cards(ctx.state, visit.id) {
            ui.push_id(("held", visit.id, card.ticket), |ui| {
                w::card(t).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(w::text_bold(&card.title, 16.0, t.text));
                    ui.label(w::text(&card.detail, 14.0, t.text));
                    ui.label(w::text(&card.location, 13.0, t.text_dim));
                    ui.horizontal_wrapped(|ui| {
                        for (action, label) in card.buttons {
                            let button = ui.push_id(std::mem::discriminant(&action), |ui| {
                                w::button(ui, t, None, label, w::Kind::Ghost, w::Size::Sm)
                            });
                            if button.inner.clicked() {
                                send = Some(client::Command::HeldDownload { ticket: card.ticket, visit: visit.id, action });
                            }
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }
        if let Some(cmd) = send { visit.send(cmd, |cmd| ctx.send(cmd)); }
    }
}

// Only new automatic queue admissions are subject to this window. Never send
// pause/resume here: a queued request may be manual or explicitly paused.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl DownloadSettings {
    fn auto_window(&self) -> Option<(u8, u8)> {
        self.schedule.then_some((self.schedule_from, self.schedule_to))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn admits_update(window: Option<(u8, u8)>, local_hm: &str) -> bool {
    let Some((start, end)) = window else { return true };
    let Some((h, m)) = local_hm.split_once(':') else { return false };
    let (Ok(hour), Ok(minute)) = (h.parse::<u8>(), m.parse::<u8>()) else { return false };
    if start >= 24 || end >= 24 || hour >= 24 || minute >= 60 { return false; }
    if start <= end {
        (start..end).contains(&hour)
    } else {
        hour >= start || hour < end
    }
}

// Check a deferred scan at a local hour boundary without maintaining a
// per-frame clock or an OS wake alarm. Re-evaluate local time there for DST.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn next_update_check(window: (u8, u8), hm: &str, seconds_remaining: u64) -> Option<u64> {
    if window.0 >= 24 || window.1 >= 24 || window.0 == window.1 {
        return None;
    }
    let (hour, minute) = hm.split_once(':')?;
    let (hour, minute) = (hour.parse::<u64>().ok()?, minute.parse::<u64>().ok()?);
    if hour >= 24 || minute >= 60 || !(1..=60).contains(&seconds_remaining) {
        return None;
    }
    Some((59 - minute) * 60 + seconds_remaining)
}

// The desktop sliders store arbitrary values. A controller step should
// move to the next strictly higher/lower preset, even between presets.
pub(crate) fn download_step(presets: &[u32], current: u32, delta: i32) -> u32 {
    if delta == 0 { return current; }
    if delta < 0 {
        presets.iter().rev().copied().find(|v| *v < current).unwrap_or(current)
    } else if let Some(next) = presets.iter().copied().find(|v| *v > current) {
        next
    } else if delta > 1 {
        presets.first().copied().unwrap_or(current)
    } else {
        current
    }
}

#[cfg(test)]
mod download_policy_tests {
    use super::*;

    #[test]
    fn stored_windows_wrap_midnight_and_end_exclusively() {
        let mut s = DownloadSettings::default();
        assert!(admits_update(s.auto_window(), "--:--"));
        s.schedule = true;
        for (from, to) in [(1, 7), (22, 6), (23, 0), (0, 1), (6, 6)] {
            s.schedule_from = from;
            s.schedule_to = to;
            for h in 0..24 {
                let inside = (h + 24 - from) % 24 < (to + 24 - from) % 24;
                for m in ["00", "59"] {
                    assert_eq!(admits_update(s.auto_window(), &format!("{h:02}:{m}")), inside);
                }
            }
        }
        for bad in ["--:--", "24:00", "02:60", ""] {
            assert!(!admits_update(Some((1, 7)), bad));
        }
        assert!(!admits_update(Some((25, 7)), "02:30"));
        assert!(!admits_update(Some((1, 24)), "02:30"));
    }

    #[test]
    fn deferred_scans_recheck_at_the_hour_but_never_schedule_disabled_windows() {
        assert_eq!(next_update_check((22, 6), "21:59", 1), Some(1));
        assert_eq!(next_update_check((1, 6), "23:00", 60), Some(3600));
        assert_eq!(next_update_check((1, 6), "00:17", 4), Some(2524));
        for (window, clock) in [((0, 0), "00:00"), ((1, 24), "21:00"), ((1, 7), "--:--")] {
            assert!(next_update_check(window, clock, 60).is_none());
        }
    }

    #[test]
    fn controller_keeps_custom_settings_until_a_direction_is_chosen() {
        let speeds = [256, 500, 1_000, 2_500, 5_000, 10_000];
        assert_eq!(download_step(&speeds, 7_500, 0), 7_500);
        assert_eq!(download_step(&speeds, 7_500, -1), 5_000);
        assert_eq!(download_step(&speeds, 7_500, 1), 10_000);
        assert_eq!(download_step(&speeds, 350, -1), 256);
        assert_eq!(download_step(&speeds, 256, -1), 256);
        assert_eq!(download_step(&speeds, 10_000, 1), 10_000);
        assert_eq!(download_step(&speeds, 10_000, 2), 256);
        assert_eq!(download_step(&[4, 8, 16, 24, 32, 48], 31, 1), 32);
    }

    #[test]
    fn queued_phase_stays_in_queue_controls_and_never_masquerades_as_active() {
        use model::{DownloadPhase as P, DownloadStatus};

        for phase in [P::Preparing, P::Checking, P::Downloading, P::Verifying, P::Finishing] {
            assert!(is_running(&DownloadStatus { phase, ..Default::default() }));
        }
        for phase in [P::Queued, P::Done, P::Failed] {
            assert!(!is_running(&DownloadStatus { phase, ..Default::default() }));
        }

        let active_dl = DownloadStatus { app_id: 10, phase: P::Downloading, paused: true, ..Default::default() };
        let queued_dl = DownloadStatus { app_id: 20, phase: P::Queued, paused: false, ..Default::default() };
        let failed_dl = DownloadStatus { app_id: 30, phase: P::Failed, ..Default::default() };

        let active: Vec<DownloadStatus> = [&active_dl, &queued_dl, &failed_dl]
            .into_iter()
            .filter(|d| is_running(d))
            .cloned()
            .collect();
        assert_eq!(active.iter().map(|d| d.app_id).collect::<Vec<_>>(), vec![10]);

        // Queued app with a DownloadPhase::Queued status stays in the reorderable/cancellable queue.
        assert_eq!(queued_apps(&[10, 20, 30], &active), vec![20, 30]);

        // Paused banner is accurate when only active transfers are checked, not Queued entries.
        let active_refs: Vec<&DownloadStatus> = active.iter().collect();
        assert!(all_paused(&active_refs));
        let finishing = DownloadStatus { app_id: 10, phase: P::Finishing, paused: true, ..Default::default() };
        assert!(!all_paused(&[&finishing]));

        // Re-queued, held, or worker-active failures are not duplicated in finished results.
        assert!(!is_finished_result(&failed_dl, &[30], false, false));
        assert!(!is_finished_result(&failed_dl, &[], true, false));
        assert!(!is_finished_result(&failed_dl, &[], false, true));
        assert!(is_finished_result(&failed_dl, &[20], false, false));
    }
}
