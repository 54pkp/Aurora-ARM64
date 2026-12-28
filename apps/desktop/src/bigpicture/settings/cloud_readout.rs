//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use i18n::t;
use client::cloud::{BackupInventory, CloudPendingKey, CloudPendingReadout, CloudRunResult, CloudRuntimeView};
use super::super::Frame;
use super::{Act, Row, Page, act, action_row, flag, toggle};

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
    let Some(view) = crate::offline_ui::cloud_view() else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    let Some(s) = view.snapshot() else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    rows.push(info(t!("Cloud connection"), if s.online { t!("Online") } else { t!("Offline") }));
    rows.push(info(t!("Games syncing"), s.active.len()));
    rows.push(info(t!("Games with conflicts"), if s.online { s.conflicts.len().to_string() }
        else { t!("Reconnect to review").into() }));
    let (pending_count, check_rows) = pending_readout(s.online, &s.pending_readout, |key, id| {
        game_action(&view, id, GameAction::Check(key))
    });
    if let Some(pending_count) = pending_count { rows.push(pending_count); }
    let last = s.last.map(|(id, stamp, result)| {
        let outcome = match result {
            CloudRunResult::Checked => t!("Checked; no transfer"),
            CloudRunResult::Transferred => t!("Files transferred"),
            CloudRunResult::Conflicts => t!("Conflicts found"),
            CloudRunResult::Failed => t!("Check or sync failed"),
            CloudRunResult::Changed => t!("Files changed; review again"),
        };
        t!("{result} · App {id} · {when}", result = outcome, id = id, when = ui::ago(stamp))
    }).unwrap_or_else(|| t!("No result in this session").into());
    rows.push(info(t!("Last cloud operation"), last));
    let transferred = s.last_transfer.map(|(id, stamp)| t!("App {id} · {when}", id = id, when = ui::ago(stamp)))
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
    let check = view.clone();
    rows.push(action_row("cloud-verify-backups", ui::icons::REFRESH, t!("Verify local rollback backups"),
        act(move |_, f, ctx| {
            if !current(&check, f) { unavailable(f); return }
            let repaint = ctx.clone();
            check.refresh_backups(move || repaint.request_repaint());
        })));
    rows.extend(check_rows);
    let mut add_game = |id, action| {
        rows.push(game_row(s.online, id, action, || game_action(&view, id, action)));
    };
    for &id in &s.conflicts {
        add_game(id, GameAction::Review);
    }
    let mut browse = s.backup_apps.clone();
    browse.extend(s.conflicts.iter().copied());
    if let Some((id, _, _)) = s.last { browse.insert(id); }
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

fn current(view: &CloudRuntimeView, f: &Frame<'_>) -> bool {
    let s = &f.app.state;
    !f.app.demo && s.phase == client::state::Phase::LoggedIn && s.account != "demo"
        && f.app.client.cloud_runtime_view(s.steam_id).is_some_and(|v| v.same_login(view))
}

fn unavailable(f: &mut Frame<'_>) {
    f.actions.push(extensions::Action::Toast(t!("Cloud action unavailable. Check the account, connection and installed copy.").into()));
}

#[derive(Clone, Copy)]
enum GameAction { Check(CloudPendingKey), Review, Browse }

fn game_row(online: bool, id: model::AppId, action: GameAction, make_action: impl FnOnce() -> Act) -> Row {
    if !online && matches!(action, GameAction::Check(_) | GameAction::Review) {
        return info(t!("Cloud action unavailable"), t!("Reconnect to review"));
    }
    let (key, icon, label) = match action {
        GameAction::Check(_) => ("check", ui::icons::REFRESH, t!("Check pending saves: App {id}", id = id)),
        GameAction::Review => ("review", ui::icons::WARNING, t!("Review conflicts: App {id}", id = id)),
        GameAction::Browse => ("browse", ui::icons::FOLDER, t!("Cloud files and backups: App {id}", id = id)),
    };
    action_row(&format!("cloud-{key}-{id}"), icon, &label, make_action())
}

fn game_action(view: &CloudRuntimeView, id: model::AppId, action: GameAction) -> Act {
    let view = view.clone();
    act(move |bp, f, ctx| {
        if !current(&view, f) || bp.in_game() { unavailable(f); return }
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
            GameAction::Review => {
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
