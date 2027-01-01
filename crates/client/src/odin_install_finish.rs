//! The depot can finish before the install manifest is published.
//! Only DownloadFinished, sent after the worker result, is terminal.
use model::{DownloadPhase, DownloadStatus};

pub(crate) fn pending(status: &mut DownloadStatus) {
    if status.phase == DownloadPhase::Done {
        status.phase = DownloadPhase::Finishing;
    }
    if status.phase == DownloadPhase::Finishing {
        // The sliding window may still include network and disk activity.
        status.speed = 0;
        status.disk_speed = 0;
        status.paused = false;
    }
}

pub(crate) fn publishing(progress: &depot::Progress) -> bool {
    matches!(progress.phase(), depot::Phase::Finishing | depot::Phase::Done)
}

// A delayed button can arrive after the last progress poll. Hold the same
// mutex as Progress::set_phase until the worker can see the cancel flag.
// A rejected cancellation must not remove the active request or its receipt.
// Once the worker has already ended or cancellation was already recorded,
// ignore duplicate cancel requests so failed/cancelled transfers never emit
// redundant rollback/cancel responses.
pub(crate) fn cancel_transfer(progress: &depot::Progress) -> bool {
    let phase = progress.phase.lock().unwrap();
    if matches!(*phase, depot::Phase::Finishing | depot::Phase::Done)
        || progress.ended.load(std::sync::atomic::Ordering::Acquire)
    {
        return false;
    }
    !progress.cancel.swap(true, std::sync::atomic::Ordering::AcqRel)
}

/// Flush actual counters even when the worker beats the first progress tick.
/// Do not fabricate a complete transfer on failure or change the worker flags.
pub(crate) fn last(mut status: DownloadStatus, reused: u64) -> DownloadStatus {
    pending(&mut status);
    status.speed = 0;
    status.disk_speed = 0;
    status.paused = false;
    status.reused = reused;
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, State};

    fn sample(phase: DownloadPhase) -> DownloadStatus {
        DownloadStatus {
            app_id: 7,
            phase,
            speed: 4096,
            disk_speed: 2048,
            downloaded: 17,
            download_total: 17,
            disk_done: 23,
            disk_total: 23,
            install_dir: Some("synthetic".into()),
            ..Default::default()
        }
    }

    #[test]
    fn late_cancel_cannot_change_a_publishing_worker() {
        use depot::Phase::*;
        use std::sync::atomic::Ordering;
        for phase in [Preparing, Checking, Downloading, Finishing, Done] {
            let worker = depot::Progress::default();
            worker.set_phase(phase);
            let allowed = matches!(phase, Preparing | Checking | Downloading);
            assert_eq!(publishing(&worker), !allowed);
            assert_eq!(cancel_transfer(&worker), allowed);
            assert_eq!(worker.cancel.load(Ordering::Acquire), allowed);
            assert_eq!(worker.phase(), phase);
        }
    }

    #[test]
    fn ordinary_ticks_keep_phase_and_activity() {
        for phase in [DownloadPhase::Preparing, DownloadPhase::Checking, DownloadPhase::Downloading] {
            let mut tick = sample(phase);
            tick.paused = true;
            pending(&mut tick);
            assert_eq!(tick.phase, phase);
            assert_eq!((tick.speed, tick.disk_speed), (4096, 2048));
            assert!(tick.paused);
        }
    }

    #[test]
    fn depot_done_is_not_a_published_install() {
        for phase in [DownloadPhase::Finishing, DownloadPhase::Done] {
            let mut tick = sample(phase);
            tick.paused = true;
            pending(&mut tick);
            assert!(!tick.paused);
            assert_eq!(tick.phase, DownloadPhase::Finishing);
            assert_eq!((tick.speed, tick.disk_speed), (0, 0));
        }
    }

    #[test]
    fn failed_publish_then_fast_retry_uses_new_counters_and_clears_error() {
        let mut state = State::default();
        let mut tick = sample(DownloadPhase::Done);
        tick.paused = true;
        state.apply(&Event::Download(last(tick, 0)));
        assert_eq!(state.downloads[&7].phase, DownloadPhase::Finishing);
        state.apply(&Event::DownloadFinished { app_id: 7, result: Err("no space".into()) });
        let failed = &state.downloads[&7];
        assert_eq!(failed.phase, DownloadPhase::Failed);
        assert_eq!(failed.error.as_deref(), Some("no space"));
        assert!(!failed.paused);

        let mut retry = sample(DownloadPhase::Done);
        retry.downloaded = 0;
        retry.download_total = 0;
        state.apply(&Event::Download(last(retry, 23)));
        assert_eq!(state.downloads[&7].phase, DownloadPhase::Finishing);
        state.apply(&Event::DownloadFinished { app_id: 7, result: Ok(String::new()) });
        let done = &state.downloads[&7];
        assert_eq!(done.phase, DownloadPhase::Done);
        assert_eq!((done.downloaded, done.reused, done.disk_done), (0, 23, 23));
        assert!(done.error.is_none());
        assert_eq!(done.install_dir.as_deref(), Some(std::path::Path::new("synthetic")));
    }

    #[test]
    fn queued_change_supersedes_result_even_if_removed_before_first_tick() {
        for phase in [DownloadPhase::Done, DownloadPhase::Failed] {
            let mut state = State::default();
            state.apply(&Event::Download(sample(phase)));
            state.apply(&Event::DownloadQueue(vec![8]));
            assert_eq!(state.downloads[&7].phase, phase);
            state.apply(&Event::DownloadQueue(vec![7]));
            state.apply(&Event::DownloadQueue(vec![]));
            assert!(!state.downloads.contains_key(&7));
        }
        for phase in [DownloadPhase::Verifying, DownloadPhase::Finishing, DownloadPhase::Downloading] {
            let mut state = State::default();
            state.apply(&Event::Download(sample(phase)));
            state.apply(&Event::DownloadQueue(vec![7]));
            assert_eq!(state.downloads[&7].phase, phase);
        }
    }

    #[test]
    fn w53_m28w_lepton_cancel_then_cache_failure_and_fresh_retry_are_distinct_receipts() {
        use std::sync::atomic::Ordering;
        const LEPTON: u32 = 3029110;
        let mut state = State::default();
        let mut tick = sample(DownloadPhase::Downloading);
        tick.app_id = LEPTON;
        tick.downloaded = 3;
        tick.paused = true;
        let download = depot::Progress::default();
        download.set_phase(depot::Phase::Downloading);
        assert!(cancel_transfer(&download));
        assert!(download.cancel.load(Ordering::Acquire));
        state.apply(&Event::Download(last(tick, 0)));
        state.apply(&Event::DownloadFinished { app_id: LEPTON, result: Err("cancelled".into()) });
        assert_eq!(state.downloads[&LEPTON].phase, DownloadPhase::Failed);
        assert_eq!(state.downloads[&LEPTON].downloaded, 3);

        // New worker identity starts independently; a late cancel must not
        // interrupt the real cache/ACF publication or mark it installed.
        let retry = depot::Progress::default();
        retry.set_phase(depot::Phase::Finishing);
        assert!(!cancel_transfer(&retry));
        assert!(!retry.cancel.load(Ordering::Acquire));
        let mut finished_depot = sample(DownloadPhase::Done);
        finished_depot.app_id = LEPTON;
        state.apply(&Event::Download(last(finished_depot.clone(), 23)));
        assert_eq!(state.downloads[&LEPTON].phase, DownloadPhase::Finishing);
        state.apply(&Event::DownloadFinished { app_id: LEPTON, result: Err("Lepton cache not verified".into()) });
        assert_eq!(state.downloads[&LEPTON].phase, DownloadPhase::Failed);
        assert_eq!(state.downloads[&LEPTON].error.as_deref(), Some("Lepton cache not verified"));
        finished_depot.downloaded = 0;
        finished_depot.download_total = 0;
        state.apply(&Event::Download(last(finished_depot, 23)));
        assert_eq!(state.downloads[&LEPTON].phase, DownloadPhase::Finishing);
        state.apply(&Event::DownloadFinished { app_id: LEPTON, result: Ok(String::new()) });
        let published = &state.downloads[&LEPTON];
        assert_eq!(published.phase, DownloadPhase::Done);
        assert_eq!((published.downloaded, published.reused), (0, 23));
        assert!(published.error.is_none());
    }

    #[test]
    fn cancelled_transfer_never_invents_missing_bytes() {
        let mut state = State::default();
        let mut tick = sample(DownloadPhase::Downloading);
        tick.downloaded = 3;
        tick.paused = true;
        state.apply(&Event::Download(last(tick, 0)));
        state.apply(&Event::DownloadFinished { app_id: 7, result: Err("cancelled".into()) });
        let d = &state.downloads[&7];
        assert_eq!(d.phase, DownloadPhase::Failed);
        assert_eq!((d.downloaded, d.speed, d.disk_speed), (3, 0, 0));
        assert!(!d.paused);
    }

    #[test]
    fn duplicate_cancel_and_post_end_cancel_are_rejected() {
        use depot::Phase::*;
        use std::sync::atomic::Ordering;
        for phase in [Preparing, Checking, Downloading] {
            let ended = depot::Progress::default();
            ended.set_phase(phase);
            ended.ended.store(true, Ordering::Release);
            assert!(!cancel_transfer(&ended));
            assert!(!ended.cancel.load(Ordering::Acquire));

            let live = depot::Progress::default();
            live.set_phase(phase);
            assert!(cancel_transfer(&live));
            assert!(live.cancel.load(Ordering::Acquire));
            assert!(!cancel_transfer(&live));
            assert!(live.cancel.load(Ordering::Acquire));
        }
    }


    #[test]
    fn late_verify_receipts_do_not_retire_an_independent_download_or_publish_after_cancel() {
        use crate::DownloadFinishError;
        use local::manage::VerifyReport;

        let late = |cancelled| {
            let mut report = VerifyReport::default();
            report.cancelled = cancelled;
            Event::VerifyFinished {
                app_id: 7,
                result: Ok(report),
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                qa_request: None,
            }
        };
        for cancelled in [false, true] {
            let mut state = State::default();
            // The new worker can start and reach publication while an old
            // verification observation is still in the presentation queue.
            state.apply(&Event::Download(last(sample(DownloadPhase::Downloading), 2)));
            state.apply(&late(cancelled));
            assert_eq!(state.downloads[&7].phase, DownloadPhase::Downloading);
            state.apply(&Event::Download(last(sample(DownloadPhase::Done), 3)));
            state.apply(&late(cancelled));
            let current = &state.downloads[&7];
            assert_eq!(current.phase, DownloadPhase::Finishing);
            assert_eq!(current.reused, 3);
            assert!(current.error.is_none());

            // Exact typed cancel retires only the download. A late verify
            // cannot recreate it, nor stand in for a later worker result.
            state.apply(&Event::DownloadFinished { app_id: 7, result: Err(DownloadFinishError::Cancelled) });
            state.apply(&late(cancelled));
            assert!(!state.downloads.contains_key(&7));
            state.apply(&Event::Download(last(sample(DownloadPhase::Done), 11)));
            state.apply(&late(cancelled));
            assert_eq!(state.downloads[&7].phase, DownloadPhase::Finishing);
            state.apply(&Event::DownloadFinished { app_id: 7, result: Ok(String::new()) });
            assert_eq!(state.downloads[&7].phase, DownloadPhase::Done);
            assert_eq!(state.downloads[&7].reused, 11);
            state.apply(&late(cancelled));
            assert_eq!(state.downloads[&7].phase, DownloadPhase::Done);
        }
    }

    #[test]
    fn duplicate_terminal_after_typed_cancel_does_not_resurrect_entry() {
        let mut state = State::default();
        state.apply(&Event::Download(last(sample(DownloadPhase::Downloading), 0)));
        state.apply(&Event::DownloadFinished { app_id: 7, result: Err(crate::DownloadFinishError::Cancelled) });
        assert!(!state.downloads.contains_key(&7));
        state.apply(&Event::DownloadFinished { app_id: 7, result: Ok(String::new()) });
        assert!(!state.downloads.contains_key(&7));
        state.apply(&Event::DownloadFinished { app_id: 7, result: Err("disk unavailable".into()) });
        assert!(!state.downloads.contains_key(&7));
    }

    #[test]
    fn published_install_wins_if_cancel_was_recorded_before_worker_result() {
        use crate::download::Failure;
        use std::sync::atomic::Ordering;

        let worker = depot::Progress::default();
        worker.set_phase(depot::Phase::Downloading);
        let accepted = cancel_transfer(&worker);
        assert!(accepted);
        assert!(worker.cancel.load(Ordering::Acquire));

        // A command accepted before the publish boundary is not itself the
        // worker's terminal result. The worker may already have won the race.
        worker.set_phase(depot::Phase::Finishing);
        assert!(!cancel_transfer(&worker));
        worker.set_phase(depot::Phase::Done);
        worker.ended.store(true, Ordering::Release);
        assert!(!cancel_transfer(&worker));

        let mut state = State::default();
        let mut tick = sample(DownloadPhase::Done);
        tick.downloaded = 4;
        state.apply(&Event::Download(last(tick, 19)));
        assert_eq!(state.downloads[&7].phase, DownloadPhase::Finishing);
        let result = Failure::finish_worker(Ok("published".to_owned()), accepted);
        assert_eq!(result.as_deref(), Ok("published"));
        state.apply(&Event::DownloadFinished { app_id: 7, result });
        let done = &state.downloads[&7];
        assert_eq!(done.phase, DownloadPhase::Done);
        assert_eq!((done.downloaded, done.reused, done.disk_done), (4, 19, 23));
        assert!(done.error.is_none());
    }
}
