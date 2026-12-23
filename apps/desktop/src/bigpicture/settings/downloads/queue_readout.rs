//! Account-scoped, read-only snapshot for native Settings → Downloads.
use super::{Downloads, Row};
use i18n::t;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use model::{AppId, DownloadPhase as Phase, DownloadStatus};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::collections::BTreeSet;

pub(super) fn unavailable() -> Vec<Row> {
    summary(t!("Unavailable"))
}

pub(super) fn read(downloads: &Downloads, state: &client::State, demo: bool) -> Vec<Row> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // Only ARM retires queue/history on a direct account replacement.
        // The projection receives no Ctx, actions, or command sender.
        if demo { return unavailable(); }
        let held = &state.held;
        if let Err(status) = ready(state, held.catalog_ready,
            crate::builtin::downloads::held_ui::warning(held))
        {
            return summary(status);
        }
        let held_ids = held.rows.iter().map(|row| row.request.app_id).collect();
        project(state, &held_ids, held.worker().map(|(id, _)| id),
            |bytes| downloads.tv_rate(bytes))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (downloads, state, demo);
        unavailable()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const LIMIT: usize = 8;

fn info(label: impl Into<String>, value: impl Into<String>) -> Row {
    Row::Info { label: label.into(), value: value.into() }
}

fn summary(value: &str) -> Vec<Row> {
    vec![info(t!("Downloads"), value)]
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ready(state: &client::State, catalog_ready: bool, warning: Option<&'static str>) -> Result<(), &'static str> {
    use client::state::Phase::{Connecting, Guard, LoggedIn, Qr};
    if matches!(&state.phase, Connecting | Qr(_) | Guard(_)) {
        return Err(t!("Loading…"));
    }
    if state.phase != LoggedIn || state.steam_id == 0 || state.account == "demo" {
        return Err(t!("Unavailable"));
    }
    if let Some(message) = warning {
        return Err(message);
    }
    if matches!(state.link, client::Link::Reconnecting { .. }) {
        return Err(t!("Reconnecting…"));
    }
    // start_offline publishes owner-scoped held rows even though the
    // online catalog is not ready. Show those observations, never an empty
    // assertion or a live rate. Reconnecting is a distinct state above.
    if state.online() && !catalog_ready {
        return Err(t!("Loading…"));
    }
    Ok(())
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn title(state: &client::State, id: AppId) -> String {
    state.app_name(id).map(str::trim).filter(|s| !s.is_empty())
        .map_or_else(|| format!("#{id}"), |name| format!("{name} · #{id}"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn active_value(d: &DownloadStatus, online: bool, rate: &impl Fn(u64) -> String) -> String {
    let activity = if d.error.is_some() {
        t!("The last download did not finish.").to_owned()
    } else if d.phase == Phase::Finishing {
        t!("Finishing…").to_owned()
    } else if !online && d.phase == Phase::Downloading && !d.paused {
        t!("Offline").to_owned()
    } else {
        i18n::tr_dyn(d.activity())
    };
    let (done, total) = d.shown();
    let progress = if total > 0 {
        let percent = u128::from(done) * 100 / u128::from(total);
        format!("{percent}% · {} / {}", ui::bytes(done), ui::bytes(total))
    } else {
        t!("Unknown").to_owned()
    };
    let (net, disk) = crate::builtin::downloads::live_rates(d, online);
    let network = if net > 0 { rate(net) } else { t!("Unknown").to_owned() };
    let disk = if online && disk > 0 { format!("{}/s", ui::bytes(disk)) } else { t!("Unknown").to_owned() };
    let mut value = format!("{activity} · {progress}\n{} {network} · {} {disk}", t!("Network"), t!("Disk"));
    let wire_left = d.download_total.saturating_sub(d.downloaded);
    if net > 0 && wire_left > 0 {
        let minutes = wire_left.div_ceil(net).div_ceil(60);
        value.push_str(&format!(" · {}", t!("{time} left", time = ui::playtime(minutes))));
    }
    value
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn project(
    state: &client::State, held: &BTreeSet<AppId>, worker: Option<AppId>,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    let worker = worker.filter(|id| *id != 0 && !held.contains(id));
    let mut visible = BTreeSet::from([0]);
    let mut out = summary(t!("Read-only"));

    // A local verification is independent of the single transfer worker.
    // A stale nonterminal record alone does not prove an active download.
    let mut verifying: Vec<_> = state.downloads.values().filter(|d| d.verifying()).collect();
    verifying.sort_unstable_by_key(|d| d.app_id);
    if let Some(id) = worker {
        visible.insert(id);
        let current = state.downloads.get(&id).filter(|d| d.app_id == id
            && !matches!(d.phase, Phase::Queued | Phase::Done | Phase::Failed));
        // The worker identity may precede the first progress event, or
        // outlive its terminal event by a frame. Neither proves Preparing.
        let value = current.map_or_else(
            || t!("Unknown").to_owned(),
            |d| active_value(d, state.online(), &rate));
        out.push(info(title(state, id), value));
    }
    // Reserve every id before truncating the display, so a ninth verifying
    // item cannot reappear as a lower-priority queued/held/history item.
    let verified: Vec<_> = verifying.into_iter().filter(|d| visible.insert(d.app_id)).collect();
    for d in verified.into_iter().take(LIMIT) {
        out.push(info(title(state, d.app_id), active_value(d, state.online(), &rate)));
    }
    let queued: Vec<_> = state.download_queue.iter().copied().filter(|id| !held.contains(id))
        .filter(|&id| visible.insert(id)).collect();
    for id in queued.into_iter().take(LIMIT) {
        out.push(info(title(state, id), t!("Queued")));
    }
    let suspended: Vec<_> = held.iter().copied().filter(|&id| visible.insert(id)).collect();
    for id in suspended.into_iter().take(LIMIT) {
        out.push(info(title(state, id), t!("On hold")));
    }
    let mut results: Vec<_> = state.downloads.values()
        .filter(|d| matches!(d.phase, Phase::Done | Phase::Failed) && visible.insert(d.app_id)).collect();
    results.sort_unstable_by_key(|d| d.app_id);
    for d in results.into_iter().take(LIMIT) {
        // Never echo a provider's raw error, URL, install path, or notes.
        let value = if d.phase == Phase::Done && d.error.is_none() { t!("Completed") }
            else { t!("The last download did not finish.") };
        out.push(info(title(state, d.app_id), value));
    }
    let unresolved = state.downloads.values().any(|d| d.app_id == 0 || !visible.contains(&d.app_id))
        || state.download_queue.contains(&0) || held.contains(&0);
    let status = if !state.online() { t!("Offline") }
        else if unresolved { t!("Unknown") }
        else if visible.len() == 1 { t!("No active downloads") }
        else { t!("Read-only") };
    let shown = out.len() - 1;
    let total = visible.len() - 1;
    let detail = if shown < total { format!("{status} · {shown}/{total}") } else { status.to_owned() };
    out[0] = info(t!("Downloads"), detail);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session() -> client::State {
        client::State { phase: client::state::Phase::LoggedIn, steam_id: 5, ..Default::default() }
    }

    fn read(rows: &[Row]) -> Vec<(&str, &str)> {
        rows.iter().map(|row| match row {
            Row::Info { label, value } => (label.as_str(), value.as_str()),
            _ => panic!("queue snapshot emitted an action"),
        }).collect()
    }

    #[test]
    fn unavailable_loading_reconnecting_and_persistence_warning_are_not_empty() {
        let mut state = session();
        state.steam_id = 0;
        assert_eq!(ready(&state, true, None), Err(t!("Unavailable")));
        state.phase = client::state::Phase::Connecting;
        assert_eq!(ready(&state, true, None), Err(t!("Loading…")));
        state = session();
        assert_eq!(ready(&state, false, None), Err(t!("Loading…")));
        assert_eq!(ready(&state, true, Some("fixture warning")), Err("fixture warning"));
        state.account = "demo".to_owned();
        assert_eq!(ready(&state, true, None), Err(t!("Unavailable")));
        state = session();
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 1 };
        assert_eq!(ready(&state, true, None), Err(t!("Reconnecting…")));
        state.link = client::Link::Offline;
        assert_eq!(ready(&state, false, None), Ok(()));
        assert_eq!(ready(&state, true, None), Ok(()));
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Offline"))]);
        state.link = client::Link::Online;
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("No active downloads"))]);
    }

    #[test]
    fn real_worker_queue_held_and_terminal_are_distinct_and_read_only() {
        let mut state = session();
        state.download_queue = vec![0, 14, 11, 14, 9, 20];
        for (id, phase) in [(9, Phase::Downloading), (11, Phase::Done), (12, Phase::Done),
            (13, Phase::Failed), (20, Phase::Done), (22, Phase::Downloading), (23, Phase::Verifying)]
        {
            state.downloads.insert(id, DownloadStatus { app_id: id, phase, downloaded: 40,
                download_total: 80, speed: 63_000, disk_speed: 400, disk_done: 3, disk_total: 12,
                error: (id == 13).then(|| "private/path".into()), ..Default::default() });
        }
        let before = state.download_queue.clone();
        let rows = project(&state, &BTreeSet::from([20]), Some(9), |n| format!("wire:{n}"));
        let rows = read(&rows);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![t!("Downloads"), "#9", "#23", "#14", "#11", "#20", "#12", "#13"]);
        assert!(rows[1].1.contains("50%") && rows[1].1.contains("wire:63000"));
        assert!(rows[2].1.contains("25%") && !rows[2].1.contains("wire:"));
        assert_eq!(rows[3].1, t!("Queued"));
        assert_eq!(rows[5].1, t!("On hold"));
        assert_eq!(rows[6].1, t!("Completed"));
        assert!(!rows[7].1.contains("private/path"));
        assert_eq!(state.download_queue, before);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn direct_account_replacement_retires_queue_and_history_before_new_readout() {
        let mut state = session();
        state.held.catalog_ready = true;
        state.apply(&client::Event::DownloadQueue(vec![51]));
        state.apply(&client::Event::Download(DownloadStatus {
            app_id: 52, phase: Phase::Done, ..Default::default()
        }));
        let old_rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&old_rows).len(), 3);
        state.apply(&client::Event::LoggedIn { steam_id: 6, account: "fixture".into() });
        assert_eq!(ready(&state, state.held.catalog_ready, None), Err(t!("Loading…")));
        assert!(state.download_queue.is_empty() && state.downloads.is_empty());
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("No active downloads"))]);
    }

    #[test]
    fn stale_paused_and_offline_speed_never_become_wire_or_eta() {
        let mut d = DownloadStatus { phase: Phase::Downloading, speed: 1000, disk_speed: 500,
            ..Default::default() };
        let offline = active_value(&d, false, &|_| unreachable!());
        assert!(offline.contains(t!("Offline")) && offline.contains(t!("Unknown")));
        d.paused = true;
        let paused = active_value(&d, true, &|_| unreachable!());
        assert!(paused.contains(t!("Paused")) && paused.contains(t!("Unknown")));
        let state = session();
        let rows = project(&state, &BTreeSet::new(), Some(41), |_| unreachable!());
        assert_eq!(read(&rows)[1], ("#41", t!("Unknown")));
    }

    #[test]
    fn offline_published_hold_and_progress_do_not_require_online_catalog_or_invent_rate() {
        let mut state = session();
        state.link = client::Link::Offline;
        state.download_queue = vec![41, 42];
        state.downloads.insert(41, DownloadStatus {
            app_id: 41, phase: Phase::Downloading, downloaded: 25, download_total: 100,
            speed: 50_000, disk_speed: 30_000, ..Default::default()
        });
        assert!(ready(&state, false, None).is_ok());
        let rows = project(&state, &BTreeSet::from([43]), Some(41), |_| panic!("offline rate"));
        let rows = read(&rows);
        assert_eq!(rows[0], (t!("Downloads"), t!("Offline")));
        assert_eq!(rows[1].0, "#41");
        assert!(rows[1].1.contains("25%") && rows[1].1.contains(t!("Unknown")));
        assert_eq!(rows[2], ("#42", t!("Queued")));
        assert_eq!(rows[3], ("#43", t!("On hold")));
    }

    #[test]
    fn unowned_nonterminal_snapshot_and_retired_worker_are_unknown_not_empty_or_preparing() {
        let mut state = session();
        state.downloads.insert(99, DownloadStatus {
            app_id: 99, phase: Phase::Downloading, ..Default::default()
        });
        let rows = project(&state, &BTreeSet::new(), None, |_| unreachable!());
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unknown"))]);
        state.downloads.insert(99, DownloadStatus {
            app_id: 99, phase: Phase::Done, ..Default::default()
        });
        let rows = project(&state, &BTreeSet::new(), Some(99), |_| unreachable!());
        assert_eq!(read(&rows)[1], ("#99", t!("Unknown")));
    }

    #[test]
    fn display_limit_reserves_all_ids_and_reports_partial_count() {
        let mut state = session();
        for id in 1..=10 {
            state.downloads.insert(id, DownloadStatus {
                app_id: id, phase: Phase::Verifying, ..Default::default()
            });
        }
        state.download_queue = vec![9, 10, 11, 12, 11];
        let rows = project(&state, &BTreeSet::from([10, 13]), None, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows[0].1, format!("{} · 11/13", t!("Read-only")));
        assert_eq!(rows.len(), 12);
        assert!(!rows.iter().any(|(label, _)| matches!(*label, "#9" | "#10")));
        assert_eq!(rows[9], ("#11", t!("Queued")));
        assert_eq!(rows[10], ("#12", t!("Queued")));
        assert_eq!(rows[11], ("#13", t!("On hold")));
    }


    #[test]
    fn production_adapter_uses_event_state_and_never_claims_an_absent_provider() {
        let downloads = Downloads::new(Default::default());
        let mut state = session();
        let rows = unavailable();
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        state.apply(&client::Event::Link(client::Link::Offline));
        state.apply(&client::Event::DownloadQueue(vec![71, 72]));
        let rows = super::read(&downloads, &state, false);
        if client::STANDALONE_ARM {
            assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Offline")),
                ("#71", t!("Queued")), ("#72", t!("Queued"))]);
        } else {
            assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        }
        let rows = super::read(&downloads, &state, true);
        assert_eq!(read(&rows), vec![(t!("Downloads"), t!("Unavailable"))]);
        assert_eq!(state.download_queue, vec![71, 72]);
    }

}
