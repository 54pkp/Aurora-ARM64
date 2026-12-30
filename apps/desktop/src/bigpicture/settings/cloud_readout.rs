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

    fn current_actor_online(self) -> bool {
        self.actor_online && !self.lost_before_link
    }
}

impl Visit {
    fn observe_actor(&mut self, online: bool, receipts: &mut Receipts) {
        self.transport.observe(self.link, online, &mut self.connection, receipts);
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
    working: BTreeMap<AppId, u64>,
    // A conflict can count without granting Settings a manual review turn.
    conflicts: BTreeMap<AppId, Option<u64>>,
    last: Option<(AppId, u64, CloudRunResult)>,
    last_issue: Option<CloudIssue>,
    last_transfer: Option<(AppId, u64)>,
}

impl Receipts {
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
    ) -> std::collections::BTreeSet<AppId> {
        if !online { return Default::default(); }
        // An admitted actor can already be busy before its begin event has
        // reached this observer. Count the same unique positive busy evidence
        // used to suppress check/review controls, not only our local turns.
        self.working.keys().copied().chain(actor_active)
            .filter(|id| *id != 0).collect()
    }

    fn retire_success_for_remote_play(&mut self, app: AppId) {
        if self.last.is_some_and(|(id, _, result)| id == app && is_successful_readout(result)) {
            self.last = None;
            self.last_issue = None;
        }
        if self.last_transfer.is_some_and(|(id, _)| id == app) {
            self.last_transfer = None;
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
                    self.last = Some((id, applied.finished, result));
                    self.last_issue = stamp.issue;
                    if result == CloudRunResult::Transferred {
                        self.last_transfer = Some((id, applied.finished));
                    }
                }
            }
            _ => {}
        }
        // Use the State reducer's paired account/epoch/connection/read projection,
        // not the handoff view's historical snapshot of the online queue.
        self.pending = state.cloud_pending_readout().clone();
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
                Some((owner, view, summary.online))
            });
        let Some((owner, view, actor_online)) = candidate else {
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
                transport: TransportObservation::new(actor_online) }, Receipts::default()));
        }
        if let Some((visit, receipts)) = slot {
            // Offline and reconnecting share no online transfer permit but
            // are not the same visible state. Refresh without inventing a turn.
            visit.link = state.link;
            visit.observe_actor(actor_online, receipts);
            if online && visit.transport.current_actor_online() {
                receipts.observe(state, event);
            }
        }
    });
}

/// Revalidate the actor's live view at the actual paint boundary. Keep the
/// retirement in the source slot and retire action tokens before cloning rows.
fn current_overview(state: &State) -> Option<(Visit, Receipts, client::cloud::CloudRuntimeSummary)> {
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
        visit.observe_actor(summary.online, receipts);
        Some((visit.clone(), receipts.clone(), summary))
    })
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

pub(super) fn rows(state: &State, demo: bool, allowed: bool, after_exit: bool) -> Vec<Row> {
    let overview = (!demo).then(|| current_overview(state)).flatten();
    let bound = overview.as_ref().map(|(visit, _, _)| visit.clone());
    // Keep genuine device preferences in a signed-out visit. Do not paint
    // an enabled action when its existing click guard cannot accept it.
    let enabled = !demo && (bound.is_some() || guest_device_controls(state));
    let cloud_policy_view = bound.clone();
    let screenshots_policy_view = bound.clone();
    let gallery_view = bound.clone();
    let mut rows = vec![
        toggle_enabled("cloud-enable", t!("Enable Steam Cloud"),
            t!("Enable Steam Cloud for supported games on this device."),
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
        return rows;
    };
    let (connection, receipts) = receipts.for_display(visit.link, visit.transport.current_actor_online());
    let online = connection == CloudConnection::Online;
    let hold_reason = connection.hold_reason();
    let active = receipts.active_games(online, s.active.iter().copied());
    rows.push(info(t!("Cloud connection"), connection.label()));
    if let Some(reason) = hold_reason {
        rows.push(info(t!("Cloud activity"), reason));
    } else {
        rows.push(info(t!("Games syncing"), active.len()));
        rows.push(info(t!("Games with conflicts"), receipts.conflicts.len()));
    }
    // K's admitted receipts remain the authority for account readouts. E's
    // live busy guard also keeps a check or review from being offered mid-sync.
    let (pending_count, check_rows) = pending_readout(connection, &receipts.pending, &active, |key, id| {
        game_action(&visit, id, GameAction::Check(key))
    });
    if let Some(pending_count) = pending_count { rows.push(pending_count); }
    let wall_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let known_time = |stamp| crate::builtin::library::Library::cloud_time_is_known(stamp, wall_now);
    let last = if let Some(reason) = hold_reason { reason.to_owned() } else { receipts.last.map(|(id, stamp, result)| {
        let outcome = match result {
            CloudRunResult::Checked => t!("Checked; no transfer"),
            CloudRunResult::Transferred => t!("Files transferred"),
            CloudRunResult::Conflicts => t!("Conflicts found"),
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
    rows.push(info(t!("Last cloud operation"), last));
    let transferred = if let Some(reason) = hold_reason { reason.to_owned() } else {
        receipts.last_transfer.map(|(id, stamp)| if !known_time(stamp) { t!("App {id}", id = id) }
            else { t!("App {id} · {when}", id = id, when = ui::ago(stamp)) })
            .unwrap_or_else(|| t!("No verified transfer in this session").into())
    };
    rows.push(info(t!("Last successful file transfer"), transferred));
    rows.push(info(t!("Account cloud quota"), t!("Steam reports usage and limits per game; no account total is available here.")));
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
    let game = |id, action| {
        game_row(online, active.contains(&id), id, action, || game_action(&visit, id, action))
    };
    for (&id, &turn) in &receipts.conflicts {
        rows.push(match turn {
            Some(turn) => game(id, GameAction::Review(turn)),
            None => info(&t!("Review conflicts: App {id}", id = id), t!("Cloud action unavailable")),
        });
    }
    let mut browse = s.backup_apps;
    browse.extend(receipts.conflicts.keys().copied());
    if let Some((id, _, _)) = receipts.last { browse.insert(id); }
    for id in browse { rows.push(game(id, GameAction::Browse)); }
    rows
}

// Share the account pending projection. Unknown or stale data does not
// construct a button, and a previously rendered callback must recheck its key.
fn pending_readout(
    connection: CloudConnection,
    pending: &CloudPendingReadout,
    active: &std::collections::BTreeSet<model::AppId>,
    mut check: impl FnMut(CloudPendingKey, model::AppId) -> Act,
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
            game_row(online, active.contains(&id), id, GameAction::Check(key), || check(key, id))
        }).collect()
    }).unwrap_or_default();
    (count, games)
}

fn info(label: &str, value: impl ToString) -> Row {
    Row::Info { label: label.to_owned(), value: value.to_string() }
}

fn apply_visible_bool(current: &mut bool, shown: bool) -> bool {
    if *current != shown { return false; }
    *current = !shown;
    true
}

fn cloud_page_current(bp: &super::super::BigPicture, f: &Frame<'_>, ctx: &egui::Context) -> bool {
    bp.active && bp.page() == Page::Settings && bp.settings.section == super::CLOUD_READOUT
        && !f.app.demo && !bp.pin_modal_open()
        && !bp.is_surface_pin_restricted(super::family_pin::RestrictedSurface::Settings)
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && crate::bigpicture::handoff::focused(ctx)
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
    !f.app.demo && visit.owner.is_current(s) && s.link == visit.link
        && f.app.client.cloud_runtime_view(s.steam_id)
            .filter(|v| v.same_login(&visit.view))
            .and_then(|v| v.snapshot())
            .is_some_and(|summary| summary.owner == visit.owner.id
                && summary.online == visit.transport.actor_online)
        && OVERVIEW.with_borrow(|slot| slot.as_ref().is_some_and(|(now, _)|
            Arc::ptr_eq(&now.connection, &visit.connection)))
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

#[derive(Clone)]
struct CheckAttempt {
    visit: Visit,
    source: client::CloudReportSource,
    request: u64,
    since: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorCheck { Waiting, Rejected, Finished }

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

fn check_exact_copy(visit: &Visit, f: &mut Frame<'_>, ctx: &egui::Context,
    id: model::AppId, dir: &std::path::Path, key: CloudPendingKey) {
    if !crate::offline_ui::owns_pending_save(&f.app.state, key, id) { unavailable(f); return; }
    let Some(source) = client::CloudReportSource::capture(f.app.state.steam_id, f.app.state.launch_epoch, id, dir)
        .filter(client::CloudReportSource::still_current) else { unavailable(f); return; };
    let mark = egui::Id::new(("settings-cloud-check-attempt", id));
    let previous = ctx.data(|d| d.get_temp::<CheckAttempt>(mark));
    if let Some(previous) = previous.filter(|p| Arc::ptr_eq(&p.visit.connection, &visit.connection)
        && p.visit.view.same_login(&visit.view) && p.source == source) {
        match prior_check(f.app.state.cloud_check_rejected(&previous.source, previous.request),
            f.app.state.cloud_read_for_request(&previous.source, previous.request).is_some()) {
            PriorCheck::Rejected => {
                // Show an actual rejection and require a separate next click.
                ctx.data_mut(|d| d.remove::<CheckAttempt>(mark));
                unavailable(f);
                return;
            }
            PriorCheck::Waiting => {
                f.actions.push(extensions::Action::Toast(waiting_check_label(f.now, previous.since).into()));
                return;
            }
            PriorCheck::Finished => {}
        }
    }
    match f.app.client.try_check_cloud_copy(source.clone()) {
        Some(request) => {
            ctx.data_mut(|d| d.insert_temp(mark, CheckAttempt { visit: visit.clone(), source, request, since: f.now }));
            f.actions.push(extensions::Action::Toast(t!("Waiting for confirmation").into()));
            ctx.request_repaint();
        }
        None => unavailable(f),
    }
}

fn game_action(visit: &Visit, id: AppId, action: GameAction) -> Act {
    let visit = visit.clone();
    act(move |bp, f, ctx| {
        if !cloud_page_current(bp, f, ctx) || !current(&visit, f) || bp.in_game() { unavailable(f); return; }
        let Some(dir) = crate::offline_ui::cloud_review_install(&f.app.state, &f.app.local, id)
            else { unavailable(f); return };
        // Browse delegates to the existing per-game UI. It never means "restore"
        // or "sync now"; changes still use the existing game's explicit controls.
        if let GameAction::Browse = action {
            // Library's props:ID route opens General > Steam Cloud, where
            // the native file list and verified per-game rollback UI live.
            bp.embedded = None; // A previously closed properties window must reopen.
            bp.open(Page::Embedded("library".into(), Some(format!("props:{id}"))), f.now);
            return
        }
        // The actor may have disconnected since the row was painted. Local
        // backup browsing above does not require an online transfer permit.
        if !visit.view.snapshot().is_some_and(|s| s.owner == visit.owner.id && s.online && !s.active.contains(&id))
            || !crate::offline_ui::cloud_live(&f.app.state) || f.app.state.restoring.is_some()
            || f.app.state.launching == Some(id) || f.app.state.playing == Some(id)
            || f.app.state.cloud_syncing.contains(&id)
            || super::super::screens::with_library(f.app, f.actions, |lib, cx|
                lib.is_app_busy(cx, id) || lib.launch_dialog_pending() || lib.has_cloud_hold()).unwrap_or(true)
        { unavailable(f); return }
        match action {
            GameAction::Check(key) => check_exact_copy(&visit, f, ctx, id, &dir, key),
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
                if client::STANDALONE_ARM && !f.app.state.cloud_source_for_manual_review(id, &dir, &r)
                    .is_some_and(|(source, _)| source.still_current()) {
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
        let active = page.active_games(true, [41, 73, 73, 0]);
        assert_eq!(active, [41, 73].into_iter().collect());
        let mut built = Vec::new();
        let (_, rows) = pending_readout(CloudConnection::Online, &pending, &active, |_, id| {
            built.push(id);
            act(|_, _, _| panic!("rendering is read-only"))
        });
        assert_eq!(built, vec![99]);
        assert_eq!(rows.iter().filter(|row| matches!(row, Row::Info { value, .. } if value == t!("Syncing…"))).count(), 2);
        assert!(page.active_games(false, [41, 73]).is_empty());
        let (_, offline) = pending_readout(CloudConnection::Offline, &pending, &page.active_games(false, [41,73]), |_, _| panic!("offline never constructs check"));
        assert!(offline.is_empty());
        assert_eq!(Receipts::default().active_games(true, [73]).len(), 1);
    }

    #[test]
    fn w51_cloud_disconnect_before_link_hides_old_receipts_and_pending_buttons() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 1 };
        let page = Receipts {
            pending: CloudPendingReadout::Ready { key, apps: [41].into_iter().collect() },
            working: [(42, 1)].into_iter().collect(),
            conflicts: [(43, Some(2))].into_iter().collect(),
            last: Some((44, 100, CloudRunResult::Failed)),
            last_issue: Some(CloudIssue::PermissionChanged),
            last_transfer: Some((45, 90)),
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
        assert_eq!(current.last_transfer, Some((45, 90)));
    }

    #[test]
    fn w52_cloud_network_detail_actor_loss_retires_same_page_before_ui_link() {
        let key = CloudPendingKey { owner: 7, login_epoch: 8, connection: 3, read: 4 };
        let mut receipts = Receipts {
            pending: CloudPendingReadout::Ready { key, apps: [41].into_iter().collect() },
            working: [(42, 1)].into_iter().collect(),
            conflicts: [(43, Some(2))].into_iter().collect(),
            last: Some((44, 100, CloudRunResult::Failed)),
            last_issue: Some(CloudIssue::PermissionChanged),
            last_transfer: Some((45, 90)),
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
        assert_eq!(page.last, Some((41, 50, CloudRunResult::Failed)));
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
            assert_eq!(page.last, Some((41, 60, CloudRunResult::Conflicts)));
            assert!(page.last_issue.is_none());
            assert_eq!(page.conflicts[&41], manual.then_some(state.cloud_readout_stamp(41).unwrap().turn));
        }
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
        assert_eq!(page.last, Some((41, 102, CloudRunResult::Transferred)));
        apply(&mut page, &mut state, result(41, 999, 9));
        assert_eq!(page.last_transfer, Some((41, 102)));
        apply(&mut page, &mut state, Event::CloudSyncing { app_id: 41 });
        apply(&mut page, &mut state, result(41, 103, 0));
        assert_eq!(page.last, Some((41, 103, CloudRunResult::Checked)));
        assert_eq!(page.last_transfer, Some((41, 102)));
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
            assert_eq!(page.last, Some((41, 100, CloudRunResult::Transferred)));
            assert_eq!(page.last_transfer, Some((41, 100)));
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
        assert_eq!(page.last, Some((73, 101, CloudRunResult::Transferred)));
        apply(&mut page, &mut state, begin(41));
        apply(&mut page, &mut state, finish(41, 103));
        assert_eq!(page.last_transfer, Some((41, 103)));
        // No app in the notice is not permission to attribute playback to
        // the last app or to retire unrelated receipts.
        apply(&mut page, &mut state, played(7, 8, true, None));
        assert_eq!(page.last, Some((41, 103, CloudRunResult::Transferred)));
        assert_eq!(page.last_transfer, Some((41, 103)));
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
        assert_eq!(page.last,Some((41,100,CloudRunResult::Checked)));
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
        let mut state = online_state(7, 8);
        for (link, reason) in [
            (Link::Offline, t!("Reconnect to review")),
            (Link::Reconnecting { attempt: 2, retry_in: 1 }, t!("Reconnecting…")),
            (Link::Online, t!("Not yet verified")),
        ] {
            state.apply(&Event::Link(link));
            let rows = rows(&state, false, false, true);
            assert!(matches!(&rows[..], [
                Row::Toggle { enabled: false, on: false, .. },
                Row::Toggle { enabled: false, on: true, .. },
                Row::Info { value: gallery, .. }, Row::Info { value: activity, .. }
            ] if gallery == reason && activity == reason));
        }
        assert_eq!(unbound_activity(&state, true), t!("Unavailable in Demo mode"));
        assert_eq!(unbound_activity(&State::default(), false), t!("No current account data"));
    }

    #[test]
    fn w181_cloud_shows_real_policy_and_manual_screenshot_manager() {
        for allowed in [false, true] {
            let rows = rows(&State::default(), false, allowed, !allowed);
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

}
