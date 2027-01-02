//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use i18n::t;
use client::cloud::{BackupInventory, CloudIssue, CloudPendingKey, CloudPendingReadout, CloudRunResult, CloudRuntimeView};
use client::{Event, Link, State};
use model::{AppId, SteamId};
use super::super::Frame;
use super::{Act, Row, Page, act, action_row, toggle_enabled};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Owner {
    id: SteamId,
    epoch: u64,
}

impl Owner {
    fn current(state: &State) -> Option<Self> {
        let id = crate::offline_ui::session_owner(state)?;
        (state.launch_epoch != 0).then_some(Self { id, epoch: state.launch_epoch })
    }

    fn is_current(self, state: &State) -> bool {
        Self::current(state) == Some(self)
    }
}

#[derive(Clone)]
struct Visit {
    owner: Owner,
    view: CloudRuntimeView,
    // Rotated on a link boundary even if the account and login epoch stayed the same.
    connection: Arc<()>,
    link: Link,
    root_generation: u64,
    transport: TransportObservation,
}

/// Actor loss can precede the UI Link event. Observing that loss must retire
/// the original receipt/row token, not just hide a clone for one frame.
/// A later actor recovery alone cannot reauthorize the old readout.
#[derive(Clone, Copy)]
struct TransportObservation {
    actor_online: bool,
    lost_before_link: bool,
}

impl TransportObservation {
    fn new(actor_online: bool) -> Self {
        Self { actor_online, lost_before_link: false }
    }

    fn observe(&mut self, link: Link, actor_online: bool,
        connection: &mut Arc<()>, receipts: &mut Receipts) {
        if self.actor_online == actor_online { return; }
        if self.actor_online && !actor_online && link == Link::Online {
            self.lost_before_link = true;
        }
        self.actor_online = actor_online;
        *connection = Arc::new(());
        *receipts = Receipts { pending: CloudPendingReadout::Stale, ..Receipts::default() };
    }

    fn admits_action(&mut self, link: Link, online: bool, connection: &mut Arc<()>,
        receipts: &mut Receipts, shown: &Arc<()>) -> bool {
        self.observe(link, online, connection, receipts);
        Arc::ptr_eq(connection, shown)
    }

    fn current_actor_online(self) -> bool {
        self.actor_online && !self.lost_before_link
    }
}

fn observe_root_generation(
    current: &mut u64,
    next: u64,
    connection: &mut Arc<()>,
    receipts: &mut Receipts,
) -> bool {
    if *current == next {
        return false;
    }
    *current = next;
    *connection = Arc::new(());
    receipts.working.clear();
    receipts.report_turns.clear();
    receipts.conflicts.clear();
    receipts.last = None;
    receipts.last_issue = None;
    receipts.last_transfer = None;
    true
}

impl Visit {
    fn observe_actor(&mut self, online: bool, receipts: &mut Receipts) {
        self.transport.observe(self.link, online, &mut self.connection, receipts);
    }

    fn observe_root(&mut self, root_generation: u64, receipts: &mut Receipts) {
        observe_root_generation(&mut self.root_generation, root_generation, &mut self.connection, receipts);
    }

    fn attempt_scope(&self) -> AttemptScope {
        AttemptScope {
            owner: self.owner,
            view: Some(self.view.clone()),
            connection: self.connection.clone(),
            root_generation: self.root_generation,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloudConnection {
    Online,
    Offline,
    Reconnecting,
    Unverified,
}

impl CloudConnection {
    fn from_links(ui: Link, actor_online: bool) -> Self {
        match ui {
            Link::Online if actor_online => Self::Online,
            // The actor has retired its transport, but no new UI Link has
            // arrived. That is not proof of intentional offline mode.
            Link::Online => Self::Unverified,
            Link::Offline => Self::Offline,
            Link::Reconnecting { .. } => Self::Reconnecting,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Online => t!("Online"),
            Self::Offline => t!("Offline"),
            Self::Reconnecting => t!("Reconnecting…"),
            Self::Unverified => t!("Not yet verified"),
        }
    }

    fn hold_reason(self) -> Option<&'static str> {
        match self {
            Self::Online => None,
            Self::Offline => Some(t!("Reconnect to review")),
            Self::Reconnecting | Self::Unverified => Some(self.label()),
        }
    }
}

fn is_successful_readout(result: CloudRunResult) -> bool {
    matches!(result, CloudRunResult::Checked | CloudRunResult::Transferred)
}

#[derive(Clone, Default)]
struct Receipts {
    pending: CloudPendingReadout,
    pending_retry: Option<(CloudPendingKey, u64, bool)>,
    working: BTreeMap<AppId, u64>,
    // Completed, paired per-app display turns for this connection/root only.
    report_turns: BTreeMap<AppId, u64>,
    // A conflict can count without granting Settings a manual review turn.
    conflicts: BTreeMap<AppId, Option<u64>>,
    last: Option<(AppId, u64, CloudRunResult, u64)>,
    last_issue: Option<CloudIssue>,
    last_transfer: Option<(AppId, u64, u64)>,
}

impl Receipts {
    /// Reserve at most one click per frame, and never duplicate an admitted read.
    fn reserve_pending_retry(&mut self, key: CloudPendingKey, frame: u64) -> bool {
        if !matches!(self.pending, CloudPendingReadout::Failed)
            || self.pending_retry.is_some_and(|(old, prior_frame, accepted)|
                old == key && (accepted || prior_frame == frame)) { return false; }
        self.pending_retry = Some((key, frame, false));
        true
    }

    fn finish_pending_retry(&mut self, key: CloudPendingKey, frame: u64, accepted: bool) {
        if self.pending_retry == Some((key, frame, false)) {
            self.pending_retry = Some((key, frame, accepted));
        }
    }

    // The actor can drop its transport before the UI receives Link. Neither
    // side alone can prove that the old per-connection receipts are still live.
    fn for_display(self, link: Link, actor_online: bool) -> (CloudConnection, Self) {
        let connection = CloudConnection::from_links(link, actor_online);
        if connection == CloudConnection::Online {
            (connection, self)
        } else {
            (connection, Self { pending: CloudPendingReadout::Stale, ..Self::default() })
        }
    }

    fn active_games(
        &self, online: bool, actor_active: impl IntoIterator<Item = AppId>,
        mut current_turn: impl FnMut(AppId) -> Option<u64>,
    ) -> std::collections::BTreeSet<AppId> {
        if !online { return Default::default(); }
        // An admitted actor can already be busy before its begin event has
        // reached this observer. Count the same unique positive busy evidence
        // used to suppress check/review controls, not only our local turns.
        // An exact exit-upload retirement can remove the State begin without
        // a report. A cached begin alone no longer proves that game is busy.
        let local_active = self.working.iter().filter_map(|(&id, &turn)| {
            (current_turn(id) == Some(turn)).then_some(id)
        });
        local_active.chain(actor_active).filter(|id| *id != 0).collect()
    }

    fn retire_success_for_remote_play(&mut self, app: AppId) {
        if self.last.is_some_and(|(id, _, result, _)| id == app && is_successful_readout(result)) {
            self.last = None;
            self.last_issue = None;
        }
        if self.last_transfer.is_some_and(|(id, _, _)| id == app) {
            self.last_transfer = None;
        }
    }

    fn observe_current(&mut self, state: &State, event: &Event, transport: TransportObservation) {
        if state.online() && transport.current_actor_online() {
            self.observe(state, event);
        }
    }

    fn observe(&mut self, state: &State, event: &Event) {
        match event {
            Event::OtherDevicePlaying { owner, epoch, blocked: Some(true), app_id: Some(app) }
                if *app != 0 && state.online() && Owner::current(state) == Some(Owner { id: *owner, epoch: *epoch }) =>
            {
                // An authenticated playback notice can retire the historical
                // setting's summary for this game, never another game's.
                self.retire_success_for_remote_play(*app);
            }
            Event::CloudSyncing { app_id } => {
                if let Some(begun) = state.cloud_pending_readout_stamp(*app_id) {
                    self.working.insert(*app_id, begun.turn);
                    self.conflicts.remove(app_id);
                }
            }
            Event::CloudReport { report, .. } => {
                let id = report.app_id;
                let Some(turn) = self.working.get(&id).copied() else { return };
                // The post-State reducer must have settled the same accepted begin.
                // A rejected, unmatched or duplicate report cannot advance the page.
                let Some(stamp) = state.cloud_readout_stamp(id).filter(|s| s.turn == turn) else { return };
                let Some(applied) = state.cloud.get(&id).filter(|r|
                    crate::builtin::library::Library::cloud_reports_match(r,report)) else { return };
                self.working.remove(&id);
                self.report_turns.insert(id, turn);
                let result = if !applied.errors.is_empty() {
                    CloudRunResult::Failed
                } else if applied.review_changed {
                    CloudRunResult::Changed
                } else if !applied.conflicts.is_empty() {
                    let manual = super::super::cloud_conflict::verified_origin(state, applied) == Some(None);
                    self.conflicts.insert(id, manual.then_some(turn));
                    CloudRunResult::Conflicts
                } else if applied.downloaded != 0 || applied.uploaded != 0 {
                    CloudRunResult::Transferred
                } else {
                    CloudRunResult::Checked
                };
                if !is_successful_readout(result) || state.cloud_success_display_current(&stamp) {
                    self.last = Some((id, applied.finished, result, turn));
                    self.last_issue = stamp.issue;
                    if result == CloudRunResult::Transferred {
                        self.last_transfer = Some((id, applied.finished, turn));
                    }
                }
            }
            _ => {}
        }
        // Use the State reducer's paired account/epoch/connection/read projection,
        // not the handoff view's historical snapshot of the online queue.
        self.pending = state.cloud_pending_readout().clone();
        if self.pending_retry.is_some_and(|(key, _, _)| client::failed_cloud_pending_key(state) != Some(key)) {
            self.pending_retry = None;
        }
    }
}

fn keeps_connection(prior: (Owner, bool), next: (Owner, bool), same_view: bool, logged_in: bool) -> bool {
    prior == next && same_view && !logged_in
}

/// LoggedIn can leave the previous launch epoch in State until the matching
/// LaunchEpoch arrives. The UI cannot bind a new login to that stale epoch.
#[derive(Default)]
struct LoginBoundary {
    awaiting: Option<(SteamId, u64)>,
}

impl LoginBoundary {
    fn accept(&mut self, state: &State, event: &Event) -> bool {
        if let Event::LoggedIn { steam_id, .. } = event {
            self.awaiting = Some((*steam_id, state.launch_epoch));
            return false;
        }
        if matches!(event, Event::Connecting | Event::LoggedOut { .. }
            | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. }) {
            self.awaiting = None;
            return false;
        }
        if let Some((owner, floor)) = self.awaiting {
            if !matches!(event, Event::LaunchEpoch { owner: actual, epoch }
                if *actual == owner && *epoch > floor
                    && Owner::current(state) == Some(Owner { id: owner, epoch: *epoch }))
            {
                return false;
            }
            self.awaiting = None;
        }
        true
    }
}

thread_local! {
    static OVERVIEW: RefCell<Option<(Visit, Receipts)>> = const { RefCell::new(None) };
    static LOGIN_BOUNDARY: RefCell<LoginBoundary> = const { RefCell::new(LoginBoundary { awaiting: None }) };
}

/// Called by the existing Settings observer *after* the admitted event is applied.
/// Retain only this settings readout's scalar receipts, not a copy of CloudReport.
pub(super) fn observe_after_apply(state: &State, event: &Event) {
    if !matches!(event, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
        | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. }
        | Event::Link(_) | Event::LaunchEpoch { .. } | Event::CloudPendingPaired(_)
        | Event::CloudSyncing { .. } | Event::CloudReport { .. } | Event::OtherDevicePlaying { .. })
    {
        return;
    }
    let admitted = LOGIN_BOUNDARY.with_borrow_mut(|boundary| boundary.accept(state, event));
    OVERVIEW.with_borrow_mut(|slot| {
        if !admitted {
            *slot = None;
            return;
        }
        let candidate = Owner::current(state).zip(crate::offline_ui::cloud_view())
            .and_then(|(owner, view)| {
                let summary = view.snapshot().filter(|summary| summary.owner == owner.id)?;
                Some((owner, view, summary.online, summary.root_generation))
            });
        let Some((owner, view, actor_online, root_generation)) = candidate else {
            *slot = None;
            return;
        };
        let online = state.online();
        if !slot.as_ref().is_some_and(|(v, _)| keeps_connection(
            (v.owner, v.link == Link::Online), (owner, online), v.view.same_login(&view),
            matches!(event, Event::LoggedIn { .. }),
        ))
        {
            // Only a genuine owner/login/epoch or UI link boundary admits a
            // fresh observation after an actor-only transport loss.
            *slot = Some((Visit { owner, view, connection: Arc::new(()), link: state.link,
                root_generation, transport: TransportObservation::new(actor_online) }, Receipts::default()));
        }
        if let Some((visit, receipts)) = slot {
            // Offline and reconnecting share no online transfer permit but
            // are not the same visible state. Refresh without inventing a turn.
            visit.link = state.link;
            visit.observe_root(root_generation, receipts);
            visit.observe_actor(actor_online, receipts);
            receipts.observe_current(state, event, visit.transport);
        }
    });
}

/// Revalidate the actor's live view at the actual paint boundary. Keep the
/// retirement in the source slot and retire action tokens before cloning rows.
fn current_overview(state: &State) -> Option<(Visit, Receipts, client::cloud::CloudRuntimeSummary)> {
    with_current_overview(state, |visit, receipts, summary| (visit.clone(), receipts.clone(), summary))
}

fn with_current_overview<R>(state: &State,
    read: impl FnOnce(&Visit, &Receipts, client::cloud::CloudRuntimeSummary) -> R) -> Option<R> {
    let live = crate::offline_ui::cloud_view();
    OVERVIEW.with_borrow_mut(|slot| {
        let summary = slot.as_ref().and_then(|(visit, _)| {
            if !visit.owner.is_current(state) || visit.link != state.link { return None; }
            live.as_ref().filter(|view| view.same_login(&visit.view))?
                .snapshot().filter(|summary| summary.owner == visit.owner.id)
        });
        let Some(summary) = summary else {
            *slot = None;
            return None;
        };
        let (visit, receipts) = slot.as_mut()?;
        visit.observe_root(summary.root_generation, receipts);
        visit.observe_actor(summary.online, receipts);
        Some(read(visit, receipts, summary))
    })
}

impl crate::bigpicture::steam_ui::game_menus::PropertiesCloudReadout {
    pub(in crate::bigpicture) fn current(state: &State, app: AppId) -> Self {
        let pending = state.cloud_pending.contains(&app);
        with_current_overview(state, |visit, receipts, _| Self::from_source(visit.link,
            visit.transport.current_actor_online().then_some(&visit.connection),
            receipts.report_turns.get(&app).copied(), pending))
            .unwrap_or_else(|| Self::from_source(state.link, None, None, pending))
    }

    pub(in crate::bigpicture) fn from_source(link: Link, source: Option<&Arc<()>>,
        report_turn: Option<u64>, pending: bool) -> Self {
        let connection = CloudConnection::from_links(link, source.is_some());
        if connection == CloudConnection::Online {
            Self { connection: source.cloned(), report_turn, hold: None }
        } else {
            let reason = match connection {
                CloudConnection::Offline if pending => t!("Saves pending. Reconnect to check them."),
                CloudConnection::Offline => t!("Cloud files are unavailable offline."),
                _ => connection.label(),
            };
            Self { connection: None, report_turn: None, hold: Some(reason) }
        }
    }
}

fn unbound_activity(state: &State, demo: bool) -> &'static str {
    if demo || state.account == "demo" { return t!("Unavailable in Demo mode"); }
    if crate::offline_ui::session_owner(state).is_none() { return t!("No current account data"); }
    // The UI link is known, but no current actor/read exists. An online
    // transport cannot attest to a transfer, an empty queue, or a backup.
    CloudConnection::from_links(state.link, false).hold_reason().unwrap_or(t!("Not yet verified"))
}

fn guest_device_controls(state: &State) -> bool {
    state.account != "demo" && crate::offline_ui::session_owner(state).is_none()
        && crate::offline_ui::cloud_view().is_none()
}

fn library_permits(lib: &crate::builtin::library::Library, cx: &extensions::Ctx<'_>, id: AppId) -> bool {
    !lib.launch_dialog_pending() && !lib.has_cloud_hold() && !lib.is_app_busy(cx, id)
}

fn permits_action_library(f: &mut Frame<'_>, id: AppId) -> bool {
    super::super::screens::with_library(f.app, f.actions, |lib, cx|
        library_permits(lib, cx, id)).unwrap_or(false)
}

// Borrow the actual library once. A missing extension denies only cloud transfer
// entries; it does not suppress status, local backup browsing or preferences.
fn project_with_library<R>(f: &mut Frame<'_>,
    mut project: impl FnMut(&State, &local::LocalState, &dyn Fn(AppId) -> bool) -> R) -> R {
    super::super::screens::with_library(f.app, f.actions, |lib, cx|
        project(cx.state, cx.local, &|id| library_permits(lib, cx, id)))
        .unwrap_or_else(|| project(&f.app.state, &f.app.local, &|_| false))
}

pub(super) fn rows(bp: &super::super::BigPicture, f: &mut Frame<'_>, ctx: &egui::Context,
    allowed: bool) -> Vec<Row> {
    let presentation = present_cloud_page(bp, f, ctx).map(|page| (ctx, page, f.now));
    let after_exit = f.app.prefs.bp_manage_screenshots_after_game;
    let demo = f.app.demo;
    project_with_library(f, |state, local, open|
        rows_inner(state, demo, allowed, after_exit, presentation, Some(local), open))
}

fn rows_inner(state: &State, demo: bool, allowed: bool, after_exit: bool,
    presentation: Option<(&egui::Context, PageWitness, f64)>, local: Option<&local::LocalState>,
    library_allows: impl Fn(AppId) -> bool) -> Vec<Row> {
    let overview = (!demo).then(|| current_overview(state)).flatten();
    let bound = overview.as_ref().map(|(visit, _, _)| visit.clone());
    // Keep genuine device preferences in a signed-out visit. Do not paint
    // an enabled action when its existing click guard cannot accept it.
    let enabled = !demo && (bound.is_some() || guest_device_controls(state));
    let policy_note = if allowed { t!("Enable Steam Cloud for supported games on this device.") }
        else { t!("Automatic Steam Cloud sync is off in Settings.") };
    // The saved policy and editor availability are independent. An online UI
    // link alone cannot verify an unbound cloud source.
    let policy_hold = (!enabled && !demo && crate::offline_ui::session_owner(state).is_some()).then(||
        format!("{}: {}", t!("Cloud settings unavailable"), CloudConnection::from_links(state.link, false).label()));
    let cloud_policy_view = bound.clone();
    let screenshots_policy_view = bound.clone();
    let gallery_view = bound.clone();
    let mut rows = vec![
        toggle_enabled("cloud-enable", t!("Enable Steam Cloud"),
            policy_hold.as_deref().unwrap_or(policy_note),
            allowed, enabled, act(move |bp, f, ctx| {
                if !local_cloud_control(bp, f, ctx, cloud_policy_view.as_ref()) {
                    stale_settings(f, ctx); return;
                }
                let flags = f.app.shared_flags();
                let changed = {
                    let mut flags = flags.lock().unwrap_or_else(|e| e.into_inner());
                    apply_visible_bool(&mut flags.cloud, allowed)
                };
                if !changed { stale_settings(f, ctx); }
            })),
        toggle_enabled("cloud-manage-after-game", t!("Screenshot management"),
            t!("After a game with a saved screenshot, open the screenshot manager in Big Picture."),
            after_exit, enabled, act(move |bp, f, ctx| {
                if !local_cloud_control(bp, f, ctx, screenshots_policy_view.as_ref())
                    || !apply_visible_bool(&mut f.app.prefs.bp_manage_screenshots_after_game, after_exit)
                { stale_settings(f, ctx); }
            })),
        if enabled { action_row("cloud-screenshots", ui::icons::CAMERA, t!("Open screenshot manager"),
            act(move |bp, f, ctx| {
                if local_cloud_control(bp, f, ctx, gallery_view.as_ref()) {
                    bp.open(Page::Embedded("screenshots".into(), None), f.now);
                } else { stale_settings(f, ctx); }
            })) } else { info(t!("Open screenshot manager"), unbound_activity(state, demo)) },
    ];
    let Some((visit, receipts, s)) = overview else {
        rows.push(info(t!("Cloud activity"), unbound_activity(state, demo)));
        // The scope description is not a runtime receipt. Keep it visible
        // for this account while the current connection is being verified.
        if !demo && crate::offline_ui::session_owner(state).is_some() {
            rows.push(quota_scope_row());
        }
        return rows;
    };
    let (connection, receipts) = receipts.for_display(visit.link, visit.transport.current_actor_online());
    let online = connection == CloudConnection::Online;
    let hold_reason = connection.hold_reason();
    let active = receipts.active_games(online, s.active.iter().copied(), |id| {
        state.cloud_pending_readout_stamp(id).map(|stamp| stamp.turn)
    });
    rows.push(info(t!("Cloud connection"), connection.label()));
    if let Some(reason) = hold_reason {
        rows.push(info(t!("Cloud activity"), reason));
    } else {
        rows.push(info(t!("Games syncing"), active.len()));
        rows.push(info(t!("Games with conflicts"), receipts.conflicts.len()));
    }
    // K's admitted receipts remain the authority for account readouts. E's
    // live busy guard also keeps a check or review from being offered mid-sync.
    let visit_scope = visit.attempt_scope();
    let current_attempts = if online {
        let pending = receipts.pending.ready().map(|(key, _)| key);
        presentation.map(|(ctx, _, now)| attempts_for(ctx, &visit_scope, pending).into_iter()
            .map(|(id, attempt)| {
                let installed = local.and_then(|local| crate::offline_ui::cloud_review_install(state, local, id));
                let progress = project_copy_progress(&attempt.source, installed.as_deref(),
                    attempt.sequence, attempt.progress(state, now));
                (id, (progress, attempt.prior_turn))
            }).collect::<BTreeMap<_,_>>())
            .unwrap_or_default()
    } else { BTreeMap::new() };
    let current_check = |id| current_attempts.get(&id).map(|&(progress, _)| progress);
    let (pending_count, check_rows) = pending_readout_rows(connection, &receipts.pending, &active, |key, id, busy| {
        pending_check_row(
            state,
            local,
            presentation.map(|(ctx, page, _)| (ctx, page)),
            key,
            id,
            busy,
            library_allows(id),
            current_check(id).unwrap_or(CheckProgress::Idle),
            |page, expected| game_action(&visit, id, GameAction::Check(key),
                Some(CheckClick { page, expected })),
        )
    });
    if let Some(pending_count) = pending_count { rows.push(pending_count); }
    if online && matches!(receipts.pending, CloudPendingReadout::Failed)
        && let Some(key) = client::failed_cloud_pending_key(state)
        && let Some((_, page, _)) = presentation
    {
        if receipts.pending_retry.is_some_and(|(old, _, accepted)| old == key && accepted) {
            rows.push(info(t!("Retry"), t!("Loading")));
        } else {
            let retry_visit = visit.clone();
            rows.push(action_row("cloud-pending-retry", ui::icons::REFRESH, t!("Retry"),
                act(move |bp, f, ctx| {
                    if !page.current(bp, f, ctx) || !current(&retry_visit, f)
                        || !retry_visit.transport.current_actor_online()
                        || client::failed_cloud_pending_key(&f.app.state) != Some(key) { unavailable(f); return; }
                    let reserved = OVERVIEW.with_borrow_mut(|slot| {
                        let Some((_, current)) = slot.as_mut() else { return false; };
                        current.reserve_pending_retry(key, page.frame)
                    });
                    if !reserved { return; }
                    let accepted = f.app.client.try_retry_cloud_pending(&f.app.state, key);
                    OVERVIEW.with_borrow_mut(|slot| {
                        if let Some((_, current)) = slot.as_mut() {
                            current.finish_pending_retry(key, page.frame, accepted);
                        }
                    });
                    if !accepted { unavailable(f); }
                    ctx.request_repaint();
                })));
        }
    }
    let wall_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    rows.extend(history_rows(&receipts, hold_reason, &active, &current_attempts, wall_now,
        |id, turn| current_low_space_for_copy(state, local, id, turn, current_check(id))));
    rows.push(quota_scope_row());
    let inventory = match s.backups {
        BackupInventory::Unchecked => t!("Not yet verified").into(),
        BackupInventory::Scanning => t!("Verifying local backups…").into(),
        BackupInventory::Verified(n) => t!("{n} verified restore points", n = n),
        BackupInventory::Unavailable => t!("Could not verify local backups").into(),
    };
    rows.push(info(t!("Local rollback backups"), inventory));
    let check = visit.clone();
    if s.backups == BackupInventory::Scanning {
        rows.push(info(t!("Verify local rollback backups"), t!("Verifying local backups…")));
    } else {
        rows.push(action_row("cloud-verify-backups", ui::icons::REFRESH, t!("Verify local rollback backups"),
            act(move |bp, f, ctx| {
                if !cloud_page_current(bp, f, ctx) || !current(&check, f) { unavailable(f); return; }
                let Some(snapshot) = check.view.snapshot() else { unavailable(f); return; };
                if snapshot.backups == BackupInventory::Scanning {
                    f.actions.push(extensions::Action::Toast(t!("Verifying local backups…").into()));
                    return;
                }
                let repaint = ctx.clone();
                check.view.refresh_backups(move || repaint.request_repaint());
            })));
    }
    rows.extend(check_rows);
    // An exact attempt can settle while the independent queue is loading,
    // failed or has dropped this app. Keep its outcome visible without
    // granting any action until Ready positively re-admits the app.
    for (&id, &(progress, _)) in &current_attempts {
        let busy = active.contains(&id) || state.cloud_syncing.contains(&id);
        if let Some(row) = unlisted_check_row(&receipts.pending, id, busy, progress) {
            if matches!(progress, CheckProgress::Waiting { .. })
                && let Some((ctx, _, _)) = presentation {
                ctx.request_repaint_after(std::time::Duration::from_secs(1));
            }
            rows.push(row);
        }
    }
    for (&id, &turn) in &receipts.conflicts {
        rows.push(review_conflict_row_for_state(
            state,
            local,
            online,
            active.contains(&id),
            library_allows(id),
            id,
            turn,
            current_check(id),
            review_source_current,
            |turn| game_action(&visit, id, GameAction::Review(turn), None),
        ));
    }
    let mut browse = s.backup_apps;
    browse.extend(receipts.conflicts.keys().copied());
    if let Some((id, _, _, _)) = receipts.last { browse.insert(id); }
    for id in browse {
        rows.push(browse_row(state, local, id, || game_action(&visit, id, GameAction::Browse, None)));
    }
    rows
}

// Share the account pending projection. Unknown or stale data does not
// construct a button, and a previously rendered callback must recheck its key.
#[cfg(test)]
fn pending_readout(
    connection: CloudConnection, pending: &CloudPendingReadout,
    active: &std::collections::BTreeSet<model::AppId>,
    mut check: impl FnMut(CloudPendingKey, model::AppId) -> Act,
) -> (Option<Row>, Vec<Row>) {
    pending_readout_rows(connection, pending, active, |key,id,busy|
        game_row(connection == CloudConnection::Online, busy, id, GameAction::Check(key), || check(key,id)))
}

fn pending_readout_rows(
    connection: CloudConnection,
    pending: &CloudPendingReadout,
    active: &std::collections::BTreeSet<model::AppId>,
    mut check: impl FnMut(CloudPendingKey, model::AppId, bool) -> Row,
) -> (Option<Row>, Vec<Row>) {
    let online = connection == CloudConnection::Online;
    let summary = match connection {
        CloudConnection::Online if matches!(pending, CloudPendingReadout::Stale) => {
            // The transport is back, but the new queue read has not been
            // admitted. Don't suggest reconnecting again or claim zero.
            Some(t!("Not yet verified").to_owned())
        }
        CloudConnection::Online => crate::offline_ui::pending_save_summary(pending),
        CloudConnection::Offline => crate::offline_ui::pending_save_summary(&CloudPendingReadout::Stale),
        CloudConnection::Reconnecting | CloudConnection::Unverified => connection.hold_reason().map(str::to_owned),
    };
    let count = summary.map(|text| info(t!("Pending offline saves (games)"), text));
    let games = online.then(|| pending.ready()).flatten().map(|(key, apps)| {
        apps.iter().copied().filter(|id| *id != 0).map(|id| {
            check(key, id, active.contains(&id))
        }).collect()
    }).unwrap_or_default();
    (count, games)
}

fn quota_scope_row() -> Row {
    info(t!("Account cloud quota"), t!("Steam reports usage and limits per game; no account total is available here."))
}

fn info(label: &str, value: impl ToString) -> Row {
    Row::Info { label: label.to_owned(), value: value.to_string() }
}

fn apply_visible_bool(current: &mut bool, shown: bool) -> bool {
    if *current != shown { return false; }
    *current = !shown;
    true
}

fn cloud_page_visible(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
    bp.active && bp.page() == Page::Settings && bp.settings.section == super::CLOUD_READOUT
        && !f.app.demo && !bp.pin_modal_open()
        && !bp.is_surface_pin_restricted(super::family_pin::RestrictedSurface::Settings)
        && crate::bigpicture::handoff::focused(ctx)
}

fn cloud_page_current(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
    cloud_page_visible(bp, f, ctx) && ctx.current_pass_index() == 0 && !ctx.will_discard()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageWitness {
    sequence: u64, frame: u64, visit: u64, opened: u64, owner: Owner,
}

#[derive(Clone, Copy)]
struct PresentedPage { witness: PageWitness, visible: bool }

fn page_witness_key() -> egui::Id { egui::Id::new("settings-cloud-page-presentation") }

impl PresentedPage {
    fn observe(old: Option<Self>, frame: u64, visit: u64, opened: u64, owner: Owner) -> Option<Self> {
        let sequence = match old {
            Some(old) if old.visible && old.witness.visit == visit && old.witness.opened == opened
                && old.witness.owner == owner && (old.witness.frame == frame
                    || old.witness.frame.checked_add(1) == Some(frame)) => old.witness.sequence,
            Some(old) => old.witness.sequence.checked_add(1)?,
            None => 1,
        };
        Some(Self { witness: PageWitness { sequence, frame, visit, opened, owner }, visible: true })
    }
}

pub(in crate::bigpicture) fn retire_presentation(ctx: &egui::Context) {
    ctx.data_mut(|data| {
        let key = page_witness_key();
        if let Some(mut saved) = data.get_temp::<PresentedPage>(key) {
            saved.visible = false;
            data.insert_temp(key, saved);
        }
    });
}

fn check_page_visible(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
    cloud_page_visible(bp, f, ctx) && !bp.in_game() && ctx.viewport_id() == egui::ViewportId::ROOT
        && bp.menu.is_none() && bp.quick_access.is_none() && !f.app.overlay.is_visible()
        && bp.focus_arbitrator.active_layer() == super::super::focus_arbitrator::ForegroundLayer::LauncherBase
}

fn present_cloud_page(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> Option<PageWitness> {
    let owner = Owner::current(&f.app.state);
    if !check_page_visible(bp, f, ctx) || owner.is_none() {
        retire_presentation(ctx);
        return None;
    }
    let owner = owner?;
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        let key = page_witness_key();
        let next = PresentedPage::observe(data.get_temp(key), frame,
            bp.page_focus_epoch, bp.page_since.to_bits(), owner)?;
        data.insert_temp(key, next);
        Some(next.witness)
    })
}

impl PageWitness {
    fn current(self, bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
        cloud_page_current(bp, f, ctx) && check_page_visible(bp, f, ctx)
            && self.frame == ctx.cumulative_frame_nr() && self.visit == bp.page_focus_epoch
            && self.opened == bp.page_since.to_bits() && self.owner.is_current(&f.app.state)
            && ctx.data(|data| data.get_temp::<PresentedPage>(page_witness_key()))
                .is_some_and(|now| now.visible && now.witness == self)
    }
}

fn local_cloud_control(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context,
    view: Option<&Visit>) -> bool {
    cloud_page_current(bp, f, ctx) && match view {
        // A hot reconnect can retain account, epoch and the actor allocation.
        // A previously painted control still belongs to its original connection.
        Some(visit) => current(visit, f),
        // The two device preferences remain real even without a Steam
        // cloud view. An unbound old row must not enter a new account.
        None => guest_device_controls(&f.app.state),
    }
}

fn stale_settings(f: &mut Frame<'_>, ctx: &egui::Context) {
    f.actions.push(extensions::Action::Toast(t!("Settings changed or could not be saved. Go back and reopen.").into()));
    ctx.request_repaint();
}

fn current(visit: &Visit, f: &Frame<'_>) -> bool {
    let s = &f.app.state;
    if f.app.demo || !visit.owner.is_current(s) || s.link != visit.link {
        return false;
    }
    let Some(summary) = f.app.client.cloud_runtime_view(s.steam_id)
        .filter(|v| v.same_login(&visit.view))
        .and_then(|v| v.snapshot())
        .filter(|summary| summary.owner == visit.owner.id)
    else {
        return false;
    };
    let same_slot = OVERVIEW.with_borrow_mut(|slot| {
        let Some((now, receipts)) = slot.as_mut() else { return false; };
        if !now.view.same_login(&visit.view) || now.owner != visit.owner || now.link != s.link { return false; }
        now.observe_root(summary.root_generation, receipts);
        // A rejected click can be the only observation of an actor outage.
        // Retire the source before comparing, just as the paint/event paths do.
        now.transport.admits_action(now.link, summary.online, &mut now.connection,
            receipts, &visit.connection) && now.root_generation == visit.root_generation
    });
    summary.root_generation == visit.root_generation
        && summary.online == visit.transport.actor_online
        && same_slot
}

fn unavailable(f: &mut Frame<'_>) {
    f.actions.push(extensions::Action::Toast(t!("Cloud action unavailable. Check the account, connection and installed copy.").into()));
}

#[derive(Clone, Copy)]
enum GameAction { Check(CloudPendingKey), Review(u64), Browse }

fn game_row(online: bool, busy: bool, id: model::AppId, action: GameAction, make_action: impl FnOnce() -> Act) -> Row {
    let (key, icon, label) = match action {
        GameAction::Check(_) => ("check", ui::icons::REFRESH, t!("Check pending saves: App {id}", id = id)),
        GameAction::Review(_) => ("review", ui::icons::WARNING, t!("Review conflicts: App {id}", id = id)),
        GameAction::Browse => ("browse", ui::icons::FOLDER, t!("Cloud files and backups: App {id}", id = id)),
    };
    if id == 0 || !online && matches!(action, GameAction::Check(_) | GameAction::Review(_)) {
        return info(&label, t!("Reconnect to review"));
    }
    if busy && matches!(action, GameAction::Check(_) | GameAction::Review(_)) {
        return info(&label, t!("Syncing…"));
    }
    let key = match action {
        // A late pending read cannot inherit the old row's touch/focus ID.
        GameAction::Check(ticket) => format!("cloud-{key}-{id}-{}-{}-{}-{}",
            ticket.owner, ticket.login_epoch, ticket.connection, ticket.read),
        GameAction::Review(turn) => format!("cloud-{key}-{id}-{turn}"),
        GameAction::Browse => format!("cloud-{key}-{id}"),
    };
    action_row(&key, icon, &label, make_action())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowseEntryBlock {
    NotInstalled,
    MultipleCopies,
    Unverified,
    Unavailable,
}

impl BrowseEntryBlock {
    fn reason(self) -> &'static str {
        match self {
            Self::NotInstalled => t!("Not installed"),
            Self::MultipleCopies => t!("Multiple installations"),
            Self::Unverified => t!("Not yet verified"),
            Self::Unavailable => t!("Cloud action unavailable"),
        }
    }
}

/// Shared read-only entry predicate for both Browse row painting and activation.
/// Only a unique, fully scanned installed copy of an owned Cloud game may open
/// per-game properties from the account-wide overview.
fn browse_install_entry(
    state: &State,
    local: Option<&local::LocalState>,
    id: AppId,
) -> Result<std::path::PathBuf, BrowseEntryBlock> {
    if id == 0 || crate::offline_ui::session_owner(state).is_none() {
        return Err(BrowseEntryBlock::Unavailable);
    }
    let Some(apps) = state.apps.as_ref() else {
        return Err(BrowseEntryBlock::Unverified);
    };
    if !apps.get(&id).is_some_and(|a| a.app_id == id && a.cloud.is_some()) {
        return Err(BrowseEntryBlock::Unavailable);
    }
    let Some(local) = local else {
        return Err(BrowseEntryBlock::Unverified);
    };
    if let Some(dir) = crate::offline_ui::cloud_review_install(state, local, id) {
        return Ok(dir);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let games = {
        if !local.incomplete_scans.is_empty() {
            return Err(BrowseEntryBlock::Unverified);
        }
        &local.installations
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let games = &local.games;
    let mut copies = games.iter().filter(|g| g.app_id == id);
    let Some(game) = copies.next() else {
        return Err(BrowseEntryBlock::NotInstalled);
    };
    if copies.next().is_some() {
        return Err(BrowseEntryBlock::MultipleCopies);
    }
    if game.state != model::InstallState::Installed || game.install_dir.as_os_str().is_empty() {
        return Err(BrowseEntryBlock::Unverified);
    }
    Err(BrowseEntryBlock::Unavailable)
}

fn browse_row(
    state: &State,
    local: Option<&local::LocalState>,
    id: AppId,
    make_action: impl FnOnce() -> Act,
) -> Row {
    let label = t!("Cloud files and backups: App {id}", id = id);
    match browse_install_entry(state, local, id) {
        Ok(_) => game_row(true, false, id, GameAction::Browse, make_action),
        Err(block) => info(&label, block.reason()),
    }
}

/// Shared display-only block reason mirroring `game_action`'s local state
/// gates so Check/Review rows degrade to read-only Info instead of dead buttons.
fn game_action_block(state: &State, id: AppId, syncing: bool, library_open: bool) -> Option<&'static str> {
    if syncing || state.cloud_syncing.contains(&id) {
        Some(t!("Syncing…"))
    } else if state.restoring.is_some() {
        Some(t!("Restoring…"))
    } else if state.launching == Some(id) {
        Some(t!("Launching…"))
    } else if state.playing == Some(id) {
        Some(t!("Running"))
    } else if !library_open {
        Some(t!("Cloud action unavailable"))
    } else {
        None
    }
}

fn pending_check_row(
    state: &State,
    local: Option<&local::LocalState>,
    presentation: Option<(&egui::Context, PageWitness)>,
    key: CloudPendingKey,
    id: AppId,
    busy: bool,
    library_open: bool,
    progress: CheckProgress,
    make_action: impl FnOnce(PageWitness, ExpectedCheck) -> Act,
) -> Row {
    let label = t!("Check pending saves: App {id}", id = id);
    if let Some(reason) = game_action_block(state, id, busy, library_open) {
        return info(&label, reason);
    }
    if let Err(block) = browse_install_entry(state, local, id) {
        return info(&label, block.reason());
    }
    let Some((ctx, page)) = presentation else {
        return info(&label, t!("Not yet verified"));
    };
    if matches!(progress, CheckProgress::Waiting { .. }) {
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    check_row(key, id, page, progress, |expected| make_action(page, expected))
}

fn review_conflict_row_for_state(
    state: &State,
    local: Option<&local::LocalState>,
    online: bool,
    busy: bool,
    library_open: bool,
    id: AppId,
    turn: Option<u64>,
    progress: Option<CheckProgress>,
    source_current: impl FnOnce(&State, AppId, &std::path::Path, &model::CloudReport) -> bool,
    make_action: impl FnOnce(u64) -> Act,
) -> Row {
    let label = t!("Review conflicts: App {id}", id = id);
    if !online { return info(&label, t!("Reconnect to review")); }
    if let Some(reason) = game_action_block(state, id, busy, library_open) {
        return info(&label, reason);
    }
    if turn.is_none() || matches!(progress, Some(CheckProgress::NewCopy { .. })) {
        return review_conflict_row(online, busy, id, turn, false, progress, make_action);
    }
    // The receipt already verified the manual report. Recheck the live turn/token
    // without walking every conflict again on each frame. Activation revalidates in full.
    let Some(report) = state.cloud.get(&id).filter(|report|
        state.cloud_readout_stamp(id).is_some_and(|stamp| Some(stamp.turn) == turn)
            && report.review.as_ref().is_some_and(|tag|
                matches!(state.cloud_review_origins.get(&id), Some((issued, None)) if Arc::ptr_eq(tag, issued))))
    else { return info(&label, t!("Cloud action unavailable")); };
    // A paired report remains in history after its installation changes.
    // Its inventory path explains availability; it is never a new action permit.
    let dir = match browse_install_entry(state, local, id) {
        Ok(dir) => dir,
        Err(block) => return info(&label, block.reason()),
    };
    let current = source_current(state, id, &dir, report);
    review_conflict_row(online, busy, id, turn, current, progress, make_action)
}

#[derive(Clone)]
struct AttemptScope {
    owner: Owner,
    view: Option<CloudRuntimeView>,
    connection: Arc<()>,
    root_generation: u64,
}

impl AttemptScope {
    fn same(&self, other: &Self) -> bool {
        let same_view = match (&self.view, &other.view) {
            (Some(a), Some(b)) => a.same_login(b),
            #[cfg(test)]
            (None, None) => true,
            _ => false,
        };
        Arc::ptr_eq(&self.connection, &other.connection)
            && self.root_generation == other.root_generation
            && same_view
            && self.owner == other.owner
    }
}

#[derive(Clone)]
struct CheckAttempt {
    visit: AttemptScope,
    source: client::CloudReportSource,
    pending: CloudPendingKey,
    request: Option<u64>,
    // UI attempt identity also exists for a local refusal with no actor request.
    sequence: u64,
    since: f64,
    // The already-admitted app turn at dispatch, not a clock or a request id.
    prior_turn: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedCheck { New, Retry(u64), Again(u64), Replace(u64) }

#[derive(Clone, Copy)]
struct CheckClick { page: PageWitness, expected: ExpectedCheck }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckProgress {
    Idle,
    Waiting { request: u64, label: &'static str },
    Retry { request: u64, label: &'static str },
    Checked { request: u64 },
    NewCopy { request: u64 },
    Review { request: u64, label: &'static str },
}
impl CheckProgress {
    fn expected(self) -> Option<ExpectedCheck> {
        match self {
            Self::Idle => Some(ExpectedCheck::New),
            Self::Retry { request, .. } => Some(ExpectedCheck::Retry(request)),
            Self::Checked { request } => Some(ExpectedCheck::Again(request)),
            Self::NewCopy { request } => Some(ExpectedCheck::Replace(request)),
            Self::Waiting { .. } | Self::Review { .. } => None,
        }
    }
    fn nonterminal_or_failure_label(self) -> Option<&'static str> {
        match self {
            Self::Waiting { label, .. } | Self::Retry { label, .. } | Self::Review { label, .. } => Some(label),
            Self::NewCopy { .. } => Some(t!("Not yet verified")),
            _ => None,
        }
    }
}

fn unlisted_check_row(pending: &CloudPendingReadout, id: AppId, busy: bool,
    progress: CheckProgress) -> Option<Row> {
    if pending.ready().is_some_and(|(_, apps)| apps.contains(&id)) { return None; }
    let reason = if busy { t!("Syncing…") }
        else if matches!(progress, CheckProgress::Checked { .. }) { t!("Checked; no transfer") }
        else { progress.nonterminal_or_failure_label()? };
    Some(info(&t!("Check pending saves: App {id}", id = id), reason))
}

/// Project only the two scalar history rows from the already-admitted
/// current visit. No new receipt, action, cache or actor request.
fn history_rows(receipts: &Receipts, hold_reason: Option<&'static str>,
    active: &std::collections::BTreeSet<AppId>, current_attempts: &BTreeMap<AppId, (CheckProgress, u64)>,
    wall_now: u64, low_space: impl Fn(AppId, u64) -> Option<&'static str>,
) -> [Row; 2] {
    let known_time = |stamp| crate::builtin::library::Library::cloud_time_is_known(stamp, wall_now);
    let last = if let Some(reason) = hold_reason { reason.to_owned() } else { receipts.last.map(|(id, stamp, result, turn)| {
        // The active count and per-game check rows already show this retry.
        // Keep the previous paired failure visible until a new result settles;
        // only a success or other non-error result can be held by newer activity.
        if result != CloudRunResult::Failed
            && let Some(reason) = history_hold_reason(active.contains(&id), turn, current_attempts.get(&id).copied())
        {
            return format!("{reason} · {}", t!("App {id}", id = id));
        }
        let outcome = match result {
            CloudRunResult::Checked => t!("Checked; no transfer"),
            CloudRunResult::Transferred => t!("Files transferred"),
            CloudRunResult::Conflicts => low_space(id, turn).unwrap_or_else(|| t!("Conflicts found")),
            CloudRunResult::Failed => receipts.last_issue.map(super::super::cloud_conflict::issue_reason)
                .unwrap_or_else(|| t!("Check or sync failed")),
            CloudRunResult::Changed => t!("Files changed; review again"),
        };
        if !known_time(stamp) {
            format!("{outcome} · {}", t!("App {id}", id = id))
        } else {
            t!("{result} · App {id} · {when}", result = outcome, id = id, when = ui::ago(stamp))
        }
    }).unwrap_or_else(|| t!("No result in this session").into()) };
    let transferred = if let Some(reason) = hold_reason { reason.to_owned() } else {
        // No receipt and an existing receipt temporarily withheld by the
        // current app's activity are different readouts. Never expose the
        // old success time while that exact receipt is held.
        match receipts.last_transfer {
            None => t!("No verified transfer in this session").into(),
            Some((id, stamp, turn)) => {
                if let Some(reason) = history_hold_reason(active.contains(&id), turn, current_attempts.get(&id).copied()) {
                    format!("{reason} · {}", t!("App {id}", id = id))
                } else if !known_time(stamp) {
                    t!("App {id}", id = id)
                } else {
                    t!("App {id} · {when}", id = id, when = ui::ago(stamp))
                }
            }
        }
    };
    [info(t!("Last cloud operation"), last), info(t!("Last successful file transfer"), transferred)]
}

fn history_hold_reason(busy: bool, receipt_turn: u64, attempt: Option<(CheckProgress, u64)>) -> Option<&'static str> {
    if busy { return Some(t!("Syncing…")); }
    let (progress, prior_turn) = attempt?;
    // The local check can lose its exact report when a new same-app turn
    // settles. Its old Waiting/Retry copy must not hide the newer paired
    // result in these app-level rows. The separate check row/action still
    // requires its own request proof; this neither clears nor retries it.
    if receipt_turn > prior_turn { return None; }
    progress.nonterminal_or_failure_label()
}

fn observed_app_turn(state: &State, id: AppId) -> u64 {
    state.cloud_pending_readout_stamp(id).or_else(|| state.cloud_readout_stamp(id))
        .map_or(0, |stamp| stamp.turn)
}

fn changed_copy_progress(request: u64, previous: CheckProgress) -> CheckProgress {
    if matches!(previous, CheckProgress::Waiting { .. }) { previous }
    else { CheckProgress::NewCopy { request } }
}

fn project_copy_progress(source: &client::CloudReportSource, installed: Option<&std::path::Path>,
    request: u64, progress: CheckProgress) -> CheckProgress {
    match installed {
        Some(dir) if source.install_dir() == dir && source.still_current() => progress,
        Some(_) => changed_copy_progress(request, progress),
        None => CheckProgress::Review { request, label: t!("Not yet verified") },
    }
}

fn review_source_current(state: &State, id: AppId, dir: &std::path::Path, report: &model::CloudReport) -> bool {
    match state.cloud_source_for_manual_review(id, dir, report) {
        Some((source, _)) => source.still_current(),
        None => !client::STANDALONE_ARM,
    }
}

// This is a point-in-time restore measurement, not a transfer, quota, or
// permission result. The limiting volume can hold staged files or rollback
// copies, so do not attribute it to the drive of the current installation.
fn low_space_label(report: &model::CloudReport) -> Option<&'static str> {
    (!report.conflicts.is_empty() && report.errors.is_empty() && !report.review_changed
        && report.downloaded == 0 && report.uploaded == 0
        && report.restore_space().is_some_and(model::RestoreSpace::insufficient))
        .then(|| t!("Not enough disk space"))
}

fn current_low_space(state: &State, id: AppId, turn: u64) -> Option<&'static str> {
    let stamp = state.cloud_readout_stamp(id)?;
    if stamp.turn != turn { return None; }
    low_space_label(state.cloud.get(&id).filter(|report| report.app_id == id)?)
}

fn current_low_space_for_copy(
    state: &State,
    local: Option<&local::LocalState>,
    id: AppId,
    turn: u64,
    progress: Option<CheckProgress>,
) -> Option<&'static str> {
    // A late low-space reply from a replaced or moved copy cannot claim the
    // current volume lacks space; degrade to the generic conflict notice.
    if matches!(progress, Some(CheckProgress::NewCopy { .. })) {
        return None;
    }
    let label = current_low_space(state, id, turn)?;
    let dir = crate::offline_ui::cloud_review_install(state, local?, id)?;
    state.cloud.get(&id)
        .filter(|report| review_source_current(state, id, &dir, report))
        .map(|_| label)
}

fn review_conflict_row(
    online: bool,
    busy: bool,
    id: AppId,
    turn: Option<u64>,
    has_unique_install: bool,
    progress: Option<CheckProgress>,
    make_action: impl FnOnce(u64) -> Act,
) -> Row {
    let label = t!("Review conflicts: App {id}", id = id);
    if matches!(progress, Some(CheckProgress::NewCopy { .. })) {
        return info(&label, t!("Not yet verified"));
    }
    if !has_unique_install {
        return info(&label, t!("Cloud action unavailable"));
    }
    match turn {
        Some(turn) => game_row(online, busy, id, GameAction::Review(turn), || make_action(turn)),
        None => info(&label, t!("Cloud action unavailable")),
    }
}

fn check_progress(request: u64, since: f64, now: f64, rejected: bool,
    report: Option<&model::CloudReport>) -> CheckProgress {
    if rejected {
        return CheckProgress::Retry { request, label: t!("Cloud action unavailable") };
    }
    let Some(report) = report else {
        return CheckProgress::Waiting { request, label: waiting_check_label(now, since) };
    };
    if !report.errors.is_empty() {
        // This report belongs to the exact check. Preserve a typed outcome
        // without making it a transfer, or changing whether Retry is offered.
        let label = match CloudIssue::from_report(report) {
            Some(issue @ (CloudIssue::Interrupted | CloudIssue::PermissionChanged |
                CloudIssue::SessionChanged | CloudIssue::Cancelled | CloudIssue::Timeout)) =>
                super::super::cloud_conflict::issue_reason(issue),
            _ => t!("Check or sync failed"),
        };
        CheckProgress::Retry { request, label }
    } else if report.review_changed {
        CheckProgress::Review { request, label: t!("Files changed; review again") }
    } else if report.downloaded != 0 || report.uploaded != 0 {
        // A read-only check must not claim a transfer or retry a different job.
        CheckProgress::Review { request, label: t!("Not yet verified") }
    } else if !report.conflicts.is_empty() {
        CheckProgress::Review { request, label: low_space_label(report)
            .unwrap_or_else(|| t!("Conflicts found")) }
    } else {
        CheckProgress::Checked { request }
    }
}

impl CheckAttempt {
    fn progress(&self, state: &State, now: f64) -> CheckProgress {
        let Some(request) = self.request else {
            return check_progress(self.sequence, self.since, now, true, None);
        };
        // A different request (even for the same app) or a report already
        // admitted before this click cannot settle this attempt.
        let report = state.cloud_readout_stamp(self.source.app_id())
            .filter(|stamp| stamp.turn > self.prior_turn)
            .and_then(|_| state.cloud_read_for_request(&self.source, request))
            .and_then(|read| state.cloud_report_for(&self.source, read));
        check_progress(self.sequence, self.since, now,
            state.cloud_check_rejected(&self.source, request), report)
    }
}

fn attempt_mark() -> egui::Id { egui::Id::new("settings-cloud-check-attempts") }

fn same_attempt_visit(attempt: &CheckAttempt, visit: &AttemptScope, id: AppId) -> bool {
    attempt.visit.same(visit) && attempt.source.app_id() == id
}

fn same_pending_connection(old: CloudPendingKey, current: CloudPendingKey) -> bool {
    // A paired refresh advances read on the same connection. That does not
    // retire an in-flight check, but a new connection or login does.
    old.owner == current.owner && old.login_epoch == current.login_epoch
        && old.connection == current.connection
}

fn attempts_for(ctx: &egui::Context, visit: &AttemptScope,
    pending: Option<CloudPendingKey>) -> BTreeMap<AppId, CheckAttempt> {
    ctx.data_mut(|data| {
        let mut attempts = data.get_temp::<BTreeMap<AppId, CheckAttempt>>(attempt_mark()).unwrap_or_default();
        attempts.retain(|id, attempt| same_attempt_visit(attempt, visit, *id)
            && pending.is_none_or(|current| same_pending_connection(attempt.pending, current)));
        data.insert_temp(attempt_mark(), attempts.clone());
        attempts
    })
}

fn record_attempt(ctx: &egui::Context, visit: &AttemptScope, id: AppId, attempt: CheckAttempt) {
    let mut attempts = attempts_for(ctx, visit, Some(attempt.pending));
    attempts.insert(id, attempt);
    ctx.data_mut(|data| data.insert_temp(attempt_mark(), attempts));
}

fn next_check_sequence(ctx: &egui::Context) -> Option<u64> {
    ctx.data_mut(|data| {
        let key=egui::Id::new("settings-cloud-check-sequence");
        let next=data.get_temp::<u64>(key).unwrap_or(0).checked_add(1)?;
        data.insert_temp(key,next);
        Some(next)
    })
}

pub(in crate::bigpicture) fn is_presented_check_key(key: &str) -> bool {
    key.starts_with("cloud-presented-check-")
}

fn check_row(key: CloudPendingKey, id: AppId, page: PageWitness, progress: CheckProgress,
    make: impl FnOnce(ExpectedCheck) -> Act) -> Row {
    let label = t!("Check pending saves: App {id}", id = id);
    let Some(expected) = progress.expected() else {
        return info(&label, progress.nonterminal_or_failure_label().unwrap_or(t!("Not yet verified")));
    };
    let caption = match progress {
        CheckProgress::Retry { label: reason, .. } => format!("{} · {label} · {reason}", t!("Retry")),
        CheckProgress::Checked { .. } => format!("{label} · {}", t!("Checked; no transfer")),
        CheckProgress::NewCopy { .. } => format!("{label} · {}", t!("Not yet verified")),
        _ => label,
    };
    let token = format!("cloud-presented-check-{id}-{}-{}-{}-{}-{}-{expected:?}",
        key.owner, key.login_epoch, key.connection, key.read, page.sequence);
    action_row(&token, ui::icons::REFRESH, &caption, make(expected))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorCheck { Waiting, Rejected, Finished }

#[cfg(test)]
fn prior_check(rejected: bool, finished: bool) -> PriorCheck {
    if rejected { PriorCheck::Rejected }
    else if finished { PriorCheck::Finished }
    else { PriorCheck::Waiting }
}

fn waiting_check_label(now: f64, since: f64) -> &'static str {
    if now.is_finite() && since.is_finite() && now >= since && now - since < 30.0 {
        t!("Waiting for confirmation")
    } else {
        // A silent queue is not an authorization to submit another check.
        t!("Not confirmed")
    }
}

fn check_exact_copy_with(
    visit: &AttemptScope,
    state: &State,
    now: f64,
    ctx: &egui::Context,
    id: model::AppId,
    dir: &std::path::Path,
    key: CloudPendingKey,
    shown: CheckClick,
    capture: impl FnOnce(&std::path::Path) -> Option<client::CloudReportSource>,
    dispatch: impl FnOnce(client::CloudReportSource) -> Option<u64>,
) -> &'static str {
    let unavailable_msg = || t!("Cloud action unavailable. Check the account, connection and installed copy.");
    if !crate::offline_ui::owns_pending_save(state, key, id) { return unavailable_msg(); }
    let previous = attempts_for(ctx, visit, Some(key)).remove(&id);
    let progress = previous.as_ref().map(|attempt| attempt.progress(state, now))
        .unwrap_or(CheckProgress::Idle);
    let offered = previous.as_ref()
        .filter(|attempt| attempt.source.install_dir() != dir || !attempt.source.still_current())
        .map_or(progress, |attempt| changed_copy_progress(attempt.sequence, progress));
    // Reject old/duplicate callbacks before even capturing the directory.
    if offered.expected() != Some(shown.expected) {
        ctx.request_repaint();
        return unavailable_msg();
    }
    let Some(source) = capture(dir).filter(client::CloudReportSource::still_current) else {
        return unavailable_msg();
    };
    let progress = if let Some(attempt) = previous.as_ref().filter(|attempt| attempt.source != source) {
        if matches!(progress, CheckProgress::Waiting { .. }) {
            // Unknown old request must not be duplicated even across a copy change.
            return unavailable_msg();
        }
        if attempt.source.install_dir() == source.install_dir()
            && shown.expected != ExpectedCheck::Replace(attempt.sequence)
        {
            // Same name/path, but filesystem birth changed since the old
            // presentation. Record a local refusal against the new exact copy;
            // require a newly painted retry, never forward this old edge.
            let Some(sequence) = next_check_sequence(ctx) else { return unavailable_msg(); };
            record_attempt(ctx, visit, id, CheckAttempt { visit: visit.clone(), source, pending: key,
                request: None, sequence, since: now, prior_turn: observed_app_turn(state, id) });
            ctx.request_repaint();
            return unavailable_msg();
        }
        changed_copy_progress(attempt.sequence, progress)
    } else { progress };
    if progress.expected() != Some(shown.expected) {
        // Duplicate/late callback and unknown queue state never admit retry.
        ctx.request_repaint();
        return unavailable_msg();
    }
    let Some(sequence) = next_check_sequence(ctx) else { return unavailable_msg(); };
    let prior_turn = observed_app_turn(state, id);
    let request = dispatch(source.clone());
    record_attempt(ctx, visit, id, CheckAttempt { visit: visit.clone(), source, pending: key,
        request, sequence, since: now, prior_turn });
    ctx.request_repaint();
    if request.is_some() {
        t!("Waiting for confirmation")
    } else {
        unavailable_msg()
    }
}

fn check_exact_copy(visit: &Visit, f: &mut Frame<'_>, ctx: &egui::Context,
    id: model::AppId, dir: &std::path::Path, key: CloudPendingKey, shown: CheckClick) {
    let scope = visit.attempt_scope();
    let owner = f.app.state.steam_id;
    let epoch = f.app.state.launch_epoch;
    let toast = check_exact_copy_with(
        &scope,
        &f.app.state,
        f.now,
        ctx,
        id,
        dir,
        key,
        shown,
        |dir| client::CloudReportSource::capture(owner, epoch, id, dir),
        |source| f.app.client.try_check_cloud_copy(source),
    );
    f.actions.push(extensions::Action::Toast(toast.into()));
}

fn game_action(visit: &Visit, id: AppId, action: GameAction, check: Option<CheckClick>) -> Act {
    let visit = visit.clone();
    act(move |bp, f, ctx| {
        if !cloud_page_current(bp, f, ctx) || !current(&visit, f) || bp.in_game() { unavailable(f); return; }
        if matches!(action, GameAction::Check(_)) && !check.is_some_and(|shown| shown.page.current(bp, f, ctx)) {
            unavailable(f); return;
        }
        // Browse delegates to the existing per-game UI. It never means "restore"
        // or "sync now"; changes still use the existing game's explicit controls.
        if let GameAction::Browse = action {
            match browse_install_entry(&f.app.state, Some(&f.app.local), id) {
                Ok(_) => {
                    // Library's props:ID route opens General > Steam Cloud, where
                    // the native file list and verified per-game rollback UI live.
                    bp.embedded = None; // A previously closed properties window must reopen.
                    bp.open(Page::Embedded("library".into(), Some(format!("props:{id}"))), f.now);
                }
                Err(block) => {
                    f.actions.push(extensions::Action::Toast(block.reason().into()));
                    ctx.request_repaint();
                }
            }
            return
        }
        let Some(dir) = crate::offline_ui::cloud_review_install(&f.app.state, &f.app.local, id)
            else { unavailable(f); return };
        // The actor may have disconnected since the row was painted. Local
        // backup browsing above does not require an online transfer permit.
        if !visit.view.snapshot().is_some_and(|s| s.owner == visit.owner.id && s.online && !s.active.contains(&id))
            || !crate::offline_ui::cloud_live(&f.app.state) || f.app.state.restoring.is_some()
            || f.app.state.launching == Some(id) || f.app.state.playing == Some(id)
            || f.app.state.cloud_syncing.contains(&id)
            || !permits_action_library(f, id)
        { unavailable(f); return }
        match action {
            GameAction::Check(key) => {
                let Some(shown) = check else { unavailable(f); return; };
                check_exact_copy(&visit, f, ctx, id, &dir, key, shown)
            },
            GameAction::Review(turn) => {
                if !f.app.state.cloud_readout_stamp(id).is_some_and(|stamp| stamp.turn == turn) {
                    unavailable(f);
                    return;
                }
                // An ordinary failed launch Cloud operation is not a held save
                // decision. Do not turn it into a manual conflict transaction.
                let failed_launch = f.app.state.launch_scope.is_some_and(|scope| scope.app_id == id)
                    && matches!(f.app.state.launch_outcome, Some(client::LaunchOutcome::CloudFailed(_)));
                if failed_launch { unavailable(f); return; }
                let Some(r) = f.app.state.cloud.get(&id).filter(|r| r.app_id == id && r.errors.is_empty()
                    && r.review.is_some() && !r.conflicts.is_empty()).cloned() else { unavailable(f); return };
                if super::super::cloud_conflict::verified_origin(&f.app.state, &r) != Some(None) {
                    unavailable(f); return;
                }
                if !review_source_current(&f.app.state, id, &dir, &r) {
                    unavailable(f); return;
                }
                // Settings has no Properties copy selection. The native modal
                // attaches this verified source without inventing a visit.
                let drive = super::super::cloud_conflict::DriveLocation::for_install(f.app, &dir);
                bp.cloud_conflict.open_manual(f.app.state.steam_id, id, dir, r, drive, ctx.cumulative_frame_nr());
                ctx.request_repaint();
            }
            GameAction::Browse => {},
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_buttons_exist_only_for_the_current_finished_read() {
        let key = CloudPendingKey { owner: 7, login_epoch: 2, connection: 3, read: 4 };
        let ready = CloudPendingReadout::Ready { key, apps: [41, 73].into_iter().collect() };
        for status in [
            CloudPendingReadout::Unauthenticated,
            CloudPendingReadout::Loading,
            CloudPendingReadout::Failed,
            CloudPendingReadout::Stale,
            CloudPendingReadout::Ready { key, apps: Default::default() },
        ] {
            let (count, buttons) = pending_readout(CloudConnection::Online, &status, &Default::default(), |_, _| panic!("not a confirmed pending app"));
            assert_eq!(count.is_none(), matches!(status, CloudPendingReadout::Unauthenticated));
            assert!(buttons.is_empty());
        }
        let (_, offline) = pending_readout(CloudConnection::Offline, &ready, &Default::default(), |_, _| panic!("offline never builds a button"));
        assert!(offline.is_empty());
        let mut built = Vec::new();
        let (_, buttons) = pending_readout(CloudConnection::Online, &ready, &Default::default(), |read, id| {
            built.push((read, id));
            act(|_, _, _| {})
        });
        assert_eq!(built, [(key, 41), (key, 73)]);
        assert_eq!(buttons.len(), 2);
    }

    fn online_state(owner: SteamId, epoch: u64) -> State {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(client::Link::Online));
        state
    }

    fn apply(page: &mut Receipts, state: &mut State, event: Event) {
        state.apply(&event);
        page.observe(state, &event);
    }

    #[test]
    fn m52f_empty_library_after_account_switch_is_not_a_completed_read() {
        use client::cloud::{CloudPendingPublication as Publication, CloudPendingPublicationState as P};
        use std::collections::BTreeSet;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let old_key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
                let new_key = CloudPendingKey { owner: 8, login_epoch: 9, connection: 5, read: 1 };
                let ready = |key, pending: BTreeSet<AppId>, owned: BTreeSet<AppId>| {
                    Event::CloudPendingPaired(Publication { key, state: P::Ready { pending, owned } })
                };
                let loading = |key| Event::CloudPendingPaired(Publication { key, state: P::Loading });
                let report = |app_id, finished, uploaded, errors| Event::CloudReport {
                    held_launch: None,
                    report: model::CloudReport { app_id, finished, uploaded, errors, ..Default::default() },
                };
                let mut state = online_state(7, 8);
                let mut page = Receipts::default();
                let mut transport = TransportObservation::new(true);
                let mut connection = Arc::new(());
                let old_token = connection.clone();
                let begin = |app_id| Event::CloudSyncing { app_id };
                apply(&mut page, &mut state, loading(old_key));
                apply(&mut page, &mut state, ready(old_key, BTreeSet::from([41]), BTreeSet::from([41])));
                apply(&mut page, &mut state, begin(41));
                apply(&mut page, &mut state, report(41, 100, 2, vec![]));
                assert_eq!(page.last_transfer.map(|(id, _, _)| id), Some(41));
                let values = |p: &Receipts, hold| {
                    let [last, transfer] = history_rows(p, hold, &BTreeSet::new(), &BTreeMap::new(), 200, |_, _| None);
                    let Row::Info { label: operation, value: last } = last else { panic!("readout action") };
                    let Row::Info { label: history, value: transfer } = transfer else { panic!("history action") };
                    assert_eq!(operation, t!("Last cloud operation"));
                    assert_eq!(history, t!("Last successful file transfer"));
                    (last, transfer)
                };
                let pending_value = |visibility: CloudConnection, p: &Receipts| {
                    let (row, buttons) = pending_readout(visibility, &p.pending, &BTreeSet::new(),
                        |_, _| panic!("an absent/failed/empty membership cannot create an action"));
                    assert!(buttons.is_empty());
                    let Some(Row::Info { label, value }) = row else { panic!("missing pending state") };
                    assert_eq!(label, t!("Pending offline saves (games)"));
                    value
                };
                assert!(values(&page, None).0.contains(t!("Files transferred")));

                // Transport loses authority before the UI link catches up.
                // An old result cannot republish old-account success on recovery.
                transport.observe(Link::Online, false, &mut connection, &mut page);
                assert!(!Arc::ptr_eq(&old_token, &connection));
                let late = report(41, 101, 4, vec![]);
                state.apply(&late);
                page.observe_current(&state, &late, transport);
                transport.observe(Link::Online, true, &mut connection, &mut page);
                assert!(!transport.current_actor_online());
                let (shown, retired) = page.clone().for_display(Link::Online, transport.current_actor_online());
                assert_eq!(shown, CloudConnection::Unverified);
                assert_eq!(pending_value(shown, &retired), t!("Not yet verified"));
                assert_eq!(values(&retired, shown.hold_reason()),
                    (t!("Not yet verified").into(), t!("Not yet verified").into()));

                let previous_owner = Owner::current(&state).unwrap();
                let mut boundary = LoginBoundary::default();
                state.apply(&Event::Link(Link::Offline));
                let logged_in = Event::LoggedIn { steam_id: 8, account: "synthetic-empty".into() };
                state.apply(&logged_in);
                assert!(!boundary.accept(&state, &logged_in));
                let online = Event::Link(Link::Online);
                state.apply(&online);
                assert!(!boundary.accept(&state, &online));
                let late_epoch = Event::LaunchEpoch { owner: 7, epoch: 10 };
                state.apply(&late_epoch);
                assert!(!boundary.accept(&state, &late_epoch));
                let epoch = Event::LaunchEpoch { owner: 8, epoch: 9 };
                state.apply(&epoch);
                assert!(boundary.accept(&state, &epoch));
                let owner = Owner::current(&state).unwrap();
                assert!(!keeps_connection((previous_owner, true), (owner, true), false, false));
                state.apps = Some(Default::default()); // known empty library, not a queue read
                let mut current = Receipts::default();
                current.observe(&state, &epoch);
                let late_queue = ready(old_key, BTreeSet::from([41]), BTreeSet::from([41]));
                apply(&mut current, &mut state, late_queue);
                assert!(current.pending.ready().is_none());
                assert_ne!(pending_value(CloudConnection::Online, &current), t!("No pending cloud saves"));
                assert_eq!(values(&current, None).1, t!("No verified transfer in this session"));
                assert!(matches!(quota_scope_row(), Row::Info { label, value }
                    if label == t!("Account cloud quota")
                    && value == t!("Steam reports usage and limits per game; no account total is available here.")));

                // An incomplete ownership read is Failed, never an empty set.
                apply(&mut current, &mut state, loading(new_key));
                apply(&mut current, &mut state, ready(new_key, BTreeSet::from([73]), BTreeSet::new()));
                assert_eq!(current.pending, CloudPendingReadout::Failed);
                assert_eq!(pending_value(CloudConnection::Online, &current), t!("Could not check pending cloud saves"));
                assert_eq!(values(&current, None).1, t!("No verified transfer in this session"));

                // Only a newly paired, genuinely complete empty queue may
                // say there are no pending saves. It still is not a transfer.
                let next = CloudPendingKey { read: 2, ..new_key };
                apply(&mut current, &mut state, loading(next));
                apply(&mut current, &mut state, ready(next, BTreeSet::new(), BTreeSet::new()));
                assert_eq!(current.pending.ready().map(|(key, apps)| (key, apps.len())), Some((next, 0)));
                assert_eq!(pending_value(CloudConnection::Online, &current), t!("No pending cloud saves"));
                assert_eq!(values(&current, None).1, t!("No verified transfer in this session"));

                // Later a different game appears. A partial transfer with
                // a real error is an admitted failed read, not success.
                state.apps = Some([(73, model::OwnedApp { app_id: 73, name: "synthetic".into(),
                    cloud: Some(Default::default()), ..Default::default() })].into_iter().collect());
                apply(&mut current, &mut state, begin(73));
                apply(&mut current, &mut state, report(73, 102, 3,
                    vec![("synthetic".into(), CloudIssue::PermissionChanged.interruption_reason().into())]));
                assert_eq!(current.last.map(|(id, _, result, _)| (id, result)), Some((73, CloudRunResult::Failed)));
                assert_eq!(current.last_issue, Some(CloudIssue::PermissionChanged));
                let (last, transfer) = values(&current, None);
                assert!(last.contains(super::super::super::cloud_conflict::issue_reason(CloudIssue::PermissionChanged)));
                assert!(!last.contains(t!("Files transferred")));
                assert_eq!(transfer, t!("No verified transfer in this session"));

                // A checked no-op isn't a successful file transfer, but a
                // genuinely positive fresh result on B's turn is visible.
                apply(&mut current, &mut state, begin(73));
                apply(&mut current, &mut state, report(73, 103, 0, vec![]));
                assert!(values(&current, None).0.contains(t!("Checked; no transfer")));
                assert_eq!(values(&current, None).1, t!("No verified transfer in this session"));
                apply(&mut current, &mut state, begin(73));
                apply(&mut current, &mut state, report(73, 104, 1, vec![]));
                assert_eq!(current.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((73, 104)));
                assert!(values(&current, None).0.contains(t!("Files transferred")));
                let next_nonempty = CloudPendingKey { read: 3, ..new_key };
                apply(&mut current, &mut state, loading(next_nonempty));
                apply(&mut current, &mut state, ready(next_nonempty, BTreeSet::from([73]), BTreeSet::from([73])));
                // A newly proven non-empty queue yields only the new exact
                // ticket. Late old-account Ready can't replace that action.
                apply(&mut current, &mut state, ready(old_key, BTreeSet::from([41]), BTreeSet::from([41])));
                let mut built = Vec::new();
                let (count, rows) = pending_readout(CloudConnection::Online, &current.pending, &BTreeSet::new(),
                    |key, app| { built.push((key, app)); act(|_,_,_| panic!("paint must not dispatch")) });
                assert_eq!(built, [(next_nonempty, 73)]);
                assert!(matches!(count, Some(Row::Info { value, .. }) if value == t!("{n} games pending sync", n = 1)));
                assert!(matches!(&rows[..], [Row::Button { key, .. }] if key == "cloud-check-73-8-9-5-3"));
            });
        }
    }

    #[test]
    fn w53_m43b_quota_scope_survives_unknown_overview_without_account_values() {
        let reconnect = Link::Reconnecting { attempt: 2, retry_in: 1 };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let quota_label = t!("Account cloud quota");
                let quota_scope = t!("Steam reports usage and limits per game; no account total is available here.");
                for (user, epoch) in [(7, 8), (8, 9)] {
                    let mut state = online_state(user, epoch);
                    for link in [Link::Online, Link::Offline, reconnect, Link::Online] {
                        state.apply(&Event::Link(link));
                        OVERVIEW.with_borrow_mut(|slot| *slot = None);
                        let rows = rows_inner(&state, false, true, false, None, None,
                            |_| panic!("unbound scope must not consult the Library"));
                        assert_eq!(rows.iter().filter(|row| matches!(row,
                            Row::Info { label, value } if label == quota_label && value == quota_scope)).count(), 1);
                        assert!(matches!(&rows[3..], [Row::Info { label, value }, Row::Info { .. }]
                            if label == t!("Cloud activity") && value == unbound_activity(&state, false)),
                            "unknown/reconnecting never invents a transfer, pending count or numeric quota");
                    }
                }
                let signed_out = State::default();
                let current = online_state(7, 8);
                for (state, demo) in [(&signed_out, false), (&current, true)] {
                    assert!(!rows_inner(state, demo, true, false, None, None, |_| false).iter()
                        .any(|row| matches!(row, Row::Info { label, .. } if label == quota_label)));
                }
            });
        }
    }

    #[test]
    fn w53_m43n_cloud_retired_exit_keeps_only_live_games_syncing() {
        let mut state = online_state(7, 8);
        let mut page = Receipts::default();
        let begin = |state: &mut State, page: &mut Receipts, app_id, read| {
            let event = Event::CloudSyncing { app_id };
            state.apply(&event);
            page.observe(state, &event);
            state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 8, app_id, read });
        };
        let active = |state: &State, page: &Receipts, actor: &[AppId]| {
            page.active_games(true, actor.iter().copied(), |id| {
                state.cloud_pending_readout_stamp(id).map(|stamp| stamp.turn)
            })
        };
        let retire = |state: &mut State, app_id, read| {
            state.apply(&Event::CloudExitUploadRetired { owner: 7, epoch: 8, app_id, read });
        };
        begin(&mut state, &mut page, 41, 1);
        begin(&mut state, &mut page, 73, 2);
        // 99 is actor-only; 41 and 73 are each counted once despite overlap.
        assert_eq!(active(&state, &page, &[41, 73, 99]), [41, 73, 99].into_iter().collect());
        retire(&mut state, 41, 77);
        assert_eq!(active(&state, &page, &[73, 99]), [41, 73, 99].into_iter().collect());
        retire(&mut state, 41, 1);
        assert_eq!(active(&state, &page, &[73, 99]), [73, 99].into_iter().collect(),
            "the admitted exit retirement must not leave a ghost syncing game");
        // A late retirement from the same game must not unlock its fresh attempt.
        begin(&mut state, &mut page, 41, 3);
        retire(&mut state, 41, 1);
        assert_eq!(active(&state, &page, &[73]), [41, 73].into_iter().collect());
        retire(&mut state, 41, 3);
        retire(&mut state, 73, 2);
        assert!(active(&state, &page, &[]).is_empty());
        assert!(page.last.is_none() && page.last_transfer.is_none(),
            "retirement is not a successful check or transfer");
    }

    #[test]
    fn w52_cloud_actor_busy_before_ui_begin_counts_same_union_as_locked_rows() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let pending = CloudPendingReadout::Ready { key, apps: [41, 73, 99].into_iter().collect() };
        let page = Receipts {
            working: [(41, 1)].into_iter().collect(),
            pending: pending.clone(),
            ..Default::default()
        };
        // 73 is genuinely busy in the current actor, before its observer begin.
        // Coincident actor/UI evidence for 41 is not counted twice.
        let active = page.active_games(true, [41, 73, 73, 0], |id| (id == 41).then_some(1));
        assert_eq!(active, [41, 73].into_iter().collect());
        let mut built = Vec::new();
        let (_, rows) = pending_readout(CloudConnection::Online, &pending, &active, |_, id| {
            built.push(id);
            act(|_, _, _| panic!("rendering is read-only"))
        });
        assert_eq!(built, vec![99]);
        assert_eq!(rows.iter().filter(|row| matches!(row, Row::Info { value, .. } if value == t!("Syncing…"))).count(), 2);
        assert!(page.active_games(false, [41, 73], |_| panic!("offline never verifies turns")).is_empty());
        let (_, offline) = pending_readout(CloudConnection::Offline, &pending, &page.active_games(false, [41,73], |_| None), |_, _| panic!("offline never constructs check"));
        assert!(offline.is_empty());
        assert_eq!(Receipts::default().active_games(true, [73], |_| None).len(), 1);
    }


    #[test]
    fn m55x_cloud_display_multi_app_return_requires_new_quota_and_report() {
        use crate::bigpicture::steam_ui::game_menus::PropertiesCloudReadout as Display;
        use client::cloud::{PropertiesQuota as Q, PropertiesQuotaStatus::{Pending, Ready}};

        let mut state = online_state(7, 20);
        let (a, b) = (42, 43);
        state.apps = Some([a, b].map(|app_id| (app_id, model::OwnedApp {
            app_id, cloud: Some(model::CloudConfig { quota: 999, ..Default::default() }),
            ..Default::default()
        })).into());
        let visit = (8, 91);
        let ctx = egui::Context::default();
        let mut actor = TransportObservation::new(true);
        let mut connection = Arc::new(());
        let mut receipts = Receipts::default();
        let project = |state: &State, actor: TransportObservation, connection: &Arc<()>,
                       receipts: &Receipts, app| {
            Display::from_source(state.link, actor.current_actor_online().then_some(connection),
                receipts.report_turns.get(&app).copied(), false)
        };
        let quota_a = Q { used: Some(17), limit: Some(95) };
        let quota_b = Q { used: Some(0), limit: None };
        receipts.report_turns.insert(a, 81);
        let shown_a = project(&state, actor, &connection, &receipts, a);
        shown_a.refresh_quota(&ctx, &mut state);
        let ticket_a = state.begin_properties_quota(a, visit, false).unwrap();
        state.apply(&Event::PropertiesQuotaResult { ticket: ticket_a.clone(), result: Some(quota_a) });
        assert_eq!(state.properties_quota_status(a, visit), Some(Ready(quota_a)));
        assert!(shown_a.admits_report(Some(81)));

        // Same UI visit and same connection, but not the same game or read.
        let shown_b = project(&state, actor, &connection, &receipts, b);
        shown_b.refresh_quota(&ctx, &mut state);
        let ticket_b = state.begin_properties_quota(b, visit, false).unwrap();
        assert!(!shown_b.admits_report(Some(81)));
        assert!(state.properties_quota_status(a, visit).is_none());
        state.apply(&Event::PropertiesQuotaResult { ticket: ticket_a, result: Some(quota_a) });
        assert_eq!(state.properties_quota_status(b, visit), Some(Pending));
        state.apply(&Event::PropertiesQuotaResult { ticket: ticket_b.clone(), result: Some(quota_b) });
        assert_eq!(state.properties_quota_status(b, visit), Some(Ready(quota_b)));
        assert_eq!(quota_b.available(), None);

        // An actor loss before Link invalidates both app views, even if the
        // actor appears healthy again before the authoritative transition.
        actor.observe(Link::Online, false, &mut connection, &mut receipts);
        let unverified = project(&state, actor, &connection, &receipts, a);
        unverified.refresh_quota(&ctx, &mut state);
        assert_eq!(unverified.hold, Some(t!("Not yet verified")));
        assert!(!unverified.admits_report(Some(81)));
        assert!(state.properties_quota_status(b, visit).is_none());
        actor.observe(Link::Online, true, &mut connection, &mut receipts);
        assert!(!project(&state, actor, &connection, &receipts, a).admits_report(Some(81)));
        state.apply(&Event::PropertiesQuotaResult { ticket: ticket_b, result: Some(quota_b) });
        assert!(state.properties_quota_status(b, visit).is_none());

        state.apply(&Event::Link(Link::Offline));
        let offline = project(&state, actor, &connection, &receipts, a);
        assert_eq!(offline.hold, Some(t!("Cloud files are unavailable offline.")));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 21 });
        actor = TransportObservation::new(true);
        connection = Arc::new(());
        let returned = project(&state, actor, &connection, &receipts, a);
        returned.refresh_quota(&ctx, &mut state);
        assert!(!returned.admits_report(Some(81)));
        let fresh = state.begin_properties_quota(a, visit, false).unwrap();
        assert_eq!(state.properties_quota_status(a, visit), Some(Pending));
        let unknown = Q { used: None, limit: Some(95) };
        state.apply(&Event::PropertiesQuotaResult { ticket: fresh, result: Some(unknown) });
        assert_eq!(state.properties_quota_status(a, visit), Some(Ready(unknown)));
        assert_eq!(unknown.available(), None);
        assert!(state.properties_quota_status(b, visit).is_none());
        receipts.report_turns.insert(a, 82);
        let synced = project(&state, actor, &connection, &receipts, a);
        assert!(synced.admits_report(Some(82)));
        assert!(!synced.admits_report(Some(81)));
        assert!(!project(&state, actor, &connection, &receipts, b).admits_report(Some(82)));
    }

    #[test]
    fn m45s_properties_actor_loss_retires_quota_and_scoped_report_together() {
        // Native discovery is process-global. Run this exact test in a
        // private child on ARM so neither a concurrent test's scan nor the
        // user's configured libraries can supply the source identity.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            const CHILD: &str = "AURORA_M47G_CLOUD_RETURN_FIXTURE_CHILD";
            let module = module_path!().split_once("::").unwrap().1;
            let exact = format!("{module}::m45s_properties_actor_loss_retires_quota_and_scoped_report_together");
            if std::env::var_os(CHILD).as_deref() != Some(std::ffi::OsStr::new(&exact)) {
                let home = tempfile::tempdir().unwrap();
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command.args(["--exact", &exact, "--nocapture"]).env(CHILD, &exact)
                    .current_dir(home.path());
                for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT",
                    "TMPDIR", "TEMP", "TMP"] {
                    command.env(key, home.path());
                }
                let output = command.output().unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success() && stdout.contains("M47G_CLOUD_RETURN_FIXTURE_OK"),
                    "isolated cloud return fixture did not finish: {stdout}\n{}", String::from_utf8_lossy(&output.stderr));
                return;
            }
        }
        use crate::bigpicture::steam_ui::game_menus::PropertiesCloudReadout as Display;
        use client::cloud::{PropertiesQuota as Q, PropertiesQuotaStatus::Ready};
        let mut state = online_state(7, 20);
        let app = 42;
        let game = || model::OwnedApp { app_id: app, cloud: Some(model::CloudConfig {
            quota: 999, ..Default::default()
        }), ..Default::default() };
        state.apps = Some([(app, game())].into());
        let visit = (8, 91);
        let ctx = egui::Context::default();
        let mut actor = TransportObservation::new(true);
        let mut connection = Arc::new(());
        let mut receipts = Receipts::default();
        let projection = |state: &State, transport: TransportObservation, c: &Arc<()>, r: &Receipts| {
            Display::from_source(state.link, transport.current_actor_online().then_some(c),
                r.report_turns.get(&app).copied(), false)
        };
        let fixture=tempfile::tempdir().unwrap();
        let copy=fixture.path().join("steamapps/common/synthetic-copy-A");
        std::fs::create_dir_all(&copy).unwrap();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // A folder named like an install must be rejected until native
            // discovery has attested this exact synthetic library. The ACF
            // supplies actual app/folder identity for the production checks.
            assert!(local::odin_storage::scanned_library(fixture.path()).is_err(),
                "exact-test child starts without this library's discovery receipt");
            assert!(client::CloudReportSource::capture(state.steam_id, state.launch_epoch, app, &copy).is_none(),
                "an undiscovered directory is not an authorized source");
            std::fs::write(fixture.path().join("steamapps").join(format!("appmanifest_{app}.acf")),
                format!(r#""AppState" {{ "appid" "{app}" "name" "Synthetic cloud title" "installdir" "synthetic-copy-A" "StateFlags" "4" "SizeOnDisk" "1" }}"#)).unwrap();
            let scanned = local::load(Some(fixture.path().to_owned())).expect("scan only the isolated synthetic library");
            assert_eq!(scanned.libraries, vec![fixture.path().to_owned()]);
            assert!(scanned.accounts.is_empty());
            assert!(scanned.incomplete_scans.is_empty());
            assert_eq!(scanned.installations.len(), 1);
            assert!(scanned.installations.iter().any(|game|
                game.app_id == app && game.library == fixture.path() && game.install_dir == copy));
            assert!(local::odin_storage::scanned_library(fixture.path()).is_ok(),
                "real discovery receipt is required for source capture");
        }
        let apply_report = |state: &mut State, receipts: &mut Receipts, transport: TransportObservation, when| {
            let source = client::CloudReportSource::capture(state.steam_id, state.launch_epoch, app,&copy).unwrap();
            assert!(source.still_current(), "captured source must identify the same synthetic installed copy");
            let report=model::CloudReport { app_id: app, finished: when, up_to_date: 1, ..Default::default() };
            for event in [Event::CloudSyncing { app_id: app },
                Event::CloudQuotaReadStarted { owner: state.steam_id, epoch: state.launch_epoch, app_id: app, read: when },
                Event::CloudReport { report:report.clone(), held_launch:None },
                Event::CloudQuotaReadFinished { owner: state.steam_id, epoch: state.launch_epoch, app_id: app, read: when, limit: None },
                Event::CloudSourceRead { source:source.clone(), read:when, request:None, report }] {
                state.apply(&event); receipts.observe_current(state, &event, transport);
            }
            assert_eq!(state.cloud_report_for(&source,when).map(|r|r.finished),Some(when));
        };
        let size = Q { used: Some(17), limit: Some(95) };
        let first = projection(&state, actor, &connection, &receipts);
        first.refresh_quota(&ctx,&mut state);
        let ticket = state.begin_properties_quota(app,visit,false).unwrap();
        state.apply(&Event::PropertiesQuotaResult {ticket:ticket.clone(),result:Some(size)});
        apply_report(&mut state,&mut receipts,actor,81);
        let turn=state.cloud_readout_stamp(app).unwrap().turn;
        assert!(projection(&state,actor,&connection,&receipts).admits_report(Some(turn)));
        assert_eq!(state.properties_quota_status(app,visit),Some(Ready(size)));
        actor.observe(Link::Online,false,&mut connection,&mut receipts);
        for (link,online,label) in [
            (Link::Online,false,t!("Not yet verified")),
            (Link::Online,true,t!("Not yet verified")),
            (Link::Reconnecting {attempt:1,retry_in:1},true,t!("Reconnecting…")),
            (Link::Offline,false,t!("Cloud files are unavailable offline.")),
        ] {
            if state.link != link { state.apply(&Event::Link(link)); }
            actor.observe(link,online,&mut connection,&mut receipts);
            let display=projection(&state,actor,&connection,&receipts);
            display.refresh_quota(&ctx,&mut state);
            assert_eq!(display.hold,Some(label));
            assert!(!display.admits_report(Some(turn)));
            state.apply(&Event::PropertiesQuotaResult {ticket:ticket.clone(),result:Some(size)});
            assert!(state.properties_quota_status(app,visit).is_none());
            let (why,rows)=receipts.clone().for_display(link,actor.current_actor_online());
            assert!(rows.active_games(why==CloudConnection::Online,[app],|_|Some(turn)).is_empty());
        }
        state.apply(&Event::Link(Link::Online)); state.apply(&Event::LaunchEpoch{owner:7,epoch:21});
        actor=TransportObservation::new(true); connection=Arc::new(());
        let new=projection(&state,actor,&connection,&receipts);
        new.refresh_quota(&ctx,&mut state); assert!(!new.admits_report(Some(turn)));
        let zero=Q{used:Some(0),limit:Some(0)};
        let fresh=state.begin_properties_quota(app,visit,false).unwrap();
        state.apply(&Event::PropertiesQuotaResult {ticket:fresh.clone(), result:Some(zero)});
        apply_report(&mut state,&mut receipts,actor,82);
        assert_eq!(state.properties_quota_status(app,visit),Some(Ready(zero)));
        assert!(projection(&state,actor,&connection,&receipts).admits_report(state.cloud_readout_stamp(app).map(|s|s.turn)));
        state.apply(&Event::LoggedIn{steam_id:8,account:"fixture-B".into()});
        state.apply(&Event::LaunchEpoch{owner:8,epoch:22}); state.apply(&Event::PropertiesQuotaResult {ticket:fresh.clone(),result:Some(zero)});
        assert!(state.properties_quota_status(app,visit).is_none());
        assert!(!Display::current(&state,app).admits_report(Some(turn)));

        // Reuse the visible app/visit identifiers after the account changes.
        // The new pending read and a zero-used/unknown-limit result must never
        // inherit account A's verified zero limit.
        state.apply(&Event::Link(Link::Online));
        state.apps = Some([(app, game())].into());
        let account_b = Arc::new(());
        let display = Display::from_source(state.link, Some(&account_b), None, false);
        display.refresh_quota(&ctx, &mut state);
        let ticket_b = state.begin_properties_quota(app, visit, false).unwrap();
        state.apply(&Event::PropertiesQuotaResult { ticket: fresh, result: Some(zero) });
        assert_eq!(state.properties_quota_status(app, visit), Some(client::cloud::PropertiesQuotaStatus::Pending));
        let unknown_limit = Q { used: Some(0), limit: None };
        state.apply(&Event::PropertiesQuotaResult { ticket: ticket_b, result: Some(unknown_limit) });
        assert_eq!(state.properties_quota_status(app, visit), Some(Ready(unknown_limit)));
        assert_eq!(unknown_limit.available(), None);
        assert_eq!(zero.available(), Some(0));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        println!("M47G_CLOUD_RETURN_FIXTURE_OK");
    }

    #[test]
    fn w51_cloud_disconnect_before_link_hides_old_receipts_and_pending_buttons() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let page = Receipts {
            pending: CloudPendingReadout::Ready { key, apps: [41].into_iter().collect() },
            working: [(42, 1)].into_iter().collect(),
            conflicts: [(43, Some(2))].into_iter().collect(),
            last: Some((44, 100, CloudRunResult::Failed, 1)),
            last_issue: Some(CloudIssue::PermissionChanged),
            last_transfer: Some((45, 90, 1)),
            pending_retry: None,
            report_turns: BTreeMap::new(),
        };
        let reconnect = Link::Reconnecting { attempt: 1, retry_in: 3 };
        for (ui, actor, expected) in [
            (Link::Online, false, CloudConnection::Unverified),
            (Link::Offline, true, CloudConnection::Offline),
            (Link::Offline, false, CloudConnection::Offline),
            (reconnect, true, CloudConnection::Reconnecting),
            (reconnect, false, CloudConnection::Reconnecting),
        ] {
            let (connection, projected) = page.clone().for_display(ui, actor);
            assert_eq!(connection, expected);
            assert!(projected.working.is_empty() && projected.conflicts.is_empty());
            assert!(projected.last.is_none() && projected.last_transfer.is_none() && projected.last_issue.is_none());
            assert_eq!(projected.pending, CloudPendingReadout::Stale);
            let (status, rows) = pending_readout(connection, &projected.pending, &Default::default(), |_, _| panic!("offline"));
            let label = match expected {
                CloudConnection::Reconnecting => t!("Reconnecting…"),
                CloudConnection::Unverified => t!("Not yet verified"),
                CloudConnection::Offline => t!("Pending saves not current. Reconnect to check."),
                CloudConnection::Online => unreachable!(),
            };
            assert!(matches!(status, Some(Row::Info { value, .. }) if value == label) && rows.is_empty());
        }
        let (connection, current) = page.for_display(Link::Online, true);
        assert_eq!(connection, CloudConnection::Online);
        assert_eq!(current.pending.ready().unwrap().0, key);
        assert_eq!(current.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((45, 90)));
    }

    #[test]
    fn w52_cloud_network_detail_actor_loss_retires_same_page_before_ui_link() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 };
        let mut receipts = Receipts {
            pending: CloudPendingReadout::Ready { key, apps: [41].into_iter().collect() },
            working: [(42, 1)].into_iter().collect(),
            conflicts: [(43, Some(2))].into_iter().collect(),
            last: Some((44, 100, CloudRunResult::Failed, 1)),
            last_issue: Some(CloudIssue::PermissionChanged),
            last_transfer: Some((45, 90, 1)),
            pending_retry: None,
            report_turns: BTreeMap::new(),
        };
        let mut transport = TransportObservation::new(true);
        let mut connection = Arc::new(());
        let old_button = connection.clone();
        transport.observe(Link::Online, false, &mut connection, &mut receipts);
        assert!(!Arc::ptr_eq(&old_button, &connection));
        assert!(receipts.working.is_empty() && receipts.conflicts.is_empty());
        assert!(receipts.last.is_none() && receipts.last_issue.is_none() && receipts.last_transfer.is_none());
        assert_eq!(receipts.pending, CloudPendingReadout::Stale);
        let lost = connection.clone();
        // The actor becoming online ahead of the UI boundary must not make
        // the previous failure/count/button reappear.
        transport.observe(Link::Online, true, &mut connection, &mut receipts);
        assert!(!Arc::ptr_eq(&lost, &connection));
        assert!(!transport.current_actor_online());
        let (connection_label, display) = receipts.clone().for_display(Link::Online, transport.current_actor_online());
        assert_eq!(connection_label, CloudConnection::Unverified);
        let (count, rows) = pending_readout(connection_label, &display.pending,
            &Default::default(), |_,_| panic!("retired source cannot build an action"));
        assert!(matches!(count, Some(Row::Info { value, .. }) if value == t!("Not yet verified")));
        assert!(rows.is_empty());

        // Real UI connection/epoch replacement creates a fresh witness, not
        // re-entry or a second request. Only State's admitted paired event
        // can publish the next button.
        let mut state = online_state(7, 8);
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        let new_key = CloudPendingKey { owner: 7, login_epoch: 9, connection: 5, read: 1 };
        let restored = TransportObservation::new(true);
        assert!(restored.current_actor_online());
        let mut current = Receipts::default();
        use client::cloud::{CloudPendingPublication, CloudPendingPublicationState as P};
        apply(&mut current, &mut state, Event::CloudPendingPaired(CloudPendingPublication { key, state: P::Ready {
            pending: [41].into_iter().collect(), owned: [41].into_iter().collect(),
        } }));
        assert!(current.pending.ready().is_none());
        apply(&mut current, &mut state, Event::CloudPendingPaired(CloudPendingPublication { key: new_key, state: P::Loading }));
        apply(&mut current, &mut state, Event::CloudPendingPaired(CloudPendingPublication { key: new_key, state: P::Ready {
            pending: [73].into_iter().collect(), owned: [73].into_iter().collect(),
        } }));
        let (_, rows) = pending_readout(CloudConnection::Online, &current.pending, &Default::default(), |read, id| {
            assert_eq!((read,id),(new_key,73));
            act(|_,_,_| {})
        });
        assert_eq!(rows.len(), 1);
        assert_eq!(current.pending.ready().unwrap().0,new_key);
    }

    // The actual Settings row renderer, with the protected transport replaced only
    // at its side-effect boundary by a counter. A preview subprocess owns all
    // storage and never authenticates, launches a game or reads a user's games.
    #[test]
    fn w53_cloud_readout_paint_action_gate_and_actor_loss() {
        use crate::bigpicture::{BigPicture, settings::{CLOUD_READOUT, SettingsPageLayout,
            SettingsRowPass, dropdowns::W21BodyInput}};
        use client::cloud::{CloudPendingPublication as Publication, CloudPendingPublicationState as P};
        use egui::{Id, Rect, pos2, vec2};
        use std::{cell::Cell, rc::Rc};
        const CHILD: &str = "AURORA_M33J_CLOUD_GATE_FIXTURE";
        const DONE: &str = "m33j-cloud-gate-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().unwrap(), "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("RUST_MIN_STACK", "8388608").output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private preview");
        store::disable_for_preview().unwrap();
        let id = 41;
        let other = 73;
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let private = tempfile::tempdir().unwrap();
        let dir = private.path().join("steamapps/common/m33j-synthetic");
        std::fs::create_dir_all(&dir).unwrap();
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for factor in [1.0, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let cc = eframe::CreationContext::_new_kittest(ctx.clone());
                let mut app = crate::app::SteamApp::new(&cc, None);
                assert!(app.demo);
                // Only the isolated demo client exists. Use positive synthetic
                // state so the real account/installation/paired-read gates run.
                app.demo = false;
                app.state = online_state(key.owner, key.login_epoch);
                app.local = local::LocalState::default();
                let copy = model::InstalledGame { app_id: id, name: "fixture".into(),
                    install_dir: dir.clone(), library: private.path().into(), size_on_disk: 0,
                    last_updated: None, last_update_bytes: None, last_played: None,
                    playtime_minutes: None, state: model::InstallState::Installed };
                app.local.games = vec![copy.clone()];
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { app.local.installations = vec![copy]; }
                app.state.apps = Some([id, other].into_iter().map(|app_id| (app_id, model::OwnedApp {
                    app_id, name: "fixture".into(), cloud: Some(Default::default()), ..Default::default()
                })).collect());
                for state in [P::Loading, P::Ready { pending: [id].into_iter().collect(),
                    owned: [id].into_iter().collect() }] {
                    app.state.apply(&Event::CloudPendingPaired(Publication { key, state }));
                }
                assert!(crate::offline_ui::owns_pending_save(&app.state, key, id));
                let token = Arc::new(());
                let report = model::CloudReport { app_id: id, finished: 12, review: Some(token.clone()),
                    conflicts: vec![model::CloudConflict { name: "synthetic.sav".into(), ..Default::default() }],
                    ..Default::default() };
                app.state.apply(&Event::CloudSyncing { app_id: id });
                app.state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 8, app_id: id, report: token, origin: None });
                app.state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 8, app_id: id, read: 1 });
                app.state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
                // No fabricated ARM scanned volume. An unverified copy must stay
                // read-only there even after the Library is idle again.
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                app.state.apply(&Event::CloudSourceRead {
                    source: client::CloudReportSource::capture(7, 8, id, &dir).unwrap(),
                    read: 1, request: Some(1), report: report.clone(),
                });
                let turn = app.state.cloud_readout_stamp(id).unwrap().turn;
                let s = 1.42 * factor;
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1130.0, 760.0));
                let area = Rect::from_min_max(pos2(130.0, 50.0), pos2(1030.0, 710.0));
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open_settings_at(CLOUD_READOUT, 1.0);
                let calls = Rc::new(Cell::new(0usize));
                let mut center = area.center();
                let mut old_focus = None;
                for (n, mode) in ["warm", "warm", "move", "move-press", "move-release",
                    "backup", "download", "other", "changed-at-click", "restored",
                    "touch-down", "touch-up", "missing", "global"].into_iter().enumerate() {
                    // Only these dedicated, in-memory synthetic jobs are changed.
                    app.state.moving.clear();
                    app.state.backing_up.clear();
                    app.state.download_queue.clear();
                    let job = || client::state::TransferProgress { done_bytes: 1, total_bytes: 2 };
                    match mode {
                        "move" | "move-press" | "move-release" => { app.state.moving.insert(id, job()); }
                        "backup" => { app.state.backing_up.insert(id, job()); }
                        "download" => { app.state.download_queue.push(id); }
                        "other" => { app.state.moving.insert(other, job()); }
                        _ => {}
                    }
                    let missing = (mode == "missing").then(|| std::mem::take(&mut app.registry));
                    if mode == "global" {
                        let scope = client::LaunchScope { owner: 7, login_epoch: 8, app_id: other, turn: 3,
                            phase: client::LaunchPhase::Cloud };
                        app.state.launch_scope = Some(scope);
                        app.state.launch_outcome = Some(client::LaunchOutcome::HeldCloudReview);
                        let tag = Arc::new(());
                        app.state.apply(&Event::CloudSyncing { app_id: other });
                        app.state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 8, app_id: other,
                            report: tag.clone(), origin: Some(scope) });
                        let held = Event::CloudReport { report: model::CloudReport { app_id: other, finished: 15,
                            review: Some(tag), conflicts: vec![model::CloudConflict { name: "fixture".into(),
                                ..Default::default() }], ..Default::default() }, held_launch: Some(Default::default()) };
                        app.state.apply(&held);
                        let mut effects = Vec::new(); // never delivered to a device or actor
                        let is_held = crate::bigpicture::screens::with_library(&mut app, &mut effects, |lib, cx| {
                            extensions::Extension::on_event(lib, &held, cx);
                            lib.launch_dialog_pending() && lib.has_cloud_hold()
                        });
                        assert_eq!(is_held, Some(true), "other app has a real Library-wide hold");
                    }
                    let tap = |pressed| egui::Event::PointerButton { pos: center,
                        button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                    let events = match mode {
                        "move-press" | "touch-down" => vec![egui::Event::PointerMoved(center), tap(true)],
                        "move-release" | "touch-up" => vec![tap(false)],
                        _ => vec![],
                    };
                    let now = 2.0 + n as f64 / 30.0;
                    let mut result = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(now), events, ..Default::default() }, |ui| {
                        let mut effects = Vec::new();
                        let mut f = Frame { app: &mut app, actions: &mut effects, t: ui::Theme::default(),
                            s, view: screen, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                            lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        let Some(page) = present_cloud_page(&bp, &f, ui.ctx()) else { return };
                        let rows = project_with_library(&mut f, |state, local, open| {
                            let (_, mut checks) = pending_readout_rows(CloudConnection::Online,
                                state.cloud_pending_readout(), &Default::default(), |key, app, busy| {
                                let calls = calls.clone();
                                pending_check_row(state, Some(local), Some((ui.ctx(), page)), key, app, busy,
                                    open(app), CheckProgress::Idle, |shown, _| act(move |bp, f, ctx| {
                                        if shown.current(bp, f, ctx) && permits_action_library(f, app)
                                            && crate::offline_ui::owns_pending_save(&f.app.state, key, app) {
                                            calls.set(calls.get() + 1);
                                        }
                                    }))
                            });
                            checks.push(review_conflict_row_for_state(state, Some(local), true, false, open(id),
                                id, Some(turn), None, review_source_current, |_| act(|_,_,_| panic!("unexpected Review dispatch"))));
                            checks
                        });
                        let pairs: Vec<_> = rows.iter().map(|r| match r {
                            Row::Button { key, .. } => (Some(Id::unique(("bp-set-row", CLOUD_READOUT, key.as_str()))), false),
                            Row::Info { .. } => (None, true),
                            _ => (None, false),
                        }).collect();
                        if old_focus.is_none() { old_focus = pairs.first().and_then(|p| p.0); }
                        bp.focus.current = old_focus;
                        bp.focus.begin(ui, None, mode == "move" || mode == "changed-at-click");
                        let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                            header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                            launcher_page_scale: Some(s), reference: None, gap_style: None, gap_group: None,
                            gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                            gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                            visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                            security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                            skin_overlay: false, dir: None };
                        let body = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                            clip: area.intersect(ui.clip_rect()), reveal: Cell::new(None) };
                        let painted = pass.render(&mut bp, ui, &mut f, rows, &body);
                        if mode == "changed-at-click" { f.app.state.download_queue.push(id); }
                        let picked = painted.picked.is_some();
                        SettingsPageLayout::dispatch_row_action(painted.picked, painted.picked_step,
                            &mut bp, &mut f, ui.ctx().clone());
                        result = Some((pairs, painted.rendered_rows, picked));
                    });
                    textures.finish(&mut out);
                    let (pairs, registered, picked) = result.expect("actual focused Cloud Settings route");
                    let open = matches!(mode, "warm" | "other" | "changed-at-click" | "restored" | "touch-down" | "touch-up");
                    assert_eq!(pairs.len(), 2, "{mode}: one paired Check and one Review");
                    assert_eq!(pairs[0].1, !open, "{mode}: Check must switch between Button and Info");
                    assert_eq!(pairs[1].1, !open || client::STANDALONE_ARM, "{mode}: Review also needs a verified copy");
                    let offered: Vec<_> = pairs.iter().filter_map(|p| p.0).collect();
                    assert_eq!(registered.iter().map(|r| r.0).collect::<Vec<_>>(), offered,
                        "{mode}: Info must register no focus/touch target");
                    if let Some((_, top, bottom)) = registered.first() {
                        center = pos2(area.center().x, area.top() + (*top + *bottom) * 0.5);
                    }
                    assert_eq!(picked, matches!(mode, "changed-at-click" | "touch-up"), "{mode}: real row activation");
                    assert_eq!(calls.get(), usize::from(matches!(mode, "touch-up" | "missing" | "global")),
                        "{mode}: stale/globally held/disabled actions cannot dispatch; one fresh tap dispatches once");
                    if let Some(original) = missing { app.registry = original; }
                }
                // Render the actual production history rows, independently of
                // the action-gate fixture above. No actor or file transfer is
                // started; the scalar paired receipt and current busy state
                // are synthetic. Info rows must never register any action.
                let mut history_state = online_state(7, 8);
                let mut history = Receipts::default();
                apply(&mut history, &mut history_state, Event::CloudSyncing { app_id: id });
                apply(&mut history, &mut history_state, Event::CloudReport {
                    held_launch: None,
                    report: model::CloudReport { app_id: id, finished: 100, uploaded: 1, ..Default::default() },
                });
                let hold_turn = history.last_transfer.unwrap().2;
                let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 420.0));
                let body_area = narrow.shrink(18.0);
                for (index, (reason, copy_reason)) in [
                    (t!("Syncing…"), t!("Not installed")), (t!("Not confirmed"), t!("Multiple installations")),
                    (t!("Syncing…"), t!("Not yet verified")),
                ].into_iter().enumerate() {
                    let mut inventory = local::LocalState::default();
                    if index == 1 {
                        let a = app.local.games[0].clone();
                        let mut b = a.clone();
                        b.install_dir = private.path().join("second/steamapps/common/fixture");
                        inventory.games = vec![a, b];
                    } else if index == 2 {
                        let mut partial = app.local.games[0].clone();
                        partial.state = model::InstallState::Downloading;
                        inventory.games.push(partial);
                        bp.settings.root_rendered = true;
                        bp.back(4.11);
                        bp.open_settings_at(CLOUD_READOUT, 4.12);
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    { inventory.installations = inventory.games.clone(); }
                    let active = if index != 1 { [id].into_iter().collect() } else { Default::default() };
                    let attempts = if index == 1 {
                        BTreeMap::from([(id, (CheckProgress::Retry { request: 1, label: reason }, hold_turn))])
                    } else { BTreeMap::new() };
                    let rows = history_rows(&history, None, &active, &attempts, 200, |_, _| None);
                    let [Row::Info { .. }, Row::Info { value, .. }] = &rows else { panic!("history must be read-only") };
                    assert_eq!(value, &format!("{reason} · {}", t!("App {id}", id = id)));
                    let mut observed = None;
                    // Reuse the same persistent Context and its texture consumer.
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(narrow), focused: true,
                        time: Some(4.0 + index as f64 * 0.1), ..Default::default() }, |ui| {
                        let mut effects = Vec::new();
                        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
                        let mode = if factor == 1.0 { View::Auto { restore: 1.25 } } else { View::Manual(factor) };
                        let s = bp.compute_scale(ui.ctx(), narrow, mode.effective_multiplier());
                        let mut f = Frame { app: &mut app, actions: &mut effects, t: ui::Theme::default(),
                            s, view: narrow, pad: 12.0, now: 4.0 + index as f64 * 0.1,
                            x: false, y: false, lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        bp.focus.begin(ui, None, true);
                        let pass = SettingsRowPass { area: body_area, rows_top: body_area.top(), x: body_area.left(), width: body_area.width(),
                            header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                            launcher_page_scale: Some(s), reference: None, gap_style: None, gap_group: None,
                            gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                            gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                            visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                            security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                            skin_overlay: false, dir: None };
                        let body = W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                            clip: body_area.intersect(ui.clip_rect()), reveal: Cell::new(None) };
                        let mut visible: Vec<_> =
                            history_rows(&history, None, &active, &attempts, 200, |_, _| None).into();
                        let review = review_conflict_row_for_state(&f.app.state, Some(&inventory), true,
                            false, true, id, Some(turn), None, review_source_current,
                            |_| panic!("an unavailable Review must not create an action"));
                        visible.insert(0, review);
                        let painted = pass.render(&mut bp, ui, &mut f, visible, &body);
                        observed = Some((painted.rendered_rows.is_empty(), painted.picked.is_none(), effects.is_empty()));
                    });
                    textures.finish(&mut out);
                    assert_eq!(observed, Some((true, true, true)));
                    fn contains(shape: &egui::Shape, text: &str) -> bool {
                        match shape {
                            egui::Shape::Text(t) => t.galley.text().contains(text),
                            egui::Shape::Vec(v) => v.iter().any(|s| contains(s, text)),
                            _ => false,
                        }
                    }
                    assert!(out.shapes.iter().any(|s| contains(&s.shape, copy_reason)),
                        "the noninteractive Review reason is visible in the native narrow render");
                    assert!(out.shapes.iter().any(|s| contains(&s.shape, reason)),
                        "current hold reason is actually painted");
                    assert!(!out.shapes.iter().any(|s| contains(&s.shape, t!("No verified transfer in this session"))),
                        "withheld success is not painted as an empty history");
                }
                // Keep this inside the isolated preview process, but use a
                // fresh renderer and matching texture consumer for the new view.
                assert_cloud_policy_hold_in_native_rows(&mut app, factor);
                assert_retry_keeps_error_and_browse_visible(&mut app, factor);
                crate::builtin::with_language(i18n::Lang::French, || {
                    assert_retry_keeps_error_and_browse_visible(&mut app, factor);
                });
            }
        }
        println!("{DONE}");
    }

    // Reuse the offline preview fixture, but give the renderer a failure from
    // the real paired State reducer and an already-active same-app retry.
    fn assert_retry_keeps_error_and_browse_visible(app: &mut crate::app::SteamApp, factor: f32) {
        use crate::bigpicture::{BigPicture, settings::{CLOUD_READOUT, SettingsRowPass, dropdowns}};
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        use egui::{Id, Rect, pos2, vec2};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let id = 41;
        let mut state = online_state(7, 8);
        let mut receipts = Receipts::default();
        let issue = CloudIssue::PermissionChanged;
        apply(&mut receipts, &mut state, Event::CloudSyncing { app_id: id });
        apply(&mut receipts, &mut state, Event::CloudReport {
            held_launch: None,
            report: model::CloudReport { app_id: id, finished: 0,
                errors: vec![("synthetic".into(), issue.interruption_reason().into())], ..Default::default() },
        });
        assert_eq!(receipts.last_issue, Some(issue));
        apply(&mut receipts, &mut state, Event::CloudSyncing { app_id: id });
        let active = receipts.active_games(true, [], |game| state.cloud_pending_readout_stamp(game).map(|s| s.turn));
        assert!(active.contains(&id));
        let reason = crate::bigpicture::cloud_conflict::issue_reason(issue);
        let expected = format!("{reason} · {}", t!("App {id}", id = id));
        let [last, _] = history_rows(&receipts, None, &active, &BTreeMap::new(), 200, |_, _| None);
        let browse_label = t!("Cloud files and backups: App {id}", id = id);
        let browse = game_row(true, true, id, GameAction::Browse, || act(|_, _, _| panic!("paint-only")));
        let browse_key = format!("cloud-browse-{id}");
        let browse_id = Id::unique(("bp-set-row", CLOUD_READOUT, browse_key.as_str()));

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 560.0));
        let area = Rect::from_min_max(pos2(216.0, 24.0), pos2(700.0, 536.0));
        let mode = if factor == 1.0 { View::Auto { restore: 1.25 } } else { View::Manual(factor) };
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open_settings_at(CLOUD_READOUT, 1.0);
        let mut rows = Some(vec![last, browse]);
        let mut browse_rect = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
            time: Some(2.0), ..Default::default() }, |ui| {
            crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), 150);
            let scale = bp.compute_scale(ui.ctx(), screen, mode.effective_multiplier());
            let mut effects = Vec::new();
            let mut f = Frame { app: &mut *app, actions: &mut effects, t: ui::Theme::default(),
                s: scale, view: screen, pad: 12.0, now: 2.0, x: false, y: false, lt: false,
                rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
            bp.focus.begin(ui, None, false);
            let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                launcher_page_scale: Some(scale), reference: None, gap_style: None, gap_group: None,
                gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                skin_overlay: false, dir: None };
            let body = dropdowns::W21BodyInput { native: true, active: true, scrolling: false, direction: None,
                clip: area.intersect(ui.clip_rect()), reveal: std::cell::Cell::new(None) };
            let Some(rows) = rows.take() else { return; };
            let painted = pass.render(&mut bp, ui, &mut f, rows, &body);
            assert!(painted.picked.is_none() && painted.picked_step.is_none() && effects.is_empty());
            let [(_, top, bottom)] = painted.rendered_rows.as_slice() else {
                panic!("previous error is passive; Browse is the only control");
            };
            assert_eq!(painted.rendered_rows[0].0, browse_id);
            browse_rect = Some(Rect::from_min_max(pos2(area.left(), area.top() + *top),
                pos2(area.right(), area.top() + *bottom)));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let browse_rect = browse_rect.expect("Browse focus target");
        assert!(area.contains_rect(browse_rect));
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text() == expected && !text.galley.elided
                && text.galley.rect.translate(text.pos.to_vec2()).bottom() <= browse_rect.top()
                && shape.clip_rect.expand(1.0).contains_rect(text.galley.rect.translate(text.pos.to_vec2())))),
            "the previous long error is readable and doesn't cover the following action");
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text() == browse_label && !text.galley.elided
                && browse_rect.expand(1.0).contains(text.pos))),
            "the live Browse action stays visible and independently focusable");
    }

    fn assert_cloud_policy_hold_in_native_rows(app: &mut crate::app::SteamApp, factor: f32) {
        use crate::bigpicture::{BigPicture, settings::{CLOUD_READOUT, SettingsRowPass, dropdowns}};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        use crate::bigpicture::system::display_ergonomics::ViewScalePreference as View;
        use egui::{Id, Rect, pos2, vec2};

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        dropdowns::apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let mode = if factor == 1.0 { View::Auto { restore: 1.25 } } else { View::Manual(factor) };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 420.0));
        let area = Rect::from_min_max(pos2(210.0, 20.0), pos2(622.0, 400.0));
        let policy = Id::unique(("bp-set-row", CLOUD_READOUT, "cloud-enable"));
        let mut now = 1.0;
        assert!(crate::offline_ui::cloud_view().is_none(), "isolated preview has no bound actor");
        for (link, reason) in [
            (Link::Offline, t!("Offline")),
            (Link::Reconnecting { attempt: 2, retry_in: 1 }, t!("Reconnecting…")),
            (Link::Online, t!("Not yet verified")),
        ] {
            for allowed in [false, true] {
                app.state = online_state(7, 8);
                app.state.apply(&Event::Link(link));
                let expected = format!("{}: {reason}", t!("Cloud settings unavailable"));
                bp.open_settings_at(CLOUD_READOUT, now);
                bp.focus.current = Some(policy);
                for input in ["warm", "A", "Enter", "covered"] {
                    now += 0.1;
                    let events = if matches!(input, "Enter" | "covered") {
                        vec![egui::Event::Key { key: egui::Key::Enter, physical_key: Some(egui::Key::Enter),
                            pressed: input == "Enter", repeat: false, modifiers: egui::Modifiers::NONE }]
                    } else { vec![] };
                    let mut observed = None;
                    let mut effects = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                        focused: true, time: Some(now), events, ..Default::default() }, |ui| {
                        let covered = input == "covered";
                        let scale = bp.compute_scale(ui.ctx(), screen, mode.effective_multiplier());
                        crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                        let confirm = matches!(input, "A" | "covered")
                            || ui.input(|i| i.key_pressed(egui::Key::Enter));
                        bp.focus.begin(ui, None, confirm);
                        let mut f = Frame { app: &mut *app, actions: &mut effects, t: ui::Theme::default(),
                            s: scale, view: screen, pad: 12.0, now, x: false, y: false, lt: false,
                            rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        let list = rows(&bp, &mut f, ui.ctx(), allowed);
                        let same_policy = matches!(list.first(), Some(Row::Toggle { key, on, enabled: false, .. })
                            if key == "cloud-enable" && *on == allowed);
                        let pass = SettingsRowPass { area, rows_top: area.top(), x: area.left(), width: area.width(),
                            header_scrolls: false, reduced_motion: true, steam_skin: true, steam_launcher: true,
                            launcher_page_scale: Some(scale), reference: None, gap_style: None, gap_group: None,
                            gap2: false, gap2_system: false, gap7_screen: false, gap8_downloads: false,
                            gap1b_cards: false, gap19_security: false, download_unit: None, controller_inventory: false,
                            visible_controller_cards: 0, gap18_inventory: false, gap18_advanced: false,
                            security_grouped: false, security_more_open: false, security_more_id: Id::NULL,
                            skin_overlay: covered, dir: None };
                        let body = dropdowns::W21BodyInput { native: true, active: !covered, scrolling: false,
                            direction: None, clip: if covered { Rect::NOTHING } else { area.intersect(ui.clip_rect()) },
                            reveal: std::cell::Cell::new(None) };
                        let painted = pass.render(&mut bp, ui, &mut f, list, &body);
                        let policy_row = painted.rendered_rows.iter().find(|row| row.0 == policy).copied();
                        observed = Some((same_policy, policy_row, bp.focus.current,
                            painted.picked.is_none() && painted.picked_step.is_none()));
                    });
                    textures.finish(&mut out);

                    let (same_policy, row, focus, no_action) = observed.expect("one native renderer frame");
                    assert!(same_policy && no_action, "{reason}, saved={allowed}: never dispatch a write");
                    if matches!(input, "A" | "Enter") {
                        assert!(matches!(&effects[..], [extensions::Action::Toast(note)] if note == &expected),
                            "{input}: exactly one toast, matching the disabled note");
                    } else {
                        assert!(effects.is_empty(), "{input}: no activation");
                    }
                    if input != "covered" {
                        let (_, top, bottom) = row.expect("stable Cloud policy row is registered");
                        assert_eq!(focus, Some(policy));
                        let rect = Rect::from_min_max(pos2(area.left(), area.top() + top),
                            pos2(area.right(), area.top() + bottom));
                        assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
                            if text.galley.text() == expected.as_str() && !text.galley.elided
                                && rect.contains(text.pos)
                                && s.clip_rect.expand(1.0).contains_rect(text.galley.rect.translate(text.pos.to_vec2())))),
                            "reason must fit in its own visible policy row");
                    }
                }
                // Mirror the enclosing renderer's completion marker, then use
                // the actual B entry rather than redirecting the focus manually.
                bp.settings.root_rendered = true;
                bp.back(now + 0.01);
                assert!(matches!(bp.page(), Page::Settings));
                assert_eq!(bp.focus.current, Some(super::super::nav_id(CLOUD_READOUT)));
            }
        }
    }

    #[test]
    fn w53_cloud_readout_action_only_loss_retires_receipts_until_new_paired_link() {
        use client::cloud::{CloudPendingPublication as Publication, CloudPendingPublicationState as P};
        let id = 41;
        let mut state = online_state(7, 8);
        let old = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let publication = |key, status| Event::CloudPendingPaired(Publication { key, state: status });
        let ready = || P::Ready { pending: [id].into_iter().collect(), owned: [id].into_iter().collect() };
        let mut receipts = Receipts::default();
        apply(&mut receipts, &mut state, publication(old, P::Loading));
        apply(&mut receipts, &mut state, publication(old, ready()));
        assert_eq!(receipts.pending.ready().unwrap().0, old);
        receipts.conflicts.insert(id, Some(1));
        receipts.last_transfer = Some((id, 3, 1));
        let mut actor = TransportObservation::new(true);
        let mut token = Arc::new(());
        let shown = token.clone();
        assert!(actor.admits_action(state.link, true, &mut token, &mut receipts, &shown));
        // No intervening paint or UI event: only the action sees actor loss.
        assert!(!actor.admits_action(state.link, false, &mut token, &mut receipts, &shown));
        assert!(receipts.pending.ready().is_none() && receipts.conflicts.is_empty()
            && receipts.last_transfer.is_none());
        let lost = token.clone();
        // A late actor report made the summary online before the next paint.
        assert!(!actor.admits_action(state.link, true, &mut token, &mut receipts, &shown));
        assert!(!Arc::ptr_eq(&lost, &token));
        assert!(!actor.current_actor_online());
        for event in [
            Event::CloudSyncing { app_id: id },
            Event::CloudReport { report: model::CloudReport { app_id: id, uploaded: 1,
                finished: 100, ..Default::default() }, held_launch: None },
        ] {
            state.apply(&event);
            receipts.observe_current(&state, &event, actor);
        }
        assert!(state.cloud.contains_key(&id), "the reducer really received the late report");
        assert!(receipts.last.is_none() && receipts.last_transfer.is_none() && receipts.pending.ready().is_none());
        assert_eq!(receipts.clone().for_display(state.link, actor.current_actor_online()).0,
            CloudConnection::Unverified);
        // Current local controls are still current; only remote evidence was lost.
        let local = token.clone();
        assert!(actor.admits_action(state.link, true, &mut token, &mut receipts, &local));
        assert!(!actor.current_actor_online());
        apply(&mut receipts, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        apply(&mut receipts, &mut state, Event::Link(Link::Online));
        apply(&mut receipts, &mut state, publication(old, ready()));
        assert!(receipts.pending.ready().is_none(), "old pair cannot revive across the link");
        // The actual State reducer requires its new actor epoch after a Link
        // retirement, not just an online summary or an unsolicited Ready.
        apply(&mut receipts, &mut state, Event::LaunchEpoch { owner: old.owner, epoch: old.login_epoch + 1 });
        let next = CloudPendingKey { login_epoch: old.login_epoch + 1, connection: 4, read: 1, ..old };
        apply(&mut receipts, &mut state, publication(next, P::Loading));
        apply(&mut receipts, &mut state, publication(next, ready()));
        assert_eq!(receipts.pending.ready().unwrap().0, next);
    }

    #[test]
    fn w52_cloud_network_detail_relogin_waits_for_matching_applied_epoch() {
        let mut state = online_state(7, 8);
        let mut boundary = LoginBoundary::default();
        let relog = Event::LoggedIn { steam_id: 7, account: "same-synthetic-owner".into() };
        state.apply(&relog);
        assert_eq!(state.launch_epoch, 8, "State retains its prior epoch until LaunchEpoch");
        assert!(!boundary.accept(&state, &relog));
        let online = Event::Link(Link::Online);
        state.apply(&online);
        assert!(!boundary.accept(&state, &online));
        for old in [
            Event::LaunchEpoch { owner: 8, epoch: 9 },
            Event::LaunchEpoch { owner: 7, epoch: 8 },
        ] {
            state.apply(&old);
            assert!(!boundary.accept(&state, &old));
        }
        let current = Event::LaunchEpoch { owner: 7, epoch: 9 };
        state.apply(&current);
        assert!(boundary.accept(&state, &current));
        assert_eq!(Owner::current(&state), Some(Owner { id: 7, epoch: 9 }));
    }

    #[test]
    fn w52_online_after_reconnect_waits_for_a_new_paired_read() {
        let mut state = online_state(7, 8);
        let mut page = Receipts::default();
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
        apply(&mut page, &mut state, Event::Link(Link::Online));
        assert_eq!(page.pending, CloudPendingReadout::Stale);
        for (pending, label) in [
            (page.pending, t!("Not yet verified")),
            (CloudPendingReadout::Loading, t!("Checking pending cloud saves…")),
            (CloudPendingReadout::Failed, t!("Could not check pending cloud saves")),
            (CloudPendingReadout::Ready {
                key: CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 },
                apps: Default::default(),
            }, t!("No pending cloud saves")),
        ] {
            let (status, rows) = pending_readout(CloudConnection::Online, &pending, &Default::default(),
                |_, _| panic!("no positive app membership"));
            assert!(matches!(status, Some(Row::Info { value, .. }) if value == label));
            assert!(rows.is_empty());
        }
    }

    #[test]
    fn w51_cloud_settings_keeps_typed_failures_and_requires_manual_review_origin() {
        let mut page = Receipts::default();
        let mut state = online_state(7, 8);
        let begin = || Event::CloudSyncing { app_id: 41 };
        let finish = |report| Event::CloudReport { report, held_launch: None };
        apply(&mut page, &mut state, begin());
        apply(&mut page, &mut state, finish(model::CloudReport {
            app_id: 41, finished: 50, uploaded: 1,
            errors: vec![("fixture".into(), CloudIssue::PermissionChanged.interruption_reason().into())],
            ..Default::default()
        }));
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 50, CloudRunResult::Failed)));
        assert_eq!(page.last_issue, Some(CloudIssue::PermissionChanged));
        assert!(page.last_transfer.is_none());
        for manual in [false, true] {
            apply(&mut page, &mut state, begin());
            let token = Arc::new(());
            if manual {
                apply(&mut page, &mut state, Event::CloudReviewOrigin {
                    owner: 7, epoch: 8, app_id: 41, report: token.clone(), origin: None,
                });
            }
            apply(&mut page, &mut state, finish(model::CloudReport {
                app_id: 41, finished: 60, review: Some(token),
                conflicts: vec![model::CloudConflict { name: "fixture".into(), ..Default::default() }],
                ..Default::default()
            }));
            assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 60, CloudRunResult::Conflicts)));
            assert!(page.last_issue.is_none());
            assert_eq!(page.conflicts[&41], manual.then_some(state.cloud_readout_stamp(41).unwrap().turn));
        }
    }

    #[test]
    fn m29i_cloud_pending_retry_rejects_duplicate_gesture_and_reopens_only_next_frame() {
        let a = CloudPendingKey { owner: 7, login_epoch: 9, connection: 3, read: 1 };
        let mut r = Receipts { pending: CloudPendingReadout::Failed, ..Receipts::default() };
        assert!(r.reserve_pending_retry(a, 20));
        assert!(!r.reserve_pending_retry(a, 20));
        r.finish_pending_retry(a, 20, false);
        assert!(!r.reserve_pending_retry(a, 20));
        assert!(r.reserve_pending_retry(a, 21));
        r.finish_pending_retry(a, 21, true);
        assert!(!r.reserve_pending_retry(a, 22));
        r.pending = CloudPendingReadout::Loading;
        assert!(!r.reserve_pending_retry(CloudPendingKey { read: 2, ..a }, 23));
    }

    #[test]
    fn overview_only_shows_a_transfer_with_the_paired_applied_turn() {
        let mut page = Receipts::default();
        let mut state = online_state(7, 8);
        let result = |id, stamp, uploaded| Event::CloudReport {
            held_launch: None,
            report: model::CloudReport { app_id: id, finished: stamp, uploaded, ..Default::default() },
        };
        apply(&mut page, &mut state, result(41, 100, 3));
        assert_eq!(page.last, None);
        apply(&mut page, &mut state, Event::CloudSyncing { app_id: 41 });
        apply(&mut page, &mut state, result(73, 101, 9));
        assert_eq!(page.last, None);
        apply(&mut page, &mut state, result(41, 102, 3));
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 102, CloudRunResult::Transferred)));
        apply(&mut page, &mut state, result(41, 999, 9));
        assert_eq!(page.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((41, 102)));
        apply(&mut page, &mut state, Event::CloudSyncing { app_id: 41 });
        apply(&mut page, &mut state, result(41, 103, 0));
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 103, CloudRunResult::Checked)));
        assert_eq!(page.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((41, 102)));
    }

    #[test]
    fn w52_cloud_overview_retires_only_verified_remote_play_and_overlapping_reads() {
        let mut page = Receipts::default();
        let mut state = online_state(7, 8);
        let begin = |app_id| Event::CloudSyncing { app_id };
        let played = |owner, epoch, blocked, app_id| Event::OtherDevicePlaying {
            owner, epoch, blocked: Some(blocked), app_id,
        };
        let finish = |id, time| Event::CloudReport {
            report: model::CloudReport { app_id: id, finished: time, uploaded: 1, ..Default::default() },
            held_launch: None,
        };

        apply(&mut page, &mut state, begin(41));
        apply(&mut page, &mut state, finish(41, 100));
        for notice in [
            played(9, 8, true, Some(41)),
            played(7, 6, true, Some(41)),
            played(7, 8, true, Some(73)),
        ] {
            apply(&mut page, &mut state, notice);
            assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 100, CloudRunResult::Transferred)));
            assert_eq!(page.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((41, 100)));
        }
        apply(&mut page, &mut state, begin(41));
        apply(&mut page, &mut state, played(7, 8, true, Some(41)));
        assert_eq!(page.last, None);
        assert_eq!(page.last_transfer, None);
        // A turn starting during remote play also stays fenced after release.
        apply(&mut page, &mut state, begin(41));
        apply(&mut page, &mut state, begin(73));
        apply(&mut page, &mut state, finish(73, 101));
        apply(&mut page, &mut state, played(7, 8, false, None));
        apply(&mut page, &mut state, finish(41, 102));
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((73, 101, CloudRunResult::Transferred)));
        apply(&mut page, &mut state, begin(41));
        apply(&mut page, &mut state, finish(41, 103));
        assert_eq!(page.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((41, 103)));
        // No app in the notice is not permission to attribute playback to
        // the last app or to retire unrelated receipts.
        apply(&mut page, &mut state, played(7, 8, true, None));
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)), Some((41, 103, CloudRunResult::Transferred)));
        assert_eq!(page.last_transfer.map(|(id, stamp, _)| (id, stamp)), Some((41, 103)));
    }

    #[test]
    fn w48_overview_late_payload_cannot_consume_current_turn() {
        let mut page=Receipts::default();
        let mut state=online_state(7,8);
        let good=model::CloudReport { app_id:41,finished:100,cloud_bytes:30,..Default::default() };
        let begin=Event::CloudSyncing { app_id:41 };
        apply(&mut page,&mut state,begin);
        state.apply(&Event::CloudReport { report:good.clone(),held_launch:None });
        let mut old=good.clone(); old.uploaded=8;
        page.observe(&state,&Event::CloudReport {report:old,held_launch:None});
        assert!(page.working.contains_key(&41) && page.last.is_none());
        page.observe(&state,&Event::CloudReport {report:good,held_launch:None});
        assert_eq!(page.last.map(|(id, stamp, outcome, _)| (id, stamp, outcome)),Some((41,100,CloudRunResult::Checked)));
        assert!(!page.working.contains_key(&41));
    }

    #[test]
    fn overview_retired_connection_cannot_reaccept_even_the_same_old_report() {
        let mut first = Receipts::default();
        let mut state = online_state(7, 8);
        let report = Event::CloudReport { held_launch: None,
            report: model::CloudReport { app_id: 41, finished: 100, uploaded: 1, ..Default::default() } };
        apply(&mut first, &mut state, Event::CloudSyncing { app_id: 41 });
        apply(&mut first, &mut state, report.clone());
        assert!(first.last_transfer.is_some());
        let owner = Owner::current(&state).unwrap();
        assert!(keeps_connection((owner, true), (owner, true), true, false));
        assert!(!keeps_connection((owner, true), (owner, false), true, false));
        state.apply(&Event::Link(client::Link::Offline));
        // The same login can be online again after the previous turn is retired.
        state.apply(&Event::Link(client::Link::Online));
        assert!(!keeps_connection((owner, false), (owner, true), true, false));
        assert!(!keeps_connection((owner, true), (owner, true), false, false));
        assert!(!keeps_connection((owner, true), (owner, true), true, true));
        assert!(!keeps_connection((owner, true), (Owner { epoch: 9, ..owner }, true), true, false));
        let mut current = Receipts::default();
        apply(&mut current, &mut state, report);
        assert_eq!(current.last, None);
        assert_eq!(current.last_transfer, None);
    }

    #[test]
    fn w52_unbound_cloud_settings_never_offers_old_actions_or_claims_a_result() {
        for (lang, unavailable, offline, reconnect, review, unknown) in [
            (i18n::Lang::English, "Cloud settings unavailable", "Offline", "Reconnecting…",
                "Reconnect to review", "Not yet verified"),
            (i18n::Lang::SimplifiedChinese, "云存档设置暂不可用", "离线", "正在重新连接…",
                "重新连接后可查看详情", "尚未验证"),
        ] {
            crate::builtin::with_language(lang, || {
                let mut state = online_state(7, 8);
                let old = Event::CloudReport {
                    report: model::CloudReport { app_id: 41, finished: 123, uploaded: 3, ..Default::default() },
                    held_launch: None,
                };
                state.apply(&Event::CloudSyncing { app_id: 41 });
                state.apply(&old);
                assert_eq!(state.cloud.get(&41).map(|r| (r.finished, r.uploaded)), Some((123, 3)),
                    "exercise a genuine completed transfer, not an empty fixture");
                // First paint with a real previous result but no bound overview. Losing and
                // recovering the UI link, or a late duplicate, cannot restore that authority.
                for (new_login, link, activity_reason, connection_reason) in [
                    (false, Link::Online, unknown, unknown),
                    (false, Link::Offline, review, offline),
                    (false, Link::Reconnecting { attempt: 2, retry_in: 1 }, reconnect, reconnect),
                    (false, Link::Online, unknown, unknown),
                    (true, Link::Online, unknown, unknown),
                ] {
                    if new_login {
                        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
                        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
                        assert_eq!(state.launch_epoch, 9);
                    }
                    state.apply(&Event::Link(link));
                    state.apply(&old);
                    let expected = format!("{unavailable}: {connection_reason}");
                    for (allowed, after_exit) in [(false, true), (true, true), (false, false), (true, false)] {
                        let rows = rows_inner(&state, false, allowed, after_exit, None, None,
                            |_| panic!("unbound settings must not construct a Library action"));
                        // The scope Info is explanatory, never a measured quota. Match the whole
                        // list: adding a result, enabling either policy or binding an action fails.
                        assert!(matches!(&rows[..], [
                            Row::Toggle { key, label, enabled: false, on, note, .. },
                            Row::Toggle { key: after_key, label: after_label, enabled: false, on: after, .. },
                            Row::Info { label: gallery_label, value: gallery },
                            Row::Info { label: activity_label, value: activity },
                            Row::Info { label: quota_label, value: scope },
                        ] if key == "cloud-enable" && label == t!("Enable Steam Cloud")
                            && *on == allowed && note == &expected
                            && after_key == "cloud-manage-after-game" && after_label == t!("Screenshot management")
                            && *after == after_exit
                            && gallery_label == t!("Open screenshot manager") && gallery == activity_reason
                            && activity_label == t!("Cloud activity") && activity == activity_reason
                            && quota_label == t!("Account cloud quota")
                            && scope == t!("Steam reports usage and limits per game; no account total is available here.")),
                            "unbound Cloud rows: {lang:?} / {link:?} / relogin={new_login} / saved policies {allowed},{after_exit}");
                    }
                }
                assert_eq!(unbound_activity(&state, true), t!("Unavailable in Demo mode"));
                assert_eq!(unbound_activity(&State::default(), false), t!("No current account data"));
            });
        }
    }

    #[test]
    fn w53_m35w_review_local_availability_keeps_history_not_a_permit() {
        let id = 41;
        let other = 73;
        let mut state = online_state(7, 8);
        state.apps = Some([id, other].into_iter().map(|app_id| (app_id, model::OwnedApp {
            app_id, name: "Fixture".into(), cloud: Some(Default::default()), ..Default::default()
        })).collect());
        let mut history = Receipts::default();
        let mut report = model::CloudReport { app_id: id, finished: 100, review: Some(Arc::new(())),
            conflicts: vec![model::CloudConflict { name: "synthetic.sav".into(), ..Default::default() }],
            ..Default::default() };
        let publish = |h: &mut Receipts, s: &mut State, r: &model::CloudReport, read| {
            apply(h, s, Event::CloudSyncing { app_id: id });
            apply(h, s, Event::CloudReviewOrigin { owner: 7, epoch: 8, app_id: id,
                report: r.review.clone().unwrap(), origin: None });
            apply(h, s, Event::CloudQuotaReadStarted { owner: 7, epoch: 8, app_id: id, read });
            apply(h, s, Event::CloudReport { report: r.clone(), held_launch: None });
            h.conflicts[&id].expect("manual paired turn")
        };
        let turn = publish(&mut history, &mut state, &report, 1);
        let private = tempfile::tempdir().unwrap();
        let dir = private.path().join("steamapps/common/synthetic");
        let copy = model::InstalledGame { app_id: id, name: "Fixture".into(), install_dir: dir.clone(),
            library: private.path().into(), size_on_disk: 0, last_updated: None, last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed };
        let inventory = |games: Vec<model::InstalledGame>| {
            let mut local = local::LocalState::default();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { local.installations = games.clone(); }
            local.games = games;
            local
        };
        let mut unrelated = copy.clone();
        unrelated.app_id = other;
        let mut second = copy.clone();
        second.install_dir = private.path().join("other/steamapps/common/duplicate");
        let mut partial = copy.clone();
        partial.state = model::InstallState::Downloading;
        let absent = inventory(vec![unrelated.clone()]);
        let pending = inventory(vec![partial]);
        let multiple = inventory(vec![copy.clone(), second]);
        let single = inventory(vec![unrelated, copy.clone()]);
        let assert_held = |s: &State, local: Option<&local::LocalState>, shown: u64, online: bool,
                           busy: bool, reason: &str| {
            let row = review_conflict_row_for_state(s, local, online, busy, true, id, Some(shown), None,
                review_source_current, |_| panic!("unavailable Review must not register an action"));
            assert!(matches!(row, Row::Info { label, value }
                if label == t!("Review conflicts: App {id}", id = id) && value == reason));
        };
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                assert_held(&state, Some(&absent), turn, true, false, t!("Not installed"));
                assert_held(&state, None, turn, true, false, t!("Not yet verified"));
                assert_held(&state, Some(&pending), turn, true, false, t!("Not yet verified"));
                assert_held(&state, Some(&multiple), turn, true, false, t!("Multiple installations"));
                assert_held(&state, Some(&absent), turn, true, true, t!("Syncing…"));
                assert_held(&state, Some(&multiple), turn, false, false, t!("Reconnect to review"));
            });
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let mut incomplete = inventory(vec![]);
            incomplete.incomplete_scans.push(private.path().into());
            assert_held(&state, Some(&incomplete), turn, true, false, t!("Not yet verified"));
            assert_held(&state, Some(&single), turn, true, false, t!("Cloud action unavailable"));
        }
        assert_eq!(history.last.map(|(app, _, outcome, _)| (app, outcome)),
            Some((id, CloudRunResult::Conflicts)));
        assert_eq!(history.conflicts[&id], Some(turn));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            // Filesystem identity only inside this private fixture. No store, transfer, or action.
            std::fs::create_dir_all(&dir).unwrap();
            let first = client::CloudReportSource::capture(7, 8, id, &dir).unwrap();
            apply(&mut history, &mut state, Event::CloudSourceRead { source: first, read: 1,
                request: Some(1), report: report.clone() });
            let button = |s: &State, shown| {
                assert!(matches!(review_conflict_row_for_state(s, Some(&single), true, false, true, id,
                    Some(shown), None, review_source_current, |t| {
                        assert_eq!(t, shown);
                        act(|_,_,_| panic!("painting must not dispatch"))
                    }), Row::Button { key, .. } if key == format!("cloud-review-{id}-{shown}")));
            };
            button(&state, turn);
            std::fs::rename(&dir, private.path().join("retained-original")).unwrap();
            assert_held(&state, Some(&single), turn, true, false, t!("Cloud action unavailable"));
            std::fs::create_dir_all(&dir).unwrap();
            report.review = Some(Arc::new(()));
            let next = publish(&mut history, &mut state, &report, 2);
            assert_ne!(next, turn);
            apply(&mut history, &mut state, Event::CloudSourceRead {
                source: client::CloudReportSource::capture(7, 8, id, &dir).unwrap(),
                read: 2, request: Some(2), report: report.clone() });
            assert_held(&state, Some(&single), turn, true, false, t!("Cloud action unavailable"));
            button(&state, next);
        }
    }

    #[test]
    fn w53_cloud_browse_only_targets_verified_installed_copy() {
        let id = 41;
        let mut state = online_state(7, 8);
        let mut app = model::OwnedApp { app_id: id, name: "Synthetic Cloud Title".into(), ..Default::default() };
        app.cloud = Some(Default::default());
        state.apps = Some([(id, app)].into());
        let mut page = Receipts::default();

        // Form a valid recent receipt for game A in the current login so A enters the browse set.
        apply(&mut page, &mut state, Event::CloudSyncing { app_id: id });
        apply(&mut page, &mut state, Event::CloudReport {
            held_launch: None,
            report: model::CloudReport { app_id: id, finished: 100, uploaded: 1, ..Default::default() },
        });
        assert_eq!(page.last.map(|(app_id, _, _, _)| app_id), Some(id));

        let label = t!("Cloud files and backups: App {id}", id = id);
        let make_copy = |library: &str, dir: &str, install_state| model::InstalledGame {
            app_id: id,
            name: "Synthetic Cloud Title".into(),
            install_dir: dir.into(),
            library: library.into(),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: install_state,
        };

        // 1. Uninstalled / missing from local list: non-interactive info row, no action built.
        let mut local = local::LocalState::default();
        assert_eq!(browse_install_entry(&state, Some(&local), id), Err(BrowseEntryBlock::NotInstalled));
        assert_eq!(crate::offline_ui::cloud_review_install(&state, &local, id), None);
        assert!(matches!(
            browse_row(&state, Some(&local), id, || panic!("uninstalled browse must not construct an action")),
            Row::Info { label: row_label, value } if row_label == label && value == t!("Not installed")
        ));

        // 2. Unverified local state (None, incomplete scan on Linux ARM64, or non-installed/empty path).
        assert_eq!(browse_install_entry(&state, None, id), Err(BrowseEntryBlock::Unverified));
        assert!(matches!(
            browse_row(&state, None, id, || panic!("missing local state must not construct an action")),
            Row::Info { label: row_label, value } if row_label == label && value == t!("Not yet verified")
        ));
        let partial = make_copy("fixture/vol-a", "fixture/vol-a/game", model::InstallState::Downloading);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        local.installations.push(partial.clone());
        local.games.push(partial);
        assert_eq!(browse_install_entry(&state, Some(&local), id), Err(BrowseEntryBlock::Unverified));
        assert_eq!(crate::offline_ui::cloud_review_install(&state, &local, id), None);
        assert!(matches!(
            browse_row(&state, Some(&local), id, || panic!("non-installed state must not construct an action")),
            Row::Info { label: row_label, value } if row_label == label && value == t!("Not yet verified")
        ));

        // Linux ARM64: incomplete library scan blocks Browse even if one copy is present.
        let copy_a = make_copy("fixture/vol-a", "fixture/vol-a/game", model::InstallState::Installed);
        local.games = vec![copy_a.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.installations = vec![copy_a.clone()];
            local.incomplete_scans.push("fixture/vol-sd".into());
            assert_eq!(browse_install_entry(&state, Some(&local), id), Err(BrowseEntryBlock::Unverified));
            assert_eq!(crate::offline_ui::cloud_review_install(&state, &local, id), None);
            assert!(matches!(
                browse_row(&state, Some(&local), id, || panic!("incomplete scan must not construct an action")),
                Row::Info { label: row_label, value } if row_label == label && value == t!("Not yet verified")
            ));
            local.incomplete_scans.clear();
        }

        // 3. Two installed copies (e.g. Internal + SD card): non-interactive info row, no action built.
        let copy_b = make_copy("fixture/vol-b", "fixture/vol-b/game", model::InstallState::Installed);
        local.games = vec![copy_a.clone(), copy_b.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.installations = vec![copy_a.clone(), copy_b.clone()];
        }
        assert_eq!(browse_install_entry(&state, Some(&local), id), Err(BrowseEntryBlock::MultipleCopies));
        assert_eq!(crate::offline_ui::cloud_review_install(&state, &local, id), None);
        assert!(matches!(
            browse_row(&state, Some(&local), id, || panic!("multiple copies must not construct an action")),
            Row::Info { label: row_label, value } if row_label == label && value == t!("Multiple installations")
        ));

        // 4. Single unique verified installed copy: interactive folder row, also preserved offline.
        local.games = vec![copy_a.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.installations = vec![copy_a.clone()];
        }
        assert_eq!(browse_install_entry(&state, Some(&local), id), Ok(copy_a.install_dir.clone()));
        assert_eq!(crate::offline_ui::cloud_review_install(&state, &local, id), Some(copy_a.install_dir.clone()));
        assert!(matches!(
            browse_row(&state, Some(&local), id, || act(|_, _, _| {})),
            Row::Button { key, icon, label: row_label, .. }
                if key == "cloud-browse-41" && icon == ui::icons::FOLDER && row_label == label
        ));

        // Offline local backup navigation stays available for a verified installed copy.
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(browse_install_entry(&state, Some(&local), id), Ok(copy_a.install_dir.clone()));
        assert!(matches!(
            browse_row(&state, Some(&local), id, || act(|_, _, _| {})),
            Row::Button { key, icon, .. } if key == "cloud-browse-41" && icon == ui::icons::FOLDER
        ));

        // Invalid app / unowned app remains unavailable.
        assert_eq!(browse_install_entry(&state, Some(&local), 0), Err(BrowseEntryBlock::Unavailable));
        assert_eq!(browse_install_entry(&state, Some(&local), 99), Err(BrowseEntryBlock::Unavailable));

        // Localized non-interactive reason check (zh-CN and fr).
        let empty_local = local::LocalState::default();
        let mut dup_local = local::LocalState::default();
        dup_local.games = vec![copy_a.clone(), copy_b.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            dup_local.installations = vec![copy_a, copy_b];
        }
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert!(matches!(
                browse_row(&state, Some(&empty_local), id, || panic!("no action")),
                Row::Info { value, .. } if value == "未安装"
            ));
            assert!(matches!(
                browse_row(&state, Some(&dup_local), id, || panic!("no action")),
                Row::Info { value, .. } if value == "检测到多个安装副本"
            ));
            assert!(matches!(
                browse_row(&state, None, id, || panic!("no action")),
                Row::Info { value, .. } if value == "尚未验证"
            ));
            assert!(matches!(
                browse_row(&state, Some(&empty_local), 99, || panic!("no action")),
                Row::Info { value, .. } if value == "云存档操作不可用"
            ));
        });
        crate::builtin::with_language(i18n::Lang::French, || {
            assert!(matches!(
                browse_row(&state, Some(&empty_local), id, || panic!("no action")),
                Row::Info { value, .. } if value == "Non installé"
            ));
            assert!(matches!(
                browse_row(&state, Some(&dup_local), id, || panic!("no action")),
                Row::Info { value, .. } if value == "Plusieurs installations détectées"
            ));
            assert!(matches!(
                browse_row(&state, None, id, || panic!("no action")),
                Row::Info { value, .. } if value == "Pas encore vérifié"
            ));
            assert!(matches!(
                browse_row(&state, Some(&empty_local), 99, || panic!("no action")),
                Row::Info { value, .. } if value == "Action Steam Cloud indisponible"
            ));
        });
    }

    #[test]
    fn w181_cloud_shows_real_policy_and_manual_screenshot_manager() {
        for allowed in [false, true] {
            let rows = rows_inner(&State::default(), false, allowed, !allowed, None, None, |_| false);
            assert!(matches!(rows.last(), Some(Row::Info { .. })));
            assert!(matches!(&rows[..3], [Row::Toggle { key, on, enabled:true, .. },
                Row::Toggle { key: auto, on: after, enabled:true, .. }, Row::Button { key: gallery, .. }]
                if key == "cloud-enable" && *on == allowed && auto == "cloud-manage-after-game" && *after != allowed
                    && gallery == "cloud-screenshots"));
        }
    }
    #[test]
    fn w39_cloud_busy_projection_never_builds_sync_or_review_action() {
        let key = CloudPendingKey { owner: 7, login_epoch: 2, connection: 3, read: 4 };
        let pending = CloudPendingReadout::Ready { key, apps: [41, 73].into_iter().collect() };
        let active = [41].into_iter().collect();
        let mut built = Vec::new();
        let (_, rows) = pending_readout(CloudConnection::Online, &pending, &active, |read, id| {
            built.push((read, id));
            act(|_, _, _| panic!("rendering never dispatches"))
        });
        assert_eq!(built, [(key, 73)]);
        assert!(matches!(&rows[0], Row::Info { value, .. } if value == t!("Syncing…")));
        let Row::Button { key: old, .. } = &rows[1] else { panic!("current quiet app needs a check row") };
        let next = CloudPendingReadout::Ready { key: CloudPendingKey { read: 5, ..key },
            apps: [73].into_iter().collect() };
        let (_, rows) = pending_readout(CloudConnection::Online, &next, &Default::default(), |_, _| act(|_, _, _| {}));
        assert!(matches!(&rows[0], Row::Button { key: new, .. } if old != new));
        assert!(matches!(game_row(true, true, 41, GameAction::Review(7), || panic!("busy review")),
            Row::Info { value, .. } if value == t!("Syncing…")));
        assert!(matches!(game_row(false, false, 41, GameAction::Review(7), || panic!("offline review")),
            Row::Info { value, .. } if value == t!("Reconnect to review")));
        assert!(matches!(game_row(true, true, 41, GameAction::Browse, || act(|_, _, _| {})),
            Row::Button { .. }), "read-only browse remains its own action");
    }

    #[test]
    fn w44_cloud_local_policy_rejects_stale_owner_or_epoch_offline() {
        let mut state = online_state(7, 8);
        let captured = Owner::current(&state).unwrap();
        state.apply(&Event::Link(client::Link::Offline));
        assert!(!state.online());
        assert!(captured.is_current(&state));

        for (owner, epoch) in [(7, 9), (9, 8)] {
            let mut replaced = online_state(owner, epoch);
            replaced.apply(&Event::Link(client::Link::Offline));
            assert!(!replaced.online());
            assert!(!captured.is_current(&replaced));
            assert!(Owner::current(&replaced).unwrap().is_current(&replaced));
        }
    }

    #[test]
    fn w52_m24h_retry_projection_never_replays_old_key_or_silent_attempt() {
        let owner = Owner { id: 7, epoch: 8 };
        let first = PresentedPage::observe(None, 10, 20, 30, owner).unwrap();
        let adjacent = PresentedPage::observe(Some(first), 11, 20, 30, owner).unwrap();
        assert_eq!(first.witness.sequence, adjacent.witness.sequence);
        let gap = PresentedPage::observe(Some(adjacent), 13, 20, 30, owner).unwrap();
        let returned = PresentedPage::observe(Some(PresentedPage { visible:false, ..gap }),
            13, 20, 30, owner).unwrap();
        let relogin = PresentedPage::observe(Some(returned), 14, 20, 30, Owner { epoch:9, ..owner }).unwrap();
        assert_ne!(first.witness.sequence, gap.witness.sequence);
        assert_ne!(gap.witness.sequence, returned.witness.sequence);
        assert_ne!(returned.witness.sequence, relogin.witness.sequence);
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 };
        let button_key = |page,progress| {
            let Row::Button { key, label, .. } = check_row(key, 41, page, progress, |_| act(|_,_,_|panic!("paint never submits"))) else {
                panic!("current retry must be actionable");
            };
            (key,label)
        };
        let (old_key,_) = button_key(first.witness,CheckProgress::Idle);
        let waiting=check_progress(81,10.,11.,false,None);
        assert_eq!(waiting.expected(),None);
        assert!(matches!(check_row(key,41,adjacent.witness,waiting,|_|panic!("pending has no action")),
            Row::Info {value,..} if value==t!("Waiting for confirmation")));
        assert!(matches!(check_progress(81,10.,45.,false,None),CheckProgress::Waiting {label,..} if label==t!("Not confirmed")));
        let rejected=check_progress(81,10.,45.,true,None);
        let (retry_key,retry_label)=button_key(adjacent.witness,rejected);
        assert!(retry_label.contains(t!("Retry")) && retry_label.contains(t!("Cloud action unavailable")));
        assert_ne!(retry_key,old_key);
        assert_eq!(rejected.expected(),Some(ExpectedCheck::Retry(81)));
        assert_ne!(button_key(returned.witness,rejected).0,retry_key);
        assert_ne!(button_key(returned.witness,check_progress(82,45.,46.,true,None)).0,
            button_key(returned.witness,rejected).0);
        let checked=check_progress(81,10.,12.,false,Some(&model::CloudReport::default()));
        assert_eq!(checked.expected(),Some(ExpectedCheck::Again(81)));
        assert_ne!(button_key(adjacent.witness,checked).0,retry_key);
        assert_eq!(changed_copy_progress(81,waiting).expected(),None);
        assert_eq!(changed_copy_progress(81,checked).expected(),Some(ExpectedCheck::Replace(81)));
        assert_ne!(button_key(adjacent.witness,changed_copy_progress(81,checked)).0,old_key);
        let malformed=check_progress(81,10.,12.,false,Some(&model::CloudReport {uploaded:1,..Default::default()}));
        assert!(matches!(malformed,CheckProgress::Review{..}));
        assert!(malformed.expected().is_none());
    }

    #[test]
    fn exact_pending_check_retry_keeps_typed_failure_without_claiming_success() {
        let checked = model::CloudReport::default();
        for (reason, issue) in [
            ("Steam Cloud disconnected during the check. Refresh after reconnecting.", CloudIssue::Interrupted),
            (CloudIssue::PermissionChanged.interruption_reason(), CloudIssue::PermissionChanged),
            (CloudIssue::SessionChanged.interruption_reason(), CloudIssue::SessionChanged),
            (CloudIssue::Cancelled.interruption_reason(), CloudIssue::Cancelled),
            ("Couldn't reach Steam Cloud: operation timed out", CloudIssue::Timeout),
            ("opaque synthetic failure", CloudIssue::Failed),
        ] {
            let report = model::CloudReport {
                app_id: 41,
                errors: vec![("synthetic save".into(), reason.into())],
                ..Default::default()
            };
            let expected = if issue == CloudIssue::Failed { t!("Check or sync failed") }
                else { crate::bigpicture::cloud_conflict::issue_reason(issue) };
            let progress = check_progress(81, 10., 12., false, Some(&report));
            assert_eq!(progress, CheckProgress::Retry { request: 81, label: expected }, "{issue:?}");
            assert_eq!(progress.expected(), Some(ExpectedCheck::Retry(81)));
            let rejected = check_progress(82, 10., 12., true, Some(&report));
            assert_eq!(rejected, CheckProgress::Retry { request: 82, label: t!("Cloud action unavailable") });
        }
        assert_eq!(check_progress(81, 10., 50., false, None).expected(), None);
        assert_eq!(check_progress(81, 10., 12., false, Some(&checked)), CheckProgress::Checked { request: 81 });
        let transferred = model::CloudReport { uploaded: 1, ..checked };
        assert_eq!(check_progress(81, 10., 12., false, Some(&transferred)).expected(), None);
    }

    #[test]
    fn m26s_disabled_policy_does_not_relabel_the_connection() {
        let mut state = online_state(7, 8);
        state.apply(&Event::Link(Link::Offline));
        for allowed in [false, true] {
            let rows = rows_inner(&state, false, allowed, false, None, None, |_| false);
            let Row::Toggle { on, enabled, note, .. } = &rows[0] else { panic!("cloud policy row") };
            assert_eq!(*on, allowed);
            assert!(!enabled);
            assert_eq!(note, &format!("{}: {}", t!("Cloud settings unavailable"), t!("Offline")));
        }
        assert_eq!(CloudConnection::from_links(Link::Offline, false).label(), t!("Offline"));
        assert_eq!(CloudConnection::from_links(Link::Online, false).label(), t!("Not yet verified"));
    }

    #[test]
    fn m26s_same_app_reconnect_retires_old_pending_connection_not_a_refresh() {
        use client::cloud::{CloudPendingPublication, CloudPendingPublicationState as P};
        let mut state = online_state(7, 8);
        let mut page = Receipts::default();
        let first = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 };
        let refresh = CloudPendingKey { read: 5, ..first };
        let send = |page: &mut Receipts, state: &mut State, key| {
            apply(page, state, Event::CloudPendingPaired(CloudPendingPublication { key, state: P::Loading }));
            apply(page, state, Event::CloudPendingPaired(CloudPendingPublication { key, state: P::Ready {
                pending: [41].into_iter().collect(), owned: [41].into_iter().collect(),
            } }));
        };
        send(&mut page, &mut state, first);
        send(&mut page, &mut state, refresh);
        assert!(same_pending_connection(first, page.pending.ready().unwrap().0));
        apply(&mut page, &mut state, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 3 }));
        apply(&mut page, &mut state, Event::Link(Link::Online));
        assert!(page.pending.ready().is_none());
        // State clears the admitted pending epoch on transport loss.
        apply(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 });
        let reconnected = CloudPendingKey { login_epoch: 9, connection: 4, read: 1, ..first };
        send(&mut page, &mut state, reconnected);
        assert!(!same_pending_connection(first, page.pending.ready().unwrap().0));
        send(&mut page, &mut state, refresh);
        let (key, apps) = page.pending.ready().unwrap();
        assert_eq!(key, reconnected);
        assert!(apps.contains(&41));
        assert!(!same_pending_connection(first, CloudPendingKey { login_epoch: 9, ..first }));
        assert!(!same_pending_connection(first, CloudPendingKey { owner: 11, ..first }));
    }

    #[test]
    fn m26s_only_current_review_receipt_can_show_low_space() {
        use model::RestoreSpace::{Measured, Unknown};
        let id = 41;
        let mut state = online_state(7, 8);
        let mut page = Receipts::default();
        let mut report = model::CloudReport {
            app_id: id, finished: 60, review: Some(Arc::new(())),
            conflicts: vec![model::CloudConflict { name: "fixture".into(), ..Default::default() }],
            ..Default::default()
        };
        let low = t!("Not enough disk space");
        for (space, expected) in [(Measured { required: 2, available: 1 }, Some(low)),
            (Measured { required: 2, available: 2 }, None), (Unknown, None)] {
            report.bind_restore_space(space);
            assert_eq!(low_space_label(&report), expected);
        }
        let space = Measured { required: 2, available: 1 };
        report.bind_restore_space(space);
        let progress = check_progress(72, 0., 1., false, Some(&report));
        assert_eq!(progress, CheckProgress::Review { request: 72, label: low });
        assert_eq!(progress.expected(), None, "space finding cannot submit any action");
        let mut stale = report.clone();
        stale.review = Some(Arc::new(()));
        assert_eq!(low_space_label(&stale), None);
        let malformed = model::CloudReport { uploaded: 1, ..report.clone() };
        assert_eq!(check_progress(72, 0., 1., false, Some(&malformed)),
            CheckProgress::Review { request: 72, label: t!("Not yet verified") });
        assert_eq!(low_space_label(&model::CloudReport { review_changed: true, ..report.clone() }), None);
        assert_eq!(low_space_label(&model::CloudReport { errors: vec![(String::new(), "fixture".into())],
            ..report.clone() }), None);

        apply(&mut page, &mut state, Event::CloudSyncing { app_id: id });
        apply(&mut page, &mut state, Event::CloudReport { report, held_launch: None });
        let turn = state.cloud_readout_stamp(id).unwrap().turn;
        assert_eq!(current_low_space(&state, id, turn), Some(low));
        assert_eq!(current_low_space(&state, id, turn + 1), None);
        assert_eq!(current_low_space(&state, id + 1, turn), None);
        apply(&mut page, &mut state, Event::CloudSyncing { app_id: id });
        assert_eq!(current_low_space(&state, id, turn), None);
        apply(&mut page, &mut state, Event::Link(Link::Offline));
        assert_eq!(current_low_space(&state, id, turn), None);
    }

    #[test]
    fn w53_cloud_history_held_success_is_not_empty_and_never_claims_new_transfer() {
        use std::collections::BTreeSet;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let mut state = online_state(7, 8);
                let mut page = Receipts::default();
                let a = 41;
                let b = 73;
                let begin = |app_id| Event::CloudSyncing { app_id };
                let finish = |app_id, finished, uploaded, failed| Event::CloudReport {
                    held_launch: None,
                    report: model::CloudReport { app_id, finished, uploaded,
                        errors: if failed { vec![(String::new(), "synthetic".into())] } else { vec![] },
                        ..Default::default() },
                };
                let values = |page: &Receipts, active: BTreeSet<AppId>,
                    attempts: BTreeMap<AppId, (CheckProgress, u64)>, hold| {
                    let [last, transfer] = history_rows(page, hold, &active, &attempts, 200, |_, _| None);
                    let Row::Info { label, value: last } = last else { panic!("history gained an action") };
                    assert_eq!(label, t!("Last cloud operation"));
                    let Row::Info { label, value: transfer } = transfer else { panic!("history gained an action") };
                    assert_eq!(label, t!("Last successful file transfer"));
                    (last, transfer)
                };
                let shown = |reason: &str| format!("{reason} · {}", t!("App {id}", id = a));
                let empty = t!("No verified transfer in this session");
                assert_eq!(values(&page, BTreeSet::new(), BTreeMap::new(), None).1, empty);
                // A Checked receipt is not a file transfer.
                apply(&mut page, &mut state, begin(a));
                apply(&mut page, &mut state, finish(a, 99, 0, false));
                assert!(page.last_transfer.is_none());
                assert_eq!(values(&page, BTreeSet::new(), BTreeMap::new(), None).1, empty);
                apply(&mut page, &mut state, begin(a));
                apply(&mut page, &mut state, finish(a, 100, 1, false));
                let old = page.last_transfer.unwrap();
                let original = values(&page, BTreeSet::new(), BTreeMap::new(), None).1;
                assert_ne!(original, empty);
                assert_ne!(original, t!("App {id}", id = a), "the valid timestamp is visible");
                // B's unrelated activity never masks A's existing success.
                apply(&mut page, &mut state, begin(b));
                assert_eq!(values(&page, page.active_games(true, [], |id| state.cloud_pending_readout_stamp(id).map(|s| s.turn)), BTreeMap::new(), None).1, original);
                apply(&mut page, &mut state, finish(b, 101, 0, false));
                assert_eq!(page.last_transfer, Some(old));

                let waiting = CheckProgress::Waiting { request: 1, label: t!("Waiting for confirmation") };
                let retry = CheckProgress::Retry { request: 1, label: t!("Not confirmed") };
                let attempts = |p| BTreeMap::from([(a, (p, old.2))]);
                assert_eq!(values(&page, BTreeSet::new(), attempts(waiting), None).1,
                    shown(t!("Waiting for confirmation")));
                apply(&mut page, &mut state, begin(a));
                assert_eq!(values(&page, page.active_games(true, [], |id| state.cloud_pending_readout_stamp(id).map(|s| s.turn)), attempts(waiting), None).1,
                    shown(t!("Syncing…")));
                apply(&mut page, &mut state, finish(a, 102, 0, true));
                let (last, transfer) = values(&page, BTreeSet::new(), attempts(retry), None);
                assert_eq!(page.last.map(|(_, _, result, _)| result), Some(CloudRunResult::Failed));
                let failure = page.last_issue.map(crate::bigpicture::cloud_conflict::issue_reason)
                    .unwrap_or_else(|| t!("Check or sync failed"));
                assert!(last.contains(failure));
                assert_eq!(transfer, shown(t!("Not confirmed")));
                assert_eq!(page.last_transfer, Some(old), "failure must not become a success");
                // A new attempt's progress must not erase the previous paired error
                // while the attempt is enqueued or active. It still suppresses the old
                // successful-transfer timestamp independently.
                let failed_turn = page.last.unwrap().3;
                let waiting_after_error = || BTreeMap::from([(a, (waiting, failed_turn))]);
                assert_eq!(values(&page, BTreeSet::new(), waiting_after_error(), None),
                    (last.clone(), shown(t!("Waiting for confirmation"))));
                apply(&mut page, &mut state, begin(a));
                let busy = page.active_games(true, [], |id| state.cloud_pending_readout_stamp(id).map(|s| s.turn));
                assert_eq!(busy, BTreeSet::from([a]));
                assert_eq!(values(&page, busy, waiting_after_error(), None),
                    (last.clone(), shown(t!("Syncing…"))));
                // Global link holds take priority over both historical rows.
                let hold = t!("Reconnect to review");
                assert_eq!(values(&page, BTreeSet::from([a]), waiting_after_error(), Some(hold)),
                    (hold.to_owned(), hold.to_owned()));

                // The newer same-app paired transfer supersedes the old attempt.
                apply(&mut page, &mut state, finish(a, 103, 1, false));
                assert!(!values(&page, BTreeSet::new(), waiting_after_error(), None).0.contains(failure));
                assert!(page.last_transfer.unwrap().2 > old.2);
                assert_eq!(values(&page, BTreeSet::new(), attempts(retry), None).1,
                    values(&page, BTreeSet::new(), BTreeMap::new(), None).1);
                // Unknown times never produce invented timestamps.
                for stamp in [0, 201] {
                    let no_time = Receipts { last_transfer: Some((a, stamp, old.2)), ..Receipts::default() };
                    assert_eq!(values(&no_time, BTreeSet::new(), BTreeMap::new(), None).1,
                        t!("App {id}", id = a));
                    assert_eq!(values(&no_time, BTreeSet::from([a]), BTreeMap::new(), None).1,
                        shown(t!("Syncing…")));
                }
                let (_, retired) = page.clone().for_display(Link::Offline, false);
                assert!(retired.last_transfer.is_none());
                assert_eq!(values(&retired, BTreeSet::new(), BTreeMap::new(), Some(t!("Reconnect to review"))).1,
                    t!("Reconnect to review"));
                let mut root = 1;
                let mut connection = Arc::new(());
                assert!(observe_root_generation(&mut root, 2, &mut connection, &mut page));
                assert_eq!(values(&page, BTreeSet::new(), BTreeMap::new(), None).1, empty);
                let owner = Owner::current(&state).unwrap();
                assert!(!keeps_connection((owner, true), (Owner { epoch: 9, ..owner }, true), true, false));
                assert!(!keeps_connection((owner, true), (Owner { id: 9, ..owner }, true), true, false));
                let cold = rows_inner(&State::default(), false, false, false, None, None, |_| false);
                assert!(!cold.iter().any(|r| matches!(r, Row::Info { label, .. }
                    if label == t!("Last successful file transfer"))));
            });
        }
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn m46n_unlisted_app_keeps_exact_check_receipt_during_queue_refresh() {
        use client::cloud::{CloudPendingPublication as Publication, CloudPendingPublicationState as P};

        let id = 41;
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let next = CloudPendingKey { read: 2, ..key };
        let mut state = online_state(key.owner, key.login_epoch);
        let mut receipts = Receipts::default();
        let fixture = tempfile::tempdir().unwrap();
        let source = client::CloudReportSource::capture(7, 8, id, fixture.path()).unwrap();
        let attempt = CheckAttempt {
            visit: AttemptScope { owner: Owner::current(&state).unwrap(), view: None,
                connection: Arc::new(()), root_generation: 1 },
            pending: key, source: source.clone(), request: Some(81), sequence: 1, since: 10.0,
            prior_turn: observed_app_turn(&state, id),
        };
        for (key, state_of_queue) in [
            (key, P::Loading),
            (key, P::Ready { pending: [id].into_iter().collect(), owned: [id].into_iter().collect() }),
            (next, P::Loading),
        ] {
            apply(&mut receipts, &mut state, Event::CloudPendingPaired(Publication { key, state: state_of_queue }));
        }
        assert!(matches!(receipts.pending, CloudPendingReadout::Loading));
        let display = |r: &Receipts, s: &State, busy| unlisted_check_row(&r.pending, id, busy, attempt.progress(s, 11.0));
        assert!(matches!(display(&receipts, &state, false), Some(Row::Info { value, .. })
            if value == t!("Waiting for confirmation")));
        let settle = |state: &mut State, receipts: &mut Receipts, request, read| {
            let report = model::CloudReport { app_id: id, ..Default::default() };
            for event in [
                Event::CloudSyncing { app_id: id },
                Event::CloudQuotaReadStarted { owner: key.owner, epoch: key.login_epoch, app_id: id, read },
                Event::CloudReport { report: report.clone(), held_launch: None },
                Event::CloudSourceRead { source: source.clone(), read, request: Some(request), report },
            ] { apply(receipts, state, event); }
        };
        settle(&mut state, &mut receipts, 82, 1);
        assert!(matches!(display(&receipts, &state, false), Some(Row::Info { value, .. })
            if value == t!("Waiting for confirmation")), "a different request never settles the pending check");

        settle(&mut state, &mut receipts, 81, 2);
        assert!(matches!(display(&receipts, &state, true), Some(Row::Info { value, .. })
            if value == t!("Syncing…")), "live busy evidence still takes precedence");
        assert!(matches!(display(&receipts, &state, false), Some(Row::Info { label, value })
            if label == t!("Check pending saves: App {id}", id = id) && value == t!("Checked; no transfer")));

        for (key, state_of_queue) in [
            (next, P::Ready { pending: Default::default(), owned: [id].into_iter().collect() }),
            (CloudPendingKey { read: 3, ..key }, P::Loading),
            (CloudPendingKey { read: 3, ..key }, P::Ready {
                pending: [id].into_iter().collect(), owned: [id].into_iter().collect(),
            }),
        ] {
            apply(&mut receipts, &mut state, Event::CloudPendingPaired(Publication { key, state: state_of_queue }));
            let (_, listed) = pending_readout_rows(CloudConnection::Online, &receipts.pending, &Default::default(),
                |_, app, _| { assert_eq!(app, id); info("listed", "once") });
            if listed.is_empty() {
                assert!(matches!(display(&receipts, &state, false), Some(Row::Info { value, .. })
                    if value == t!("Checked; no transfer")));
            } else {
                assert_eq!(listed.len(), 1);
                assert!(display(&receipts, &state, false).is_none(), "Ready must not duplicate the normal row");
            }
        }
    }

    #[test]
    fn m25n_new_same_app_receipt_beats_an_old_check_caption_without_releasing_retry() {
        let mut state = online_state(7, 8);
        let mut page = Receipts::default();
        let app_id = 41;
        let begin = |app_id| Event::CloudSyncing { app_id };
        let result = |app_id, finished| Event::CloudReport {
            held_launch: None,
            report: model::CloudReport { app_id, finished, uploaded: 1, ..Default::default() },
        };

        apply(&mut page, &mut state, begin(app_id));
        apply(&mut page, &mut state, result(app_id, 100));
        let old = page.last_transfer.unwrap();
        let floor = observed_app_turn(&state, app_id);
        assert_eq!(old, (app_id, 100, floor));
        let stale = check_progress(71, 1., 32., false, None);
        let cached_attempt = Some((stale, floor));
        assert_eq!(history_hold_reason(false, old.2, cached_attempt), Some(t!("Not confirmed")));
        assert_eq!(history_hold_reason(false, old.2, None), None);
        apply(&mut page, &mut state, begin(73));
        apply(&mut page, &mut state, result(73, 101));
        assert_eq!(observed_app_turn(&state, app_id), floor);

        apply(&mut page, &mut state, begin(app_id));
        assert_eq!(history_hold_reason(true, old.2, cached_attempt), Some(t!("Syncing…")));
        apply(&mut page, &mut state, result(app_id, 102));
        let new = page.last_transfer.unwrap();
        assert_eq!((new.0, new.1), (app_id, 102));
        assert!(new.2 > floor);
        assert_eq!(page.last, Some((app_id, 102, CloudRunResult::Transferred, new.2)));
        for projected in [stale, check_progress(71, 1., 32., true, None)] {
            assert_eq!(history_hold_reason(false, new.2, Some((projected, floor))), None);
        }
        assert_eq!(stale.expected(), None, "new app receipt is not authority to retry the old check");
    }

    #[test]
    fn w39_cloud_device_toggle_never_reverses_newer_value_or_replays_old_edge() {
        for shown in [false, true] {
            let mut actual = shown;
            assert!(apply_visible_bool(&mut actual, shown));
            assert_eq!(actual, !shown);
            assert!(!apply_visible_bool(&mut actual, shown));
            assert_eq!(actual, !shown);
        }
        assert_eq!(prior_check(false, false), PriorCheck::Waiting);
        assert_eq!(prior_check(true, false), PriorCheck::Rejected);
        assert_eq!(prior_check(false, true), PriorCheck::Finished);
        assert_eq!(prior_check(true, true), PriorCheck::Rejected);
        assert_eq!(waiting_check_label(12.0, 10.0), t!("Waiting for confirmation"));
        assert_eq!(waiting_check_label(40.0, 10.0), t!("Not confirmed"));
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_same_path_replacement_retires_check_space_and_review_button() {
        let id = 41;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("game");
        std::fs::create_dir(&dir).unwrap();
        let source = client::CloudReportSource::capture(7, 8, id, &dir).unwrap();
        let mut state = online_state(7, 8);
        state.apps = Some([(id, model::OwnedApp { app_id: id, name: "Game".into(),
            cloud: Some(Default::default()), ..Default::default() })].into());
        let mut report = model::CloudReport { app_id: id, review: Some(Arc::new(())),
            conflicts: vec![model::CloudConflict { name: "slot".into(), ..Default::default() }],
            ..Default::default() };
        report.bind_restore_space(model::RestoreSpace::Measured { required: 768, available: 510 });
        state.apply(&Event::CloudSyncing { app_id: id });
        state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 8, app_id: id, read: 1 });
        state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 8, app_id: id,
            report: report.review.clone().unwrap(), origin: None });
        state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
        state.apply(&Event::CloudSourceRead { source: source.clone(), read: 1, request: Some(2), report: report.clone() });
        let turn = state.cloud_readout_stamp(id).unwrap().turn;
        let mut local = local::LocalState::default();
        local.games.push(model::InstalledGame { app_id: id, name: "Game".into(), install_dir: dir.clone(),
            library: tmp.path().to_owned(), size_on_disk: 0, last_updated: None, last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: model::InstallState::Installed });
        let checked = CheckProgress::Checked { request: 2 };
        assert_eq!(project_copy_progress(&source, Some(&dir), 2, checked), checked);
        assert!(review_source_current(&state, id, &dir, &report));
        assert!(current_low_space_for_copy(&state, Some(&local), id, turn, None).is_some());

        // Preserve the old object separately; this is a different directory at the same spelling.
        let replacement = tmp.path().join("new-game");
        #[cfg(windows)]
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::fs::create_dir(&replacement).unwrap();
        std::fs::rename(&dir, tmp.path().join("retained-game")).unwrap();
        std::fs::rename(replacement, &dir).unwrap();
        assert_eq!(project_copy_progress(&source, Some(&dir), 2, checked), CheckProgress::NewCopy { request: 2 });
        assert!(current_low_space_for_copy(&state, Some(&local), id, turn, None).is_none());
        let current = review_source_current(&state, id, &dir, &report);
        assert!(!current);
        assert!(matches!(review_conflict_row(true, false, id, Some(turn), current, None,
            |_| panic!("no action for retired copy")), Row::Info { value, .. } if value == t!("Cloud action unavailable")));
    }

    #[test]
    fn m42i_large_space_uses_exact_bytes_and_a_localized_neutral_label() {
        use model::RestoreSpace::{Measured, Unknown};

        // Both numbers round to the same human-readable size. The read-only
        // status must still distinguish a one-byte deficit from an exact fit.
        let required = (1u64 << 60) + 257;
        for (lang, shortage, conflicts) in [
            (i18n::Lang::English, "Not enough disk space", "Conflicts found"),
            (i18n::Lang::SimplifiedChinese, "磁盘空间不足", "发现冲突"),
        ] {
            crate::builtin::with_language(lang, || {
                for (space, label) in [
                    (Measured { required, available: required - 1 }, shortage),
                    (Measured { required, available: required }, conflicts),
                    (Unknown, conflicts),
                ] {
                    let mut report = model::CloudReport {
                        app_id: 41,
                        review: Some(Arc::new(())),
                        conflicts: vec![model::CloudConflict { name: "synthetic.sav".into(), ..Default::default() }],
                        ..Default::default()
                    };
                    report.bind_restore_space(space);
                    let progress = check_progress(72, 0., 1., false, Some(&report));
                    assert_eq!(progress, CheckProgress::Review { request: 72, label });
                    assert_eq!(progress.expected(), None, "space status must never construct a transfer action");
                }
            });
        }
    }

    #[test]
    fn w52_m28e_cross_volume_late_low_space_degrades_without_auto_action_or_wrong_drive_claim() {
        use model::RestoreSpace::{Measured, Unknown};

        let id = 41;
        let mut state = online_state(7, 8);
        let mut app = model::OwnedApp { app_id: id, name: "合成云存档测试".into(), ..Default::default() };
        app.cloud = Some(Default::default());
        state.apps = Some([(id, app)].into());
        let mut page = Receipts::default();

        // Sub-1KB shortage on a current live receipt is surfaced, while exact fit and Unknown are not.
        let mut report = model::CloudReport {
            app_id: id,
            finished: 60,
            review: Some(Arc::new(())),
            conflicts: vec![model::CloudConflict {
                name: "slot.sav".into(),
                local_time: 1_767_225_600,
                cloud_time: 1_767_225_600,
                local_size: 512,
                cloud_size: 768,
            }],
            ..Default::default()
        };
        report.bind_restore_space(Measured { required: 768, available: 512 });
        assert_eq!(low_space_label(&report), Some(t!("Not enough disk space")));
        let mut exact = report.clone();
        exact.bind_restore_space(Measured { required: 768, available: 768 });
        assert_eq!(low_space_label(&exact), None);
        let mut unknown = report.clone();
        unknown.bind_restore_space(Unknown);
        assert_eq!(low_space_label(&unknown), None);

        apply(&mut page, &mut state, Event::CloudSyncing { app_id: id });
        apply(&mut page, &mut state, Event::CloudReport { report, held_launch: None });
        let turn = state.cloud_readout_stamp(id).unwrap().turn;

        // With a unique installed copy and no copy switch, low-space readout applies.
        let mut local = local::LocalState::default();
        let copy = model::InstalledGame {
            app_id: id,
            name: "合成云存档测试".into(),
            install_dir: "fixture/vol-a/game".into(),
            library: "fixture/vol-a".into(),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        local.installations.push(copy.clone());
        local.games.push(copy.clone());
        assert_eq!(
            current_low_space_for_copy(&state, Some(&local), id, turn, Some(CheckProgress::Idle)),
            if client::STANDALONE_ARM { None } else { Some(t!("Not enough disk space")) }
        );

        assert_eq!(current_low_space_for_copy(&state, None, id, turn, None), None);

        // Cross-volume late reply: if the installed copy switched (NewCopy), do not attribute
        // the old volume's shortage to the new drive and degrade the review row to read-only.
        let switched = Some(CheckProgress::NewCopy { request: 9 });
        assert_eq!(current_low_space_for_copy(&state, Some(&local), id, turn, switched), None);
        assert!(matches!(
            review_conflict_row(true, false, id, Some(turn), true, switched, |_| panic!("stale cross-volume review must not build an action")),
            Row::Info { value, .. } if value == t!("Not yet verified")
        ));

        // Multiple copies across volumes (Internal + SD card) or missing install also degrade safely.
        let mut sd_copy = copy;
        sd_copy.library = "fixture/vol-b".into();
        sd_copy.install_dir = "fixture/vol-b/game".into();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        local.installations.push(sd_copy.clone());
        local.games.push(sd_copy);
        assert_eq!(current_low_space_for_copy(&state, Some(&local), id, turn, Some(CheckProgress::Idle)), None);
        assert!(matches!(
            review_conflict_row(true, false, id, Some(turn), false, Some(CheckProgress::Idle), |_| panic!("ambiguous install must not build an action")),
            Row::Info { value, .. } if value == t!("Cloud action unavailable")
        ));

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(
                low_space_label(state.cloud.get(&id).unwrap()),
                Some("磁盘空间不足")
            );
            assert!(matches!(
                review_conflict_row(true, false, id, Some(turn), true, switched, |_| panic!("no action")),
                Row::Info { value, .. } if value == "尚未验证"
            ));
            assert!(matches!(
                review_conflict_row(true, false, id, Some(turn), false, Some(CheckProgress::Idle), |_| panic!("no action")),
                Row::Info { value, .. } if value == "云存档操作不可用"
            ));
        });
    }

    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    #[test]
    fn w53_m30zj_inplace_replacement_advances_replace_click_and_rejects_gap_mutation() {
        use client::cloud::{CloudPendingPublication, CloudPendingPublicationState as P};

        let id = 41;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("game");
        std::fs::create_dir(&dir).unwrap();

        let mut state = online_state(7, 8);
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        state.apply(&Event::CloudPendingPaired(CloudPendingPublication { key, state: P::Loading }));
        state.apply(&Event::CloudPendingPaired(CloudPendingPublication {
            key,
            state: P::Ready { pending: [id].into_iter().collect(), owned: [id].into_iter().collect() },
        }));
        assert!(crate::offline_ui::owns_pending_save(&state, key, id));

        let ctx = egui::Context::default();
        let owner = Owner::current(&state).unwrap();
        let page = PresentedPage::observe(None, 10, 20, 30, owner).unwrap().witness;
        let scope = AttemptScope { owner, view: None, connection: Arc::new(()), root_generation: 1 };
        let capture_real = |path: &std::path::Path| client::CloudReportSource::capture(7, 8, id, path);
        let settle = |state: &mut State, source: &client::CloudReportSource, read: u64, request: u64| {
            let report = model::CloudReport { app_id: id, ..Default::default() };
            state.apply(&Event::CloudSyncing { app_id: id });
            state.apply(&Event::CloudQuotaReadStarted { owner: 7, epoch: 8, app_id: id, read });
            state.apply(&Event::CloudReport { report: report.clone(), held_launch: None });
            state.apply(&Event::CloudSourceRead { source: source.clone(), read, request: Some(request), report });
        };
        let replace_inplace = |retained: &str, fresh: &str| {
            let replacement = tmp.path().join(fresh);
            #[cfg(windows)]
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::fs::create_dir(&replacement).unwrap();
            std::fs::rename(&dir, tmp.path().join(retained)).unwrap();
            std::fs::rename(replacement, &dir).unwrap();
        };

        // 1. Initial check captures v1 and settles as Checked.
        let mut dispatched = Vec::new();
        let msg = check_exact_copy_with(
            &scope, &state, 10.0, &ctx, id, &dir, key,
            CheckClick { page, expected: ExpectedCheck::New },
            capture_real,
            |source| { dispatched.push(source); Some(101) },
        );
        assert_eq!(msg, t!("Waiting for confirmation"));
        assert_eq!(dispatched.len(), 1);
        let source_v1 = dispatched[0].clone();
        settle(&mut state, &source_v1, 1, 101);
        let first = attempts_for(&ctx, &scope, Some(key)).remove(&id).unwrap();
        assert_eq!(first.progress(&state, 11.0), CheckProgress::Checked { request: first.sequence });

        // 2. In-place same-path replacement retires source_v1; UI presents Replace(seq).
        replace_inplace("retained-v1", "new-v2");
        assert!(!source_v1.still_current());
        assert_eq!(
            project_copy_progress(&first.source, Some(&dir), first.sequence, first.progress(&state, 12.0)),
            CheckProgress::NewCopy { request: first.sequence }
        );

        // Clicking a stale Again(seq) edge after in-place replacement is rejected before dispatch.
        let stale_msg = check_exact_copy_with(
            &scope, &state, 12.0, &ctx, id, &dir, key,
            CheckClick { page, expected: ExpectedCheck::Again(first.sequence) },
            capture_real,
            |_| panic!("stale Again edge must not dispatch after in-place replacement"),
        );
        assert_eq!(stale_msg, t!("Cloud action unavailable. Check the account, connection and installed copy."));

        // Clicking the presented Replace(seq) edge dispatches against the new exact copy v2.
        let replace_msg = check_exact_copy_with(
            &scope, &state, 13.0, &ctx, id, &dir, key,
            CheckClick { page, expected: ExpectedCheck::Replace(first.sequence) },
            capture_real,
            |source| { dispatched.push(source); Some(102) },
        );
        assert_eq!(replace_msg, t!("Waiting for confirmation"));
        assert_eq!(dispatched.len(), 2);
        let source_v2 = dispatched[1].clone();
        assert_ne!(source_v2, source_v1);
        assert_eq!(source_v2.install_dir(), dir.as_path());
        assert!(source_v2.still_current());
        settle(&mut state, &source_v2, 2, 102);
        let second = attempts_for(&ctx, &scope, Some(key)).remove(&id).unwrap();
        assert_eq!(second.source, source_v2);
        assert_eq!(second.progress(&state, 14.0), CheckProgress::Checked { request: second.sequence });

        // 3. Click-gap TOCTOU mutation: v2 is still current when offered is computed for
        // Again(seq), then the directory is replaced in-place before capture runs. Must refuse
        // locally and record request=None on v3 without dispatching.
        let gap_msg = check_exact_copy_with(
            &scope, &state, 15.0, &ctx, id, &dir, key,
            CheckClick { page, expected: ExpectedCheck::Again(second.sequence) },
            |path| {
                replace_inplace("retained-v2", "new-v3");
                client::CloudReportSource::capture(7, 8, id, path)
            },
            |_| panic!("click-gap same-path birth mutation must not dispatch"),
        );
        assert_eq!(gap_msg, t!("Cloud action unavailable. Check the account, connection and installed copy."));
        let refused = attempts_for(&ctx, &scope, Some(key)).remove(&id).unwrap();
        assert_eq!(refused.request, None);
        assert_ne!(refused.source, source_v2);
        assert_eq!(refused.source.install_dir(), dir.as_path());
        assert!(refused.source.still_current());
        assert_eq!(
            refused.progress(&state, 16.0),
            CheckProgress::Retry { request: refused.sequence, label: t!("Cloud action unavailable") }
        );
    }

    #[test]
    fn w53_m30zj_metadata_gating_and_blocking_states_suppress_check_and_review_buttons() {
        let id = 41;
        let mut state = online_state(7, 8);
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let ctx = egui::Context::default();
        let owner = Owner::current(&state).unwrap();
        let page = PresentedPage::observe(None, 10, 20, 30, owner).unwrap().witness;
        let make_copy = |library: &str, dir: &str, install_state| model::InstalledGame {
            app_id: id,
            name: "Synthetic Cloud Title".into(),
            install_dir: dir.into(),
            library: library.into(),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: install_state,
        };
        let copy_a = make_copy("fixture/vol-a", "fixture/vol-a/game", model::InstallState::Installed);
        let copy_b = make_copy("fixture/vol-b", "fixture/vol-b/game", model::InstallState::Installed);
        let mut local = local::LocalState::default();
        local.games = vec![copy_a.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.installations = vec![copy_a.clone()];
        }

        // 1. Metadata not ready (state.apps == None) degrades Check pending saves to Not yet verified.
        assert!(state.apps.is_none());
        for (lang, expected) in [
            (i18n::Lang::English, "Not yet verified"),
            (i18n::Lang::SimplifiedChinese, "尚未验证"),
        ] {
            crate::builtin::with_language(lang, || {
                let row = pending_check_row(
                    &state, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                    |_, _| panic!("state.apps == None must not construct a check button"),
                );
                assert!(matches!(row, Row::Info { value, .. } if value == expected));
            });
        }

        // Populate owned Cloud app metadata and verify install classifications match browse_install_entry.
        let mut app = model::OwnedApp { app_id: id, name: "Synthetic Cloud Title".into(), ..Default::default() };
        app.cloud = Some(Default::default());
        state.apps = Some([(id, app)].into());

        // local == None -> Not yet verified.
        assert!(matches!(
            pending_check_row(&state, None, Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| panic!("missing local state must not construct a check button")),
            Row::Info { value, .. } if value == t!("Not yet verified")
        ));

        // ARM64 incomplete_scans non-empty -> Not yet verified (en/sc).
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            local.incomplete_scans.push("fixture/vol-sd".into());
            for (lang, expected) in [
                (i18n::Lang::English, "Not yet verified"),
                (i18n::Lang::SimplifiedChinese, "尚未验证"),
            ] {
                crate::builtin::with_language(lang, || {
                    let row = pending_check_row(
                        &state, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                        |_, _| panic!("incomplete_scans must not construct a check button"),
                    );
                    assert!(matches!(row, Row::Info { value, .. } if value == expected));
                });
            }
            local.incomplete_scans.clear();
        }

        // 0 copies -> Not installed; 2 copies -> Multiple installations; unowned -> Cloud action unavailable.
        let empty_local = local::LocalState::default();
        assert!(matches!(
            pending_check_row(&state, Some(&empty_local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| panic!("uninstalled app must not construct a check button")),
            Row::Info { value, .. } if value == t!("Not installed")
        ));
        let mut dup_local = local::LocalState::default();
        dup_local.games = vec![copy_a.clone(), copy_b.clone()];
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            dup_local.installations = vec![copy_a.clone(), copy_b];
        }
        assert!(matches!(
            pending_check_row(&state, Some(&dup_local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| panic!("multiple copies must not construct a check button")),
            Row::Info { value, .. } if value == t!("Multiple installations")
        ));
        assert!(matches!(
            pending_check_row(&state, Some(&local), Some((&ctx, page)), key, 99, false, true, CheckProgress::Idle,
                |_, _| panic!("unowned app must not construct a check button")),
            Row::Info { value, .. } if value == t!("Cloud action unavailable")
        ));

        // 2. Establish a valid conflict turn and verify idle Check & Review both construct buttons.
        let token = Arc::new(());
        state.apply(&Event::CloudSyncing { app_id: id });
        state.apply(&Event::CloudReviewOrigin { owner: 7, epoch: 8, app_id: id, report: token.clone(), origin: None });
        state.apply(&Event::CloudReport {
            held_launch: None,
            report: model::CloudReport {
                app_id: id,
                finished: 100,
                review: Some(token),
                conflicts: vec![model::CloudConflict { name: "slot.sav".into(), ..Default::default() }],
                ..Default::default()
            },
        });
        let turn = state.cloud_readout_stamp(id).unwrap().turn;
        // This blocking-state fixture supplies only the isolated source read boundary.
        // The actual ownership, paired turn/origin and inventory gates still run.
        let current_fixture = |_: &State, app: AppId, dir: &std::path::Path, _: &model::CloudReport|
            app == id && dir == copy_a.install_dir.as_path();
        assert!(matches!(
            pending_check_row(&state, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| act(|_, _, _| {})),
            Row::Button { key: btn_key, .. } if is_presented_check_key(&btn_key)
        ));
        assert!(matches!(
            review_conflict_row_for_state(&state, Some(&local), true, false, true, id, Some(turn), None, current_fixture, |_| act(|_, _, _| {})),
            Row::Button { key: btn_key, .. } if btn_key == format!("cloud-review-{id}-{turn}")
        ));

        // Unrelated app launching/playing does not block this app.
        state.launching = Some(id + 1);
        assert!(matches!(
            pending_check_row(&state, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| act(|_, _, _| {})),
            Row::Button { .. }
        ));
        assert!(matches!(
            review_conflict_row_for_state(&state, Some(&local), true, false, true, id, Some(turn), None, current_fixture, |_| act(|_, _, _| {})),
            Row::Button { .. }
        ));
        state.launching = None;
        state.playing = Some(id + 1);
        assert!(matches!(
            pending_check_row(&state, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                |_, _| act(|_, _, _| {})),
            Row::Button { .. }
        ));
        state.playing = None;

        // 3. Blocking states (launching / playing / restoring / cloud_syncing) degrade both Check and
        // Review rows to non-interactive Row::Info without constructing buttons (en & sc).
        for (mode, en, sc) in [
            (0u8, "Launching…", "正在启动…"),
            (1u8, "Running", "运行中"),
            (2u8, "Restoring…", "正在恢复…"),
            (3u8, "Syncing…", "正在同步…"),
        ] {
            let mut blocked = state.clone();
            match mode {
                0 => blocked.launching = Some(id),
                1 => blocked.playing = Some(id),
                2 => blocked.restoring = Some(client::state::RestoreProgress {
                    app_id: 999, name: "Synthetic Backup".into(), done_bytes: 1, total_bytes: 2,
                }),
                _ => { blocked.cloud_syncing.insert(id); }
            }
            for (lang, expected) in [(i18n::Lang::English, en), (i18n::Lang::SimplifiedChinese, sc)] {
                crate::builtin::with_language(lang, || {
                    let check = pending_check_row(
                        &blocked, Some(&local), Some((&ctx, page)), key, id, false, true, CheckProgress::Idle,
                        |_, _| panic!("blocking state must not construct a check button"),
                    );
                    assert!(matches!(check, Row::Info { value, .. } if value == expected));
                    let review = review_conflict_row_for_state(
                        &blocked, None, true, false, true, id, Some(turn), None, review_source_current,
                        |_| panic!("blocking state must not construct a review button"),
                    );
                    assert!(matches!(review, Row::Info { value, .. } if value == expected));
                });
            }
        }
    }

    #[test]
    fn w53_m30zj_root_generation_change_retires_overview_receipts_and_check_attempts() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 };
        let mut root_generation = 1u64;
        let mut connection = Arc::new(());
        let old_connection = connection.clone();
        let mut receipts = Receipts {
            pending: CloudPendingReadout::Ready { key, apps: [41].into_iter().collect() },
            pending_retry: None,
            report_turns: BTreeMap::new(),
            working: [(41, 1)].into_iter().collect(),
            conflicts: [(42, Some(2))].into_iter().collect(),
            last: Some((43, 100, CloudRunResult::Failed, 3)),
            last_issue: Some(CloudIssue::PermissionChanged),
            last_transfer: Some((44, 90, 4)),
        };

        // Unchanged root generation is a no-op and preserves connection + receipts.
        assert!(!observe_root_generation(&mut root_generation, 1, &mut connection, &mut receipts));
        assert!(Arc::ptr_eq(&old_connection, &connection));
        assert_eq!(receipts.working.len(), 1);
        assert_eq!(receipts.conflicts.len(), 1);
        assert!(receipts.last.is_some() && receipts.last_issue.is_some() && receipts.last_transfer.is_some());

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (ctx, tmp, old_scope) = {
            let ctx = egui::Context::default();
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("game");
            std::fs::create_dir(&dir).unwrap();
            let source = client::CloudReportSource::capture(7, 8, 41, &dir).unwrap();
            let old_scope = AttemptScope {
                owner: Owner { id: 7, epoch: 8 },
                view: None,
                connection: connection.clone(),
                root_generation,
            };
            record_attempt(&ctx, &old_scope, 41, CheckAttempt {
                visit: old_scope.clone(),
                source,
                pending: key,
                request: Some(55),
                sequence: 1,
                since: 10.0,
                prior_turn: 0,
            });
            assert!(attempts_for(&ctx, &old_scope, Some(key)).contains_key(&41));
            (ctx, tmp, old_scope)
        };

        // Advancing root_generation rotates connection and clears old-root receipts while keeping pending.
        assert!(observe_root_generation(&mut root_generation, 2, &mut connection, &mut receipts));
        assert_eq!(root_generation, 2);
        assert!(!Arc::ptr_eq(&old_connection, &connection));
        assert!(receipts.working.is_empty());
        assert!(receipts.conflicts.is_empty());
        assert!(receipts.last.is_none());
        assert!(receipts.last_issue.is_none());
        assert!(receipts.last_transfer.is_none());
        assert_eq!(receipts.pending.ready().map(|(k, _)| k), Some(key));

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let _keep_dir = tmp;
            let new_scope = AttemptScope {
                owner: Owner { id: 7, epoch: 8 },
                view: None,
                connection: connection.clone(),
                root_generation,
            };
            assert!(!old_scope.same(&new_scope));
            assert!(attempts_for(&ctx, &new_scope, Some(key)).is_empty(),
                "root generation rotation must immediately retire old CheckAttempt entries");
            assert!(attempts_for(&ctx, &old_scope, Some(key)).is_empty(),
                "retired old-root CheckAttempt must stay evicted");
        }
    }

}
