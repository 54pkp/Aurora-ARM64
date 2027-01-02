//! Verification never starts a repair. Keep the installed copy and
//! cancellation decision attached until the session consumes the result.
use crate::{Event, Sink};
use local::manage::{Progress, VerifyReport};
use local::odin_storage::{GameTarget, LibraryId, StorageError};
use model::{AppId, InstalledGame};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

pub(super) struct LegacyVerifyReceipt {
    pub(super) issued: u64,
    pub(super) install_dir: PathBuf,
    pub(super) volume: Option<LibraryId>,
}

// Tokio may poll the worker before an already queued CancelVerify. Inspect
// only the commands waiting at delivery. Leave their order and metadata
// untouched, and never apply a later check's cancellation to this one.
pub(super) fn cancel_waiting(cmds: &mut super::Cmds, login: u64, app: AppId) -> bool {
    for _ in 0..cmds.rx.len() {
        let Ok(item) = cmds.rx.try_recv() else { break };
        cmds.deferred.push_back(item);
    }
    cmds.deferred.iter().filter(|item| item.issued > login).find_map(|item| {
        match &item.command {
            crate::Command::CancelVerify { app_id } if *app_id == app => Some(true),
            crate::Command::VerifyGame { game, .. } if game.app_id == app => Some(false),
            // A later scoped verification is also a new check. The legacy
            // AppID-only Cancel must not cross that request boundary.
            crate::Command::VerifyGameScoped { request } if request.app_id() == app => Some(false),
            _ => None,
        }
    }).unwrap_or(false)
}

// Queue order is preserved for all runnable titles. A check never races
// the updater for the same title, including automatic updates.
#[cfg(test)]
pub(super) fn next_ready<T>(
    queue: &mut std::collections::VecDeque<T>, mut busy: impl FnMut(&T) -> bool,
) -> Option<T> {
    let index = queue.iter().position(|item| !busy(item))?;
    queue.remove(index)
}

// Cancellation can arrive after hashing, while the receipt waits in vf_rx.
// Do not leave a list of repair candidates on a cancelled or partial result.
pub(super) fn finish(progress: &Progress, report: VerifyReport, updating: bool) -> VerifyReport {
    finish_with_current_copy(progress, report, updating, || true)
}

// Scoped verify already supplies its identity gate. The legacy Downloads
// row must confirm the original copy again after the worker hands it back.
pub(super) fn finish_with_current_copy(
    progress: &Progress,
    mut report: VerifyReport,
    updating: bool,
    copy_current: impl FnOnce() -> bool,
) -> VerifyReport {
    if report.cancelled || progress.cancel.load(Ordering::Acquire) {
        report = VerifyReport::default();
        report.cancelled = true;
    } else if updating
        || local::odin_verify::classify(&report) == local::odin_verify::Outcome::Incomplete
        || progress.done_bytes.load(Ordering::Relaxed) != progress.total_bytes.load(Ordering::Relaxed)
        || !copy_current()
    {
        return VerifyReport::default();
    }
    report
}

// Worker completion is observed directly. A failed blocking task cannot
// strand the app in Verifying, and logout closes the per-session receiver.
pub(super) fn start(
    game: InstalledGame,
    steam_root: PathBuf,
    selection: Result<LibraryId, StorageError>,
    progress: Arc<Progress>,
    files: super::cloud_policy::CopyUse,
    sink: Sink,
    qa_request: Option<crate::VerifyQaRequest>,
    tx: UnboundedSender<(AppId, Arc<Progress>, VerifyReport, Option<crate::VerifyQaRequest>)>,
) {
    start_worker(game.app_id, progress, sink, qa_request, tx, move |worker| {
        // Keep the same copy reserved even if the actor drops the task.
        if !files.matches(&game.install_dir) { return VerifyReport::default(); }
        verify(&steam_root, &game, &worker, selection).unwrap_or_default()
    });
}

// Keep worker identity in every receipt, even after a blocking-task panic.
// A retired receiver instead cancels the original job without publishing.
// In-memory tests use this same observer without opening an installed copy.
fn start_worker(
    app_id: AppId,
    progress: Arc<Progress>,
    sink: Sink,
    qa_request: Option<crate::VerifyQaRequest>,
    tx: UnboundedSender<(AppId, Arc<Progress>, VerifyReport, Option<crate::VerifyQaRequest>)>,
    verify_job: impl FnOnce(Arc<Progress>) -> VerifyReport + Send + 'static,
) {
    tokio::spawn(async move {
        if tx.is_closed() {
            progress.cancel.store(true, Ordering::Release);
            return;
        }
        let worker = progress.clone();
        let mut task = tokio::task::spawn_blocking(move || verify_job(worker));
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    progress.cancel.store(true, Ordering::Release);
                    break;
                }
                result = &mut task => {
                    super::qa_verify::worker_finished(app_id, qa_request);
                    let _ = tx.send((app_id, progress.clone(), result.unwrap_or_default(), qa_request));
                    break;
                }
                _ = tick.tick() => {
                    // Keep the last readout until the terminal receipt, but
                    // never publish a new numeric sample after cancellation.
                    if !progress.cancel.load(Ordering::Acquire) {
                        sink(Event::Download(legacy_verify_progress(app_id, &progress)));
                    }
                }
            }
        }
    });
}

/// The legacy Download-shaped observation is app-level only. Independent
/// atomic counters can be inconsistent; an unknown denominator is not 100%.
fn legacy_verify_progress(app_id: AppId, progress: &Progress) -> model::DownloadStatus {
    let done = progress.done_bytes.load(Ordering::Acquire);
    let total = progress.total_bytes.load(Ordering::Acquire);
    model::DownloadStatus {
        app_id,
        phase: model::DownloadPhase::Verifying,
        disk_done: done,
        disk_total: if done <= total { total } else { 0 },
        ..Default::default()
    }
}

// The installed-depot reader deliberately skips unreadable rows for
// browsing. Verification must not call the remaining subset "all files".
fn single<'a>(obj: &'a vdf::Obj, key: &str) -> Option<&'a vdf::Value> {
    let mut matches = obj.iter().filter(|(name, _)| name.eq_ignore_ascii_case(key));
    let (_, value) = matches.next()?;
    matches.next().is_none().then_some(value)
}

fn check_list(text: &str, app: AppId, folder: &str, updated: Option<u64>) -> Option<()> {
    let doc = vdf::parse(text).ok()?;
    let state = single(&doc, "AppState")?.as_obj()?;
    if app == 0 || single(state, "appid")?.as_str()?.trim().parse::<AppId>().ok()? != app
        || single(state, "installdir")?.as_str()? != folder
    {
        return None;
    }
    let last = if state.get("LastUpdated").is_some() {
        Some(single(state, "LastUpdated")?.as_str()?.trim().parse::<u64>().ok()?).filter(|v| *v > 0)
    } else {
        None
    };
    if last != updated {
        return None;
    }
    let depots = single(state, "InstalledDepots")?.as_obj()?;
    let mut seen = std::collections::HashSet::new();
    for (key, entry) in depots.iter() {
        let id = key.parse::<u32>().ok()?;
        let manifest = single(entry.as_obj()?, "manifest")?.as_str()?.trim().parse::<u64>().ok()?;
        if id == 0 || manifest == 0 || !seen.insert(id) {
            return None;
        }
    }
    (!seen.is_empty()).then_some(())
}

// A replacement directory can have the same name and identical ACF bytes.
// Pin the specific copy for the check, including on an offline login.
fn verify(
    root: &Path,
    game: &InstalledGame,
    progress: &Progress,
    selection: Result<LibraryId, StorageError>,
) -> Option<VerifyReport> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let id = selection.ok()?;
    if progress.cancel.load(Ordering::Acquire) { return None; }
    let folder = game.install_dir.file_name()?.to_str()?;
    let library = local::odin_storage::recheck(&game.library, Some(&id)).ok()?;
    let original = library.check_game(folder, GameTarget::Existing).ok()??;
    let stamp = |m: std::fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec());
    let before = stamp(original.metadata().ok()?);
    let acf = format!("/proc/self/fd/{}/appmanifest_{}.acf", library.steamapps().as_raw_fd(), game.app_id);
    let expected = std::fs::symlink_metadata(&acf).ok()?;
    if !expected.is_file() { return None; }
    let mut file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&acf).ok()?;
    let meta = file.metadata().ok()?;
    let acf_stamp = stamp(expected);
    if !meta.is_file() || stamp(meta) != acf_stamp {
        return None;
    }
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    check_list(&text, game.app_id, folder, game.last_updated)?;
    drop(text);

    let report = local::manage::verify_selected(root, game, progress, Ok(id.clone()));
    if report.cancelled {
        return Some(report);
    }
    let live = local::odin_storage::recheck(&game.library, Some(&id)).ok()?;
    let current = live.check_game(folder, GameTarget::Existing).ok()??;
    if before != stamp(current.metadata().ok()?)
        || acf_stamp != stamp(std::fs::symlink_metadata(&acf).ok()?)
    {
        return None;
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use local::odin_verify::{Outcome, classify};

    #[test]
    fn verify_cancellation_already_enqueued_is_seen_without_reordering() {
        use super::super::{CloudInbox, Cmds, Queued};
        use crate::Command;
        let cloud = CloudInbox::default();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cmds = Cmds { rx, cloud: cloud.clone(), voice_rooms: Default::default(), auto_downloads: true, remember_login: true, deferred: Default::default() };
        let cancel = |app_id| Queued::new(Command::CancelVerify { app_id }, &cloud);
        cmds.deferred.push_back(cancel(7));
        let login = crate::download::held::ticket();
        assert!(tx.send(cancel(9)).is_ok());
        assert!(!cancel_waiting(&mut cmds, login, 7));
        assert!(tx.send(cancel(7)).is_ok());
        assert!(cancel_waiting(&mut cmds, login, 7));
        assert!(cancel_waiting(&mut cmds, login, 9));
        assert_eq!(cmds.deferred.len(), 3);
        assert!(cmds.deferred[0].issued < login);
        assert!(cmds.deferred[1].issued < cmds.deferred[2].issued);
    }

    #[test]
    fn w53_legacy_cancel_never_crosses_a_new_scoped_verify_request() {
        use super::super::{CloudInbox, Cmds, Queued};
        use crate::Command;
        let cloud = CloudInbox::default();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cmds = Cmds { rx, cloud: cloud.clone(), voice_rooms: Default::default(),
            auto_downloads: true, remember_login: true, deferred: Default::default() };
        let login = crate::download::held::ticket();
        let request = crate::w28_integrity_fixture(7, 10, 42, 1, 1).request;
        assert!(tx.send(Queued::new(Command::VerifyGameScoped { request }, &cloud)).is_ok());
        assert!(tx.send(Queued::new(Command::CancelVerify { app_id: 42 }, &cloud)).is_ok());
        assert!(!cancel_waiting(&mut cmds, login, 42));
        assert_eq!(cmds.deferred.len(), 2);
        assert!(matches!(&cmds.deferred[0].command, Command::VerifyGameScoped { .. }));
    }

    #[test]
    fn w53_legacy_progress_does_not_claim_full_bar_from_inconsistent_counters() {
        let p = Progress::default();
        p.done_bytes.store(101, Ordering::Release);
        p.total_bytes.store(100, Ordering::Release);
        let inconsistent = legacy_verify_progress(42, &p);
        assert_eq!((inconsistent.app_id, inconsistent.disk_done, inconsistent.disk_total), (42, 101, 0));
        assert!(inconsistent.verifying() && inconsistent.install_dir.is_none());
        p.total_bytes.store(200, Ordering::Release);
        let current = legacy_verify_progress(42, &p);
        assert_eq!((current.disk_done, current.disk_total), (101, 200));
    }

    #[test]
    fn verify_never_dispatches_a_writer_for_the_active_check() {
        let mut queue = std::collections::VecDeque::from([7, 9, 8]);
        assert_eq!(next_ready(&mut queue, |id| *id != 9), Some(9));
        assert_eq!(next_ready(&mut queue, |_| true), None);
        assert_eq!(next_ready(&mut queue, |_| false), Some(7));
        assert_eq!(next_ready(&mut queue, |_| false), Some(8));
    }

    #[test]
    fn verify_partial_review_is_discarded_but_complete_review_survives() {
        let p = Progress::default();
        let mut report = VerifyReport::default();
        report.files = 1;
        report.missing.push("content".into());
        assert_eq!(classify(&finish(&p, report.clone(), false)), Outcome::NeedsReview(1));
        report.unchecked_depots.push(3);
        let incomplete = finish(&p, report, false);
        assert!(incomplete.missing.is_empty());
        assert_eq!(classify(&incomplete), Outcome::Incomplete);
    }

    #[test]
    fn verify_cancel_in_delivery_gap_discards_success_and_repair_results() {
        for missing in [false, true] {
            let p = Progress::default();
            let mut report = VerifyReport::default();
            report.files = 1;
            if missing {
                report.missing.push("content".into());
            } else {
                report.ok = 1;
            }
            p.cancel.store(true, Ordering::Release);
            let result = finish(&p, report, false);
            assert_eq!(classify(&result), Outcome::Cancelled);
            assert!(result.missing.is_empty() && result.ok == 0);
        }
    }

    #[test]
    fn verify_incomplete_io_never_offers_repair() {
        let p = Progress::default();
        p.total_bytes.store(9, Ordering::Relaxed);
        p.done_bytes.store(8, Ordering::Relaxed);
        let mut report = VerifyReport::default();
        report.files = 1;
        report.ok = 1;
        assert_eq!(classify(&finish(&p, report, false)), Outcome::Incomplete);
    }

    #[test]
    fn verify_old_check_is_obsolete_if_an_update_started_before_delivery() {
        let p = Progress::default();
        let mut report = VerifyReport::default();
        report.files = 1;
        report.missing.push("blob".into());
        let result = finish(&p, report, true);
        assert_eq!(classify(&result), Outcome::Incomplete);
        assert!(result.missing.is_empty());
    }

    #[test]
    fn w53_m43m_legacy_terminal_requires_current_copy_after_worker_completed() {
        for missing in [false, true] {
            let p = Progress::default();
            p.total_bytes.store(9, Ordering::Relaxed);
            p.done_bytes.store(9, Ordering::Relaxed);
            let mut report = VerifyReport::default();
            report.files = 1;
            if missing {
                report.missing.push("content/owned.bin".into());
            } else {
                report.ok = 1;
            }
            let expected = if missing { Outcome::NeedsReview(1) } else { Outcome::Passed };
            assert_eq!(classify(&report), expected);

            // The worker completed on the original game, then its mount or
            // copy was replaced before the actor consumed the queued receipt.
            let stale = finish_with_current_copy(&p, report.clone(), false, || false);
            assert_eq!(classify(&stale), Outcome::Incomplete);
            assert_eq!(stale.files, 0);
            assert!(stale.missing.is_empty());

            // A fresh receipt for a current copy is not blocked by the old one.
            let fresh = finish_with_current_copy(&p, report, false, || true);
            assert_eq!(classify(&fresh), expected);
        }
    }

    #[test]
    fn w53_m43m_legacy_terminal_keeps_cancellation_and_update_precedence() {
        let p = Progress::default();
        p.total_bytes.store(9, Ordering::Relaxed);
        p.done_bytes.store(9, Ordering::Relaxed);
        let mut report = VerifyReport::default();
        report.files = 1;
        report.missing.push("content".into());
        let do_not_probe = || panic!("ineligible receipt must not probe the copy again");

        p.cancel.store(true, Ordering::Release);
        let cancelled = finish_with_current_copy(&p, report.clone(), true, do_not_probe);
        assert_eq!(classify(&cancelled), Outcome::Cancelled);
        assert!(cancelled.missing.is_empty());
        p.cancel.store(false, Ordering::Release);
        let updating = finish_with_current_copy(&p, report.clone(), true, do_not_probe);
        assert_eq!(classify(&updating), Outcome::Incomplete);
        assert!(updating.missing.is_empty());
        p.done_bytes.store(8, Ordering::Relaxed);
        let partial = finish_with_current_copy(&p, report, false, do_not_probe);
        assert_eq!(classify(&partial), Outcome::Incomplete);
        assert!(partial.missing.is_empty());
    }

    #[test]
    fn verify_worker_panic_finishes_then_same_app_retries_with_fresh_progress() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        runtime.block_on(async {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let old = Arc::new(Progress::default());
            let fresh = Arc::new(Progress::default());
            let (release, wait) = std::sync::mpsc::channel();
            let (events, mut samples) = tokio::sync::mpsc::unbounded_channel();

            start_worker(42, old.clone(), Arc::new(move |event| {
                if let Event::Download(status) = event { let _ = events.send(status); }
            }), None, tx.clone(), move |_| {
                wait.recv().unwrap();
                panic!("synthetic verify worker abort");
            });
            let first = tokio::time::timeout(Duration::from_secs(3), samples.recv()).await.unwrap().unwrap();
            assert_eq!((first.app_id, first.disk_done, first.disk_total), (42, 0, 0));
            assert!(first.verifying());
            release.send(()).unwrap();
            let (app, owner, report, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
            assert_eq!(app, 42);
            assert!(Arc::ptr_eq(&owner, &old) && !Arc::ptr_eq(&owner, &fresh));
            assert_eq!(classify(&finish(&owner, report, false)), Outcome::Incomplete);
            tokio::time::timeout(Duration::from_secs(3), async {
                while samples.recv().await.is_some() {}
            }).await.unwrap();

            start_worker(42, fresh.clone(), Arc::new(|_| {}), None, tx, |worker| {
                worker.total_bytes.store(8, Ordering::Release);
                worker.done_bytes.store(8, Ordering::Release);
                let mut report = VerifyReport::default();
                report.files = 1;
                report.ok = 1;
                report
            });
            let (app, owner, report, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
            assert_eq!(app, 42);
            assert!(Arc::ptr_eq(&owner, &fresh) && !Arc::ptr_eq(&owner, &old));
            assert_eq!(classify(&finish(&owner, report, false)), Outcome::Passed);
            assert!(tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().is_none());
        });
    }

    #[test]
    fn verify_receiver_close_cancels_original_live_worker_and_stops_its_progress() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        runtime.block_on(async {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let (entered, running) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            let (stopped, examined) = tokio::sync::oneshot::channel();
            let (events, mut samples) = tokio::sync::mpsc::unbounded_channel();
            let old = Arc::new(Progress::default());
            let fresh = Arc::new(Progress::default());

            start_worker(42, old.clone(), Arc::new(move |event| {
                if let Event::Download(status) = event { let _ = events.send(status); }
            }), None, tx, move |worker| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
                stopped.send(worker.cancel.load(Ordering::Acquire)).unwrap();
                let mut report = VerifyReport::default();
                report.files = 1;
                report.ok = 1;
                report
            });
            tokio::time::timeout(Duration::from_secs(3), running).await.unwrap().unwrap();
            let first = tokio::time::timeout(Duration::from_secs(3), samples.recv()).await.unwrap().unwrap();
            assert!(first.verifying());
            drop(rx);
            tokio::time::timeout(Duration::from_secs(3), async {
                while samples.recv().await.is_some() {}
            }).await.unwrap();
            release.send(()).unwrap();
            assert!(tokio::time::timeout(Duration::from_secs(3), examined).await.unwrap().unwrap());
            assert!(old.cancel.load(Ordering::Acquire));
            assert!(!fresh.cancel.load(Ordering::Acquire));
        });
    }

    #[test]
    fn verify_all_installed_depots_must_be_identifiable() {
        let check = |rows| {
            let text = format!(r#""AppState" {{ "appid" "42" "installdir" "slot" "LastUpdated" "9"
                "InstalledDepots" {{ "15" {{ "manifest" "500" }} {rows} }} }}"#);
            check_list(&text, 42, "slot", Some(9)).is_some()
        };
        assert!(check(r#""16" { "manifest" "18446744073709551615" }"#));
        for row in [
            r#""16" { "size" "12" }"#,
            r#""16" { "manifest" "0" }"#,
            r#""015" { "manifest" "501" }"#,
            r#""16" { "manifest" "502" "Manifest" "503" }"#,
        ] {
            assert!(!check(row));
        }
    }

    #[test]
    fn verify_cancelled_app_late_failure_keeps_other_app_and_retry_receipts_separate() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        runtime.block_on(async {
            // Both worker error and an otherwise reviewable report can arrive
            // after Stop. A second AppID is live while the first is retiring.
            for failed in [true, false] {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                let old = Arc::new(Progress::default());
                let other = Arc::new(Progress::default());
                let retry = Arc::new(Progress::default());
                let (release, wait) = std::sync::mpsc::channel();
                let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
                start_worker(42, old.clone(), Arc::new(move |event| {
                    if let Event::Download(status) = event { let _ = event_tx.send(status); }
                }), None, tx.clone(), move |_| {
                    wait.recv().unwrap();
                    if failed { panic!("synthetic cancelled worker failure"); }
                    let mut report = VerifyReport::default();
                    report.files = 1;
                    report.missing = vec!["content".into()];
                    report
                });
                let sample = tokio::time::timeout(Duration::from_secs(3), event_rx.recv()).await.unwrap().unwrap();
                assert_eq!(sample.app_id, 42);
                assert!(sample.verifying());
                old.cancel.store(true, Ordering::Release);

                start_worker(9, other.clone(), Arc::new(|_| {}), None, tx.clone(), |p| {
                    p.total_bytes.store(4, Ordering::Release);
                    p.done_bytes.store(4, Ordering::Release);
                    let mut report = VerifyReport::default();
                    report.files = 1;
                    report.ok = 1;
                    report
                });
                let (app, owner, report, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
                assert_eq!(app, 9);
                assert!(Arc::ptr_eq(&other, &owner));
                assert!(!other.cancel.load(Ordering::Acquire));
                assert_eq!(classify(&finish(&owner, report, false)), Outcome::Passed);

                release.send(()).unwrap();
                let (app, owner, report, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
                assert_eq!(app, 42);
                assert!(Arc::ptr_eq(&old, &owner) && !Arc::ptr_eq(&retry, &owner));
                let cancelled = finish(&owner, report, false);
                assert_eq!(classify(&cancelled), Outcome::Cancelled);
                assert!(cancelled.missing.is_empty() && cancelled.ok == 0);
                // The cancelled worker's event stream closes at its terminal.
                assert!(tokio::time::timeout(Duration::from_secs(3), event_rx.recv()).await.unwrap().is_none());

                // As in the actor, retry only after the old receipt retires.
                start_worker(42, retry.clone(), Arc::new(|_| {}), None, tx, |p| {
                    p.total_bytes.store(8, Ordering::Release);
                    p.done_bytes.store(8, Ordering::Release);
                    let mut report = VerifyReport::default();
                    report.files = 1;
                    report.ok = 1;
                    report
                });
                let (app, owner, report, _) = tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap();
                assert_eq!(app, 42);
                assert!(Arc::ptr_eq(&retry, &owner) && !Arc::ptr_eq(&old, &owner));
                assert!(!retry.cancel.load(Ordering::Acquire));
                assert_eq!(classify(&finish(&owner, report, false)), Outcome::Passed);
                assert!(tokio::time::timeout(Duration::from_secs(3), rx.recv()).await.unwrap().is_none());
            }
        });
    }
}
