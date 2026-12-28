//! Cloud uses the existing launcher policy, not a new flag or account-wide sync.
use i18n::t;
use client::cloud::{BackupInventory, CloudPendingKey, CloudPendingReadout, CloudRunResult, CloudRuntimeView};
use super::super::Frame;
use super::{Act, Row, Page, act, action_row, toggle};

pub(super) fn rows(allowed: bool, after_exit: bool) -> Vec<Row> {
    let bound = crate::offline_ui::cloud_view();
    let cloud_policy_view = bound.clone();
    let screenshots_policy_view = bound.clone();
    let gallery_view = bound.clone();
    let mut rows = vec![
        toggle("cloud-enable", t!("Enable Steam Cloud"),
            t!("Enable Steam Cloud for supported games on this device."),
            allowed, act(move |bp, f, ctx| {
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
        toggle("cloud-manage-after-game", t!("Screenshot management"),
            t!("After a game with a saved screenshot, open the screenshot manager in Big Picture."),
            after_exit, act(move |bp, f, ctx| {
                if !local_cloud_control(bp, f, ctx, screenshots_policy_view.as_ref())
                    || !apply_visible_bool(&mut f.app.prefs.bp_manage_screenshots_after_game, after_exit)
                { stale_settings(f, ctx); }
            })),
        action_row("cloud-screenshots", ui::icons::CAMERA, t!("Open screenshot manager"),
            act(move |bp, f, ctx| {
                if local_cloud_control(bp, f, ctx, gallery_view.as_ref()) {
                    bp.open(Page::Embedded("screenshots".into(), None), f.now);
                } else { stale_settings(f, ctx); }
            })),
    ];
    let Some(view) = bound else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    let Some(s) = view.snapshot() else {
        rows.push(info(t!("Cloud activity"), t!("No current account data")));
        return rows;
    };
    rows.push(info(t!("Cloud connection"), if s.online { t!("Online") } else { t!("Offline") }));
    rows.push(info(t!("Games syncing"), if s.online { s.active.len().to_string() }
        else { t!("Reconnect to review").into() }));
    rows.push(info(t!("Games with conflicts"), if s.online { s.conflicts.len().to_string() }
        else { t!("Reconnect to review").into() }));
    let (pending_count, check_rows) = pending_readout(s.online, &s.pending_readout, &s.active, |key, id| {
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
    if s.backups == BackupInventory::Scanning {
        rows.push(info(t!("Verify local rollback backups"), t!("Verifying local backups…")));
    } else {
        rows.push(action_row("cloud-verify-backups", ui::icons::REFRESH, t!("Verify local rollback backups"),
            act(move |bp, f, ctx| {
                if !cloud_page_current(bp, f, ctx) || !current(&check, f) { unavailable(f); return }
                if !check.snapshot().is_some_and(|s| s.backups != BackupInventory::Scanning) {
                    f.actions.push(extensions::Action::Toast(t!("Verifying local backups…").into()));
                    return;
                }
                let repaint = ctx.clone();
                check.refresh_backups(move || repaint.request_repaint());
            })));
    }
    rows.extend(check_rows);
    let mut add_game = |id, action| {
        rows.push(game_row(s.online, s.active.contains(&id), id, action, || game_action(&view, id, action)));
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
    active: &std::collections::BTreeSet<model::AppId>,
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
        game_row(online, active.contains(&id), id, GameAction::Check(key), || check(key, id))
    }).collect()).unwrap_or_default();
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
    view: Option<&CloudRuntimeView>) -> bool {
    cloud_page_current(bp, f, ctx) && match view {
        Some(view) => current(view, f),
        // The two device preferences remain real even without a Steam
        // cloud view. An unbound old row must not enter a new account.
        None => crate::offline_ui::cloud_view().is_none()
            && crate::offline_ui::session_owner(&f.app.state).is_none(),
    }
}

fn stale_settings(f: &mut Frame<'_>, ctx: &egui::Context) {
    f.actions.push(extensions::Action::Toast(t!("Settings changed or could not be saved. Go back and reopen.").into()));
    ctx.request_repaint();
}

fn current(view: &CloudRuntimeView, f: &Frame<'_>) -> bool {
    let s = &f.app.state;
    !f.app.demo && s.phase == client::state::Phase::LoggedIn && s.account != "demo"
        && s.launch_epoch != 0 && view.snapshot().is_some_and(|r| r.owner == s.steam_id)
        && f.app.client.cloud_runtime_view(s.steam_id).is_some_and(|v| v.same_login(view))
}

fn unavailable(f: &mut Frame<'_>) {
    f.actions.push(extensions::Action::Toast(t!("Cloud action unavailable. Check the account, connection and installed copy.").into()));
}

#[derive(Clone, Copy)]
enum GameAction { Check(CloudPendingKey), Review, Browse }

fn game_row(online: bool, busy: bool, id: model::AppId, action: GameAction, make_action: impl FnOnce() -> Act) -> Row {
    let (key, icon, label) = match action {
        GameAction::Check(_) => ("check", ui::icons::REFRESH, t!("Check pending saves: App {id}", id = id)),
        GameAction::Review => ("review", ui::icons::WARNING, t!("Review conflicts: App {id}", id = id)),
        GameAction::Browse => ("browse", ui::icons::FOLDER, t!("Cloud files and backups: App {id}", id = id)),
    };
    if id == 0 || !online && matches!(action, GameAction::Check(_) | GameAction::Review) {
        return info(&label, t!("Reconnect to review"));
    }
    if busy && matches!(action, GameAction::Check(_) | GameAction::Review) {
        return info(&label, t!("Syncing…"));
    }
    let key = match action {
        // A late pending read cannot inherit the old row's touch/focus ID.
        GameAction::Check(ticket) => format!("cloud-{key}-{id}-{}-{}-{}-{}",
            ticket.owner, ticket.login_epoch, ticket.connection, ticket.read),
        _ => format!("cloud-{key}-{id}"),
    };
    action_row(&key, icon, &label, make_action())
}

#[derive(Clone)]
struct CheckAttempt {
    view: CloudRuntimeView,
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

fn check_exact_copy(view: &CloudRuntimeView, f: &mut Frame<'_>, ctx: &egui::Context,
    id: model::AppId, dir: &std::path::Path, key: CloudPendingKey) {
    if !crate::offline_ui::owns_pending_save(&f.app.state, key, id) { unavailable(f); return; }
    let Some(source) = client::CloudReportSource::capture(f.app.state.steam_id, f.app.state.launch_epoch, id, dir)
        .filter(client::CloudReportSource::still_current) else { unavailable(f); return; };
    let mark = egui::Id::new(("settings-cloud-check-attempt", id));
    let previous = ctx.data(|d| d.get_temp::<CheckAttempt>(mark));
    if let Some(previous) = previous.filter(|p| p.view.same_login(view) && p.source == source) {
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
            ctx.data_mut(|d| d.insert_temp(mark, CheckAttempt { view: view.clone(), source, request, since: f.now }));
            f.actions.push(extensions::Action::Toast(t!("Waiting for confirmation").into()));
            ctx.request_repaint();
        }
        None => unavailable(f),
    }
}

fn game_action(view: &CloudRuntimeView, id: model::AppId, action: GameAction) -> Act {
    let view = view.clone();
    act(move |bp, f, ctx| {
        if !cloud_page_current(bp, f, ctx) || !current(&view, f) || bp.in_game() { unavailable(f); return }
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
            GameAction::Check(key) => check_exact_copy(&view, f, ctx, id, &dir, key),
            GameAction::Review => {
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
            let (count, buttons) = pending_readout(true, &status, &Default::default(), |_, _| panic!("not a confirmed pending app"));
            assert_eq!(count.is_none(), matches!(status, CloudPendingReadout::Unauthenticated));
            assert!(buttons.is_empty());
        }
        let (_, offline) = pending_readout(false, &ready, &Default::default(), |_, _| panic!("offline never builds a button"));
        assert!(offline.is_empty());
        let mut built = Vec::new();
        let (_, buttons) = pending_readout(true, &ready, &Default::default(), |read, id| {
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
    #[test]
    fn w39_cloud_busy_projection_never_builds_sync_or_review_action() {
        let key = CloudPendingKey { owner: 7, login_epoch: 2, connection: 3, read: 4 };
        let pending = CloudPendingReadout::Ready { key, apps: [41, 73].into_iter().collect() };
        let active = [41].into_iter().collect();
        let mut built = Vec::new();
        let (_, rows) = pending_readout(true, &pending, &active, |read, id| {
            built.push((read, id));
            act(|_, _, _| panic!("rendering never dispatches"))
        });
        assert_eq!(built, [(key, 73)]);
        assert!(matches!(&rows[0], Row::Info { value, .. } if value == t!("Syncing…")));
        let Row::Button { key: old, .. } = &rows[1] else { panic!("current quiet app needs a check row") };
        let next = CloudPendingReadout::Ready { key: CloudPendingKey { read: 5, ..key },
            apps: [73].into_iter().collect() };
        let (_, rows) = pending_readout(true, &next, &Default::default(), |_, _| act(|_, _, _| {}));
        assert!(matches!(&rows[0], Row::Button { key: new, .. } if old != new));
        assert!(matches!(game_row(true, true, 41, GameAction::Review, || panic!("busy review")),
            Row::Info { value, .. } if value == t!("Syncing…")));
        assert!(matches!(game_row(false, false, 41, GameAction::Review, || panic!("offline review")),
            Row::Info { value, .. } if value == t!("Reconnect to review")));
        assert!(matches!(game_row(true, true, 41, GameAction::Browse, || act(|_, _, _| {})),
            Row::Button { .. }), "read-only browse remains its own action");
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
