//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use i18n::t;
use client::cloud::{BackupInventory, CloudPendingKey, CloudPendingReadout, CloudRunResult, CloudRuntimeView};
use client::{Event, State};
use model::{AppId, SteamId};
use super::super::Frame;
use super::{Act, Row, Page, act, action_row, flag, toggle};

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
}

#[derive(Clone)]
struct Visit {
    owner: Owner,
    view: CloudRuntimeView,
    // Rotated on a link boundary even if the account and login epoch stayed the same.
    connection: Arc<()>,
    online: bool,
}

#[derive(Clone, Default)]
struct Receipts {
    pending: CloudPendingReadout,
    working: BTreeMap<AppId, u64>,
    conflicts: BTreeMap<AppId, u64>,
    last: Option<(AppId, u64, CloudRunResult)>,
    last_transfer: Option<(AppId, u64)>,
}

impl Receipts {
    fn observe(&mut self, state: &State, event: &Event) {
        match event {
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
                if !state.cloud_readout_stamp(id).is_some_and(|stamp| stamp.turn == turn) {
                    return;
                }
                let Some(applied) = state.cloud.get(&id) else { return };
                self.working.remove(&id);
                let result = if !applied.errors.is_empty() {
                    CloudRunResult::Failed
                } else if applied.review_changed {
                    CloudRunResult::Changed
                } else if !applied.conflicts.is_empty() {
                    self.conflicts.insert(id, turn);
                    CloudRunResult::Conflicts
                } else if applied.downloaded != 0 || applied.uploaded != 0 {
                    CloudRunResult::Transferred
                } else {
                    CloudRunResult::Checked
                };
                self.last = Some((id, applied.finished, result));
                if result == CloudRunResult::Transferred {
                    self.last_transfer = Some((id, applied.finished));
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

thread_local! {
    static OVERVIEW: RefCell<Option<(Visit, Receipts)>> = const { RefCell::new(None) };
}

/// Called by the existing Settings observer *after* the admitted event is applied.
/// Retain only this settings readout's scalar receipts, not a copy of CloudReport.
pub(super) fn observe_after_apply(state: &State, event: &Event) {
    if !matches!(event, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
        | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. }
        | Event::Link(_) | Event::LaunchEpoch { .. } | Event::CloudPendingPaired(_)
        | Event::CloudSyncing { .. } | Event::CloudReport { .. })
    {
        return;
    }
    OVERVIEW.with_borrow_mut(|slot| {
        let candidate = Owner::current(state).zip(crate::offline_ui::cloud_view())
            .filter(|(owner, view)| view.snapshot().is_some_and(|summary| summary.owner == owner.id));
        let Some((owner, view)) = candidate else {
            *slot = None;
            return;
        };
        let online = state.online();
        if !slot.as_ref().is_some_and(|(v, _)| keeps_connection(
            (v.owner, v.online), (owner, online), v.view.same_login(&view),
            matches!(event, Event::LoggedIn { .. }),
        ))
        {
            *slot = Some((Visit { owner, view, connection: Arc::new(()), online }, Receipts::default()));
        }
        if let Some((_, receipts)) = slot {
            if online {
                receipts.observe(state, event);
            }
        }
    });
}

pub(super) fn rows(allowed: bool, after_exit: bool) -> Vec<Row> {
    let mut rows = vec![
        toggle("cloud-enable", t!("Enable Steam Cloud"),
            t!("Enable Steam Cloud for supported games on this device."),
            allowed, flag(|flags| &mut flags.cloud)),
        toggle("cloud-manage-after-game", t!("Screenshot management"),
            t!("After a game with a saved screenshot, open the screenshot manager in Big Picture."),
            after_exit, act(|_, f, _| f.app.prefs.bp_manage_screenshots_after_game = !f.app.prefs.bp_manage_screenshots_after_game)),
        action_row("cloud-screenshots", ui::icons::CAMERA, t!("Open screenshot manager"),
            act(|bp, f, _| bp.open(Page::Embedded("screenshots".into(), None), f.now))),
    ];
    let Some((visit, receipts)) = OVERVIEW.with_borrow(Clone::clone) else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    let Some(s) = crate::offline_ui::cloud_view()
        .filter(|live| live.same_login(&visit.view))
        .and_then(|live| live.snapshot())
        .filter(|s| s.owner == visit.owner.id)
    else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    rows.push(info(t!("Cloud connection"), if visit.online { t!("Online") } else { t!("Offline") }));
    if visit.online {
        rows.push(info(t!("Games syncing"), receipts.working.len()));
        rows.push(info(t!("Games with conflicts"), receipts.conflicts.len()));
    } else {
        rows.push(info(t!("Cloud activity"), t!("Reconnect to review")));
    }
    let (pending_count, check_rows) = pending_readout(visit.online, &receipts.pending, |key, id| {
        game_action(&visit, id, GameAction::Check(key))
    });
    if let Some(pending_count) = pending_count { rows.push(pending_count); }
    let last = receipts.last.map(|(id, stamp, result)| {
        let outcome = match result {
            CloudRunResult::Checked => t!("Checked; no transfer"),
            CloudRunResult::Transferred => t!("Files transferred"),
            CloudRunResult::Conflicts => t!("Conflicts found"),
            CloudRunResult::Failed => t!("Check or sync failed"),
            CloudRunResult::Changed => t!("Files changed; review again"),
        };
        if stamp == 0 {
            format!("{outcome} · {}", t!("App {id}", id = id))
        } else {
            t!("{result} · App {id} · {when}", result = outcome, id = id, when = ui::ago(stamp))
        }
    }).unwrap_or_else(|| t!("No result in this session").into());
    rows.push(info(t!("Last cloud operation"), last));
    let transferred = receipts.last_transfer.map(|(id, stamp)| if stamp == 0 { t!("App {id}", id = id) }
        else { t!("App {id} · {when}", id = id, when = ui::ago(stamp)) })
        .unwrap_or_else(|| t!("No verified transfer in this session").into());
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
    rows.push(action_row("cloud-verify-backups", ui::icons::REFRESH, t!("Verify local rollback backups"),
        act(move |_, f, ctx| {
            if !current(&check, f) { unavailable(f); return }
            let repaint = ctx.clone();
            check.view.refresh_backups(move || repaint.request_repaint());
        })));
    rows.extend(check_rows);
    let mut add_game = |id, action| {
        rows.push(game_row(visit.online, id, action, || game_action(&visit, id, action)));
    };
    for (&id, &turn) in &receipts.conflicts {
        add_game(id, GameAction::Review(turn));
    }
    let mut browse = s.backup_apps;
    browse.extend(receipts.conflicts.keys().copied());
    if let Some((id, _, _)) = receipts.last { browse.insert(id); }
    for id in browse { add_game(id, GameAction::Browse); }
    rows
}

// Share the account pending projection. Unknown or stale data does not
// construct a button, and a previously rendered callback must recheck its key.
fn pending_readout(
    online: bool,
    pending: &CloudPendingReadout,
    mut check: impl FnMut(CloudPendingKey, model::AppId) -> Act,
) -> (Option<Row>, Vec<Row>) {
    let status = if !online && pending.ready().is_some() {
        &CloudPendingReadout::Stale
    } else {
        pending
    };
    let count = crate::offline_ui::pending_save_summary(status)
        .map(|text| info(t!("Pending offline saves (games)"), text));
    let games = status.ready().map(|(key, apps)| apps.iter().copied().filter(|id| *id != 0).map(|id| {
        game_row(online, id, GameAction::Check(key), || check(key, id))
    }).collect()).unwrap_or_default();
    (count, games)
}

fn info(label: &str, value: impl ToString) -> Row {
    Row::Info { label: label.to_owned(), value: value.to_string() }
}

fn current(visit: &Visit, f: &Frame<'_>) -> bool {
    let s = &f.app.state;
    !f.app.demo && Owner::current(s) == Some(visit.owner) && s.online() == visit.online
        && f.app.client.cloud_runtime_view(s.steam_id).is_some_and(|v| v.same_login(&visit.view))
        && OVERVIEW.with_borrow(|slot| slot.as_ref().is_some_and(|(now, _)|
            Arc::ptr_eq(&now.connection, &visit.connection)))
}

fn unavailable(f: &mut Frame<'_>) {
    f.actions.push(extensions::Action::Toast(t!("Cloud action unavailable. Check the account, connection and installed copy.").into()));
}

#[derive(Clone, Copy)]
enum GameAction { Check(CloudPendingKey), Review(u64), Browse }

fn game_row(online: bool, id: model::AppId, action: GameAction, make_action: impl FnOnce() -> Act) -> Row {
    if !online && matches!(action, GameAction::Check(_) | GameAction::Review(_)) {
        return info(t!("Cloud action unavailable"), t!("Reconnect to review"));
    }
    let (key, icon, label) = match action {
        GameAction::Check(_) => ("check", ui::icons::REFRESH, t!("Check pending saves: App {id}", id = id)),
        GameAction::Review(_) => ("review", ui::icons::WARNING, t!("Review conflicts: App {id}", id = id)),
        GameAction::Browse => ("browse", ui::icons::FOLDER, t!("Cloud files and backups: App {id}", id = id)),
    };
    action_row(&format!("cloud-{key}-{id}"), icon, &label, make_action())
}

fn game_action(visit: &Visit, id: AppId, action: GameAction) -> Act {
    let visit = visit.clone();
    act(move |bp, f, ctx| {
        if !current(&visit, f) || bp.in_game() { unavailable(f); return }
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
        if !crate::offline_ui::cloud_live(&f.app.state) || f.app.state.restoring.is_some()
            || f.app.state.launching == Some(id) || f.app.state.playing == Some(id)
            || f.app.state.cloud_syncing.contains(&id)
            || super::super::screens::with_library(f.app, f.actions, |lib, cx|
                lib.is_app_busy(cx, id) || lib.launch_dialog_pending() || lib.has_cloud_hold()).unwrap_or(true)
        { unavailable(f); return }
        match action {
            GameAction::Check(key) if crate::offline_ui::owns_pending_save(&f.app.state, key, id) => {
                f.app.client.send(client::Command::CloudSync { app_id: id, install_dir: dir,
                    mode: client::cloud::Mode::Check, keep_local: vec![], keep_cloud: vec![], then_launch: None });
            }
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
                let drive = super::super::cloud_conflict::DriveLocation::for_install(f.app, &dir);
                bp.cloud_conflict.open_manual(f.app.state.steam_id, id, dir, r, drive, ctx.cumulative_frame_nr());
                ctx.request_repaint();
            }
            _ => unavailable(f),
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
            let (count, buttons) = pending_readout(true, &status, |_, _| panic!("not a confirmed pending app"));
            assert_eq!(count.is_none(), matches!(status, CloudPendingReadout::Unauthenticated));
            assert!(buttons.is_empty());
        }
        let (_, offline) = pending_readout(false, &ready, |_, _| panic!("offline never builds a button"));
        assert!(offline.is_empty());
        let mut built = Vec::new();
        let (_, buttons) = pending_readout(true, &ready, |read, id| {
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
    fn w181_cloud_shows_real_policy_and_manual_screenshot_manager() {
        for allowed in [false, true] {
            let rows = rows(allowed, !allowed);
            assert!(matches!(rows.last(), Some(Row::Info { .. })));
            assert!(matches!(&rows[..3], [Row::Toggle { key, on, enabled:true, .. },
                Row::Toggle { key: auto, on: after, enabled:true, .. }, Row::Button { key: gallery, .. }]
                if key == "cloud-enable" && *on == allowed && auto == "cloud-manage-after-game" && *after != allowed
                    && gallery == "cloud-screenshots"));
        }
    }
}
