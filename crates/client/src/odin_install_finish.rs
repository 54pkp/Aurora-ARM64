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
    }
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
            pending(&mut tick);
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
}
