//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use i18n::t;
use client::cloud::{BackupInventory, CloudRunResult, CloudRuntimeView};
use super::super::Frame;
use super::{Row, Page, act, action_row, flag, toggle};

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
    rows.push(info(t!("Pending offline saves (games)"), s.pending.as_ref().map(|p| p.len().to_string())
        .unwrap_or_else(|| t!("Not yet verified").into())));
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
    if let Some(pending) = &s.pending {
        for &id in pending {
            add_game_action(&mut rows, &view, id, GameAction::Check);
        }
    }
    for &id in &s.conflicts {
        add_game_action(&mut rows, &view, id, GameAction::Review);
    }
    let mut browse = s.backup_apps.clone();
    browse.extend(s.conflicts.iter().copied());
    browse.extend(s.pending.iter().flatten().copied());
    if let Some((id, _, _)) = s.last { browse.insert(id); }
    for id in browse { add_game_action(&mut rows, &view, id, GameAction::Browse); }
    rows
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
enum GameAction { Check, Review, Browse }

fn add_game_action(rows: &mut Vec<Row>, view: &CloudRuntimeView, id: model::AppId, action: GameAction) {
    let (key, icon, label) = match action {
        GameAction::Check => ("check", ui::icons::REFRESH, t!("Check pending saves: App {id}", id = id)),
        GameAction::Review => ("review", ui::icons::WARNING, t!("Review conflicts: App {id}", id = id)),
        GameAction::Browse => ("browse", ui::icons::FOLDER, t!("Cloud files and backups: App {id}", id = id)),
    };
    let view = view.clone();
    rows.push(action_row(&format!("cloud-{key}-{id}"), icon, &label, act(move |bp, f, ctx| {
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
            GameAction::Check if f.app.state.cloud_pending_owned.contains(&id)
                && f.app.state.cloud_pending.contains(&id) => {
                f.app.client.send(client::Command::CloudSync { app_id: id, install_dir: dir,
                    mode: client::cloud::Mode::Check, keep_local: vec![], keep_cloud: vec![], then_launch: None });
            }
            GameAction::Review => {
                let Some(r) = f.app.state.cloud.get(&id).filter(|r| r.app_id == id && r.errors.is_empty()
                    && r.review.is_some() && !r.conflicts.is_empty()).cloned() else { unavailable(f); return };
                let drive = super::super::cloud_conflict::DriveLocation::for_install(f.app, &dir);
                bp.cloud_conflict.open_manual(f.app.state.steam_id, id, dir, r, drive, ctx.cumulative_frame_nr());
                ctx.request_repaint();
            }
            _ => unavailable(f),
        }
    })));
}

#[cfg(test)]
mod tests {
    use super::*;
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
