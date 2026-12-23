//! Account-scoped, read-only snapshot for native Settings → Downloads.
use super::{Downloads, Row};
use i18n::t;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use model::{AppId, DownloadPhase as Phase, DownloadStatus};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::collections::{BTreeMap, BTreeSet};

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
        let held_rows = fold_holds(held.rows.iter().map(|row| {
            (row.request.app_id, hold_tag(&row.reason))
        }));
        let worker = held.worker().map(|(id, _)| WorkerView {
            id,
            pause: PauseHint::from_snapshot(held.paused_for_game(id),
                held.paused.as_ref().is_some_and(|(app, _)| *app == id)),
        });
        project_details(state, &held_rows, worker, |bytes| downloads.tv_rate(bytes))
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

// Preserve typed held evidence without copying a path, URL, error body,
// request parameters, confirmation step, or control capability into Settings.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldTag {
    #[cfg(test)]
    Generic,
    Waiting, Paused, PausedFailure, Failed, Unknown,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn hold_tag(reason: &client::download::held::Reason) -> HoldTag {
    use client::download::held::Reason;
    match reason {
        Reason::Saved => HoldTag::Waiting,
        Reason::Paused => HoldTag::Paused,
        Reason::PausedFailure(_) => HoldTag::PausedFailure,
        Reason::Storage(_) | Reason::Transfer(_) => HoldTag::Failed,
        Reason::Legacy | Reason::NotReady | Reason::ReleaseChanged => HoldTag::Unknown,
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl HoldTag {
    fn label(self) -> String {
        let reason = match self {
            #[cfg(test)]
            Self::Generic => return t!("On hold").to_owned(),
            Self::Waiting => t!("Waiting for the library or automatic downloads"),
            Self::Paused => t!("Paused"),
            Self::PausedFailure => t!("Download failed while paused. Review before resuming."),
            Self::Failed => t!("The last download did not finish."),
            Self::Unknown => t!("Unknown"),
        };
        format!("{} · {reason}", t!("On hold"))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn fold_holds(rows: impl IntoIterator<Item = (AppId, HoldTag)>) -> BTreeMap<AppId, HoldTag> {
    let mut out = BTreeMap::new();
    for (id, tag) in rows {
        out.entry(id).and_modify(|old| {
            if *old != tag { *old = HoldTag::Unknown; }
        }).or_insert(tag);
    }
    out
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseHint { None, Gameplay, Storage, Unknown }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PauseHint {
    fn from_snapshot(gameplay: bool, storage: bool) -> Self {
        match (gameplay, storage) {
            (false, false) => Self::None,
            (true, false) => Self::Gameplay,
            (false, true) => Self::Storage,
            (true, true) => Self::Unknown,
        }
    }

    fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Gameplay => Some(t!("Downloads paused while you play")),
            Self::Storage => Some(t!("Paused")),
            // Both markers prove a pause, but do not identify one cause.
            Self::Unknown => Some(t!("Paused")),
        }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy)]
struct WorkerView { id: AppId, pause: PauseHint }

#[cfg(test)]
fn active_value(d: &DownloadStatus, online: bool, rate: &impl Fn(u64) -> String) -> String {
    active_with_hint(d, online, PauseHint::None, rate)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn active_with_hint(d: &DownloadStatus, online: bool, hint: PauseHint, rate: &impl Fn(u64) -> String) -> String {
    let activity = if d.error.is_some() {
        t!("The last download did not finish.").to_owned()
    } else if d.phase == Phase::Finishing {
        t!("Finishing…").to_owned()
    } else if let Some(label) = hint.label() {
        label.to_owned()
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
    // The worker's policy/storage pause can be published before its
    // DownloadStatus counters drain. Never present old live rates or ETA.
    let (net, disk) = if hint == PauseHint::None {
        crate::builtin::downloads::live_rates(d, online)
    } else {
        (0, 0)
    };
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

#[cfg(test)]
fn project(
    state: &client::State, held: &BTreeSet<AppId>, worker: Option<AppId>,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    let held = fold_holds(held.iter().map(|&id| (id, HoldTag::Generic)));
    project_details(state, &held, worker.map(|id| WorkerView { id, pause: PauseHint::None }), rate)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn project_details(
    state: &client::State, held: &BTreeMap<AppId, HoldTag>, worker: Option<WorkerView>,
    rate: impl Fn(u64) -> String,
) -> Vec<Row> {
    let mut worker_conflict = worker.is_some_and(|worker| worker.id == 0);
    let worker = worker.filter(|worker| worker.id != 0);
    let mut visible = BTreeSet::from([0]);
    let mut out = summary(t!("Read-only"));

    // A local verification is independent of the single transfer worker.
    // A stale nonterminal record alone does not prove an active download.
    let mut verifying: Vec<_> = state.downloads.values().filter(|d| d.verifying()).collect();
    verifying.sort_unstable_by_key(|d| d.app_id);
    if let Some(WorkerView { id, pause }) = worker {
        visible.insert(id);
        let status = state.downloads.get(&id);
        let conflict = held.contains_key(&id) || state.download_queue.contains(&id)
            || status.is_some_and(|d| d.app_id != id
                || matches!(d.phase, Phase::Queued | Phase::Done | Phase::Failed | Phase::Verifying));
        worker_conflict |= conflict;
        // A transient queue/held/worker disagreement cannot prove which
        // operation owns these counters. Do not guess, and emit one row.
        let value = if conflict {
            t!("Unknown").to_owned()
        } else {
            // Worker identity may precede progress. An observed pause
            // can be shown, but not invented bytes.
            status.map_or_else(
                || pause.label().map_or_else(|| t!("Unknown").to_owned(),
                    |reason| format!("{reason} · {}", t!("Unknown"))),
                |d| active_with_hint(d, state.online(), pause, &rate))
        };
        out.push(info(title(state, id), value));
    }
    // Reserve every id before truncating the display, so a ninth verifying
    // item cannot reappear as a lower-priority queued/held/history item.
    let verified: Vec<_> = verifying.into_iter().filter(|d| visible.insert(d.app_id)).collect();
    for d in verified.into_iter().take(LIMIT) {
        out.push(info(title(state, d.app_id), active_with_hint(d, state.online(), PauseHint::None, &rate)));
    }
    let queued: Vec<_> = state.download_queue.iter().copied().filter(|id| !held.contains_key(id))
        .filter(|&id| visible.insert(id)).collect();
    for id in queued.into_iter().take(LIMIT) {
        out.push(info(title(state, id), t!("Queued")));
    }
    let suspended: Vec<_> = held.iter().map(|(&id, &tag)| (id, tag))
        .filter(|&(id, _)| visible.insert(id)).collect();
    for (id, tag) in suspended.into_iter().take(LIMIT) {
        out.push(info(title(state, id), tag.label()));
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
    let unresolved = worker_conflict || state.downloads.values().any(|d| d.app_id == 0 || !visible.contains(&d.app_id))
        || state.download_queue.contains(&0) || held.contains_key(&0);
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
        state.download_queue = vec![0, 14, 11, 14, 20];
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
        state.download_queue = vec![42];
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


    #[test]
    fn typed_held_rows_keep_pause_failure_and_conflict_without_raw_fields() {
        let state = session();
        let held = fold_holds([
            (1, HoldTag::Waiting), (2, HoldTag::Paused), (3, HoldTag::PausedFailure),
            (4, HoldTag::Failed), (5, HoldTag::Paused), (5, HoldTag::Waiting),
            (6, HoldTag::Paused), (6, HoldTag::Paused),
        ]);
        let rows = project_details(&state, &held, None, |_| unreachable!());
        let rows = read(&rows);
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[1].1, HoldTag::Waiting.label());
        assert_eq!(rows[2].1, HoldTag::Paused.label());
        assert_eq!(rows[3].1, HoldTag::PausedFailure.label());
        assert_eq!(rows[4].1, HoldTag::Failed.label());
        assert_eq!(rows[5].1, HoldTag::Unknown.label());
        assert_eq!(rows[6].1, HoldTag::Paused.label());
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn real_held_reason_drops_sensitive_details() {
        use client::download::held::Reason;
        for reason in [Reason::Storage("private/path".into()), Reason::Transfer("private/path".into()),
            Reason::PausedFailure(Some("private/path".into()))]
        {
            let label = hold_tag(&reason).label();
            assert!(!label.contains("private/path"));
        }
        assert_eq!(hold_tag(&Reason::Saved), HoldTag::Waiting);
        assert_eq!(hold_tag(&Reason::Paused), HoldTag::Paused);
        assert_eq!(hold_tag(&Reason::NotReady), HoldTag::Unknown);
    }

    #[test]
    fn authoritative_worker_pause_masks_stale_rate_and_eta_before_status_catches_up() {
        let d = DownloadStatus { app_id: 1, phase: Phase::Downloading, downloaded: 25,
            download_total: 100, speed: 63_000, disk_speed: 500, paused: false, ..Default::default() };
        for flags in [(true, false), (false, true), (true, true)] {
            let hint = PauseHint::from_snapshot(flags.0, flags.1);
            let value = active_with_hint(&d, true, hint, &|_| panic!("stale network rate"));
            assert!(value.contains(hint.label().unwrap()));
            assert!(value.contains("25%") && value.contains(t!("Unknown")));
            assert!(!value.contains("500"));
        }
        assert_eq!(PauseHint::from_snapshot(false, false), PauseHint::None);
        // The readout must also honor the marker before the first progress event.
        let rows = project_details(&session(), &BTreeMap::new(),
            Some(WorkerView { id: 1, pause: PauseHint::Gameplay }), |_| unreachable!());
        assert!(read(&rows)[1].1.contains(t!("Downloads paused while you play")));
    }

    #[test]
    fn worker_overlap_never_projects_other_operations_as_live_progress() {
        let mut state = session();
        state.downloads.insert(1, DownloadStatus { app_id: 1, phase: Phase::Downloading,
            downloaded: 10, download_total: 20, speed: 63_000, ..Default::default() });
        let worker = Some(WorkerView { id: 1, pause: PauseHint::None });
        state.download_queue = vec![1];
        let rows = project_details(&state, &BTreeMap::new(), worker, |_| panic!("conflicted queue"));
        assert_eq!(read(&rows)[0].1, t!("Unknown"));
        assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        state.download_queue.clear();
        let rows = project_details(&state, &fold_holds([(1, HoldTag::Paused)]), worker,
            |_| panic!("conflicted held"));
        assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        for phase in [Phase::Verifying, Phase::Done, Phase::Failed, Phase::Queued] {
            state.downloads.get_mut(&1).unwrap().phase = phase;
            let rows = project_details(&state, &BTreeMap::new(),
                Some(WorkerView { id: 1, pause: PauseHint::Gameplay }),
                |_| panic!("conflicted status"));
            assert_eq!(read(&rows)[0].1, t!("Unknown"));
            assert_eq!(&read(&rows)[1..], &[("#1", t!("Unknown"))]);
        }
    }

}
