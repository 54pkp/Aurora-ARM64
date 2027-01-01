//! One managed save's stages. This gate grants no capture or publication right.
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use std::thread::JoinHandle;

pub(super) const USER_CANCELLED: &str = "Recording save cancelled";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum SaveJobPhase {
    Queued,
    ClosingSource,
    PreparingSource,
    WritingClip,
    VerifyingClip,
    WaitingToPublish,
    Publishing,
    Cancelling,
    Finished,
}

impl SaveJobPhase {
    fn decode(raw: u8) -> Self {
        match raw {
            0 => Self::Queued,
            1 => Self::ClosingSource,
            2 => Self::PreparingSource,
            3 => Self::WritingClip,
            4 => Self::VerifyingClip,
            5 => Self::WaitingToPublish,
            6 => Self::Publishing,
            7 => Self::Cancelling,
            _ => Self::Finished,
        }
    }

    pub(crate) fn can_cancel(self) -> bool {
        matches!(self, Self::Queued | Self::ClosingSource | Self::PreparingSource
            | Self::WritingClip | Self::VerifyingClip | Self::WaitingToPublish)
    }
}

#[derive(Debug)]
pub(super) struct SaveJobControl {
    state: AtomicU8,
    worker: OnceLock<JoinHandle<()>>,
}

impl SaveJobControl {
    pub(super) fn new() -> Self {
        Self {
            state: AtomicU8::new(SaveJobPhase::Queued as u8),
            worker: OnceLock::new(),
        }
    }

    pub(super) fn attach_worker(&self, worker: JoinHandle<()>) {
        let _ = self.worker.set(worker);
    }

    pub(super) fn worker_exited(&self) -> bool {
        self.worker.get().is_some_and(|worker| worker.is_finished())
    }

    pub(super) fn has_worker(&self) -> bool {
        self.worker.get().is_some()
    }

    pub(super) fn phase(&self) -> SaveJobPhase {
        SaveJobPhase::decode(self.state.load(Ordering::Acquire))
    }

    fn replace_open_phase(&self, next: SaveJobPhase) -> bool {
        self.state.fetch_update(Ordering::AcqRel, Ordering::Acquire, |old|
            SaveJobPhase::decode(old).can_cancel().then_some(next as u8)).is_ok()
    }

    pub(super) fn advances_to(&self, phase: SaveJobPhase) {
        debug_assert!(phase.can_cancel());
        self.replace_open_phase(phase);
    }

    pub(super) fn request_cancel(&self) -> bool {
        self.replace_open_phase(SaveJobPhase::Cancelling)
    }

    /// Called inside the existing one-shot publication permit. Whichever CAS
    /// wins, a later cancel cannot undo or clean up a claimed publication.
    pub(super) fn claim_publication(&self) -> bool {
        self.replace_open_phase(SaveJobPhase::Publishing)
    }

    /// Seal against any later request and return the phase that was active
    /// before finishing. This records a terminal outcome, not proof of worker
    /// exit. The original JoinHandle gates delivery separately.
    pub(super) fn finish_phase(&self) -> SaveJobPhase {
        SaveJobPhase::decode(self.state.swap(SaveJobPhase::Finished as u8, Ordering::AcqRel))
    }

    #[cfg(test)]
    pub(super) fn finish(&self) -> bool {
        self.finish_phase() == SaveJobPhase::Cancelling
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_save_job_preclaim_cancel_and_publish_are_mutually_exclusive() {
        let phases = [SaveJobPhase::Queued, SaveJobPhase::ClosingSource,
            SaveJobPhase::PreparingSource, SaveJobPhase::WritingClip,
            SaveJobPhase::VerifyingClip, SaveJobPhase::WaitingToPublish];
        for phase in phases {
            let cancelled = SaveJobControl::new();
            cancelled.advances_to(phase);
            assert!(cancelled.request_cancel());
            assert!(!cancelled.request_cancel());
            cancelled.advances_to(SaveJobPhase::VerifyingClip);
            assert_eq!(cancelled.phase(), SaveJobPhase::Cancelling);
            assert!(!cancelled.claim_publication());
            assert!(cancelled.finish());
            assert!(!cancelled.worker_exited());
            assert!(!cancelled.request_cancel());

            let committed = SaveJobControl::new();
            committed.advances_to(phase);
            assert!(committed.claim_publication());
            committed.advances_to(SaveJobPhase::WritingClip);
            assert_eq!(committed.phase(), SaveJobPhase::Publishing);
            assert!(!committed.request_cancel());
            assert!(!committed.claim_publication());
            assert!(!committed.finish());
        }
    }

    #[test]
    fn w52_save_job_worker_exit_is_not_cancel_admission_or_terminal_stage() {
        use std::sync::{Arc, mpsc};
        let job = Arc::new(SaveJobControl::new());
        let worker_job = Arc::clone(&job);
        let (finish, advance) = mpsc::channel();
        let (release, keep_running) = mpsc::channel();
        let (terminal, observed) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            advance.recv().unwrap();
            terminal.send(worker_job.finish()).unwrap();
            keep_running.recv().unwrap();
        });
        job.attach_worker(worker);
        assert!(job.request_cancel());
        finish.send(()).unwrap();
        assert!(observed.recv().unwrap());
        assert_eq!(job.phase(), SaveJobPhase::Finished);
        assert!(!job.worker_exited());
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !job.worker_exited() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(job.worker_exited());
    }

    // Publication, OS thread exit, and receipt delivery are distinct signals.
    // Exercise the actual replay admission/finalization boundary with no storage I/O.
    #[test]
    fn m42m_published_replay_settles_once_and_reentry_survives_late_terminals() {
        use super::super::{
            record_scoped_save_receipt, AsyncSaveStatus, PublicationPermit, RecordingScope,
            ReplayLedger, ReplayReadTicket, REPLAY_SEGMENT_REQUESTED,
        };
        use std::{path::PathBuf, sync::{mpsc, Arc, Mutex}, time::{Duration, Instant}};

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Order { ReceiptThenExit, ExitObservedThenReceipt, ExitReapedWithoutReceipt }

        for order in [Order::ReceiptThenExit, Order::ExitObservedThenReceipt, Order::ExitReapedWithoutReceipt] {
            let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
            let path = PathBuf::from("synthetic-replay.mp4");
            let status = Mutex::new(AsyncSaveStatus::default());
            let ledger = || Arc::new(ReplayLedger::new(PathBuf::from("synthetic-ring"), "fixture".into()));
            let ticket = |source: &Arc<ReplayLedger>| Arc::new(ReplayReadTicket {
                source: Arc::downgrade(source), begin: 10_000, end: 40_000,
                pending_audio_generation: None, deadline: OnceLock::new(), seal: Mutex::new(None),
            });
            let admit = |id, source: &Arc<ReplayLedger>| {
                let permit = PublicationPermit::new().for_managed_save();
                let read = ticket(source);
                let mut s = status.lock().unwrap();
                assert_eq!(s.check_replay_admission(&scope, &read, &permit), Ok(()));
                s.in_flight += 1;
                s.scoped_pending.insert(id, scope.clone());
                s.replay_reads.insert(id, read);
                s.save_permits.insert(id, permit.clone());
                permit
            };
            let source = ledger();
            let old = admit(41, &source);
            let job = old.4.as_ref().unwrap();
            let (release, wait) = mpsc::channel::<()>();
            job.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); }));
            assert_eq!(old.publish(|| Ok(())), Ok(())); // in-memory claim, not a file operation
            assert_eq!(job.phase(), SaveJobPhase::Publishing);
            assert!(!old.try_cancel_save_job());
            source.stop_source();
            status.lock().unwrap().revoke_replays_for_scope(&scope);
            assert!(!old.try_cancel_save_job());
            assert!(!job.phase().can_cancel());
            assert_eq!(status.lock().unwrap().check_replay_admission(
                &scope, &ticket(&source), &PublicationPermit::new()), Err(REPLAY_SEGMENT_REQUESTED));
            drop(source);

            let receipt = || record_scoped_save_receipt(&status, 41, Some(2), Some(path.clone()),
                Some(scope.clone()), Ok(Some(path.clone())), Some(30_000), None);
            if order == Order::ReceiptThenExit {
                receipt();
                assert!(!job.worker_exited());
                assert!(status.lock().unwrap().unreported_worker_exits().is_empty());
            }
            release.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !job.worker_exited() {
                assert!(Instant::now() < deadline, "fixture thread did not exit");
                std::thread::yield_now();
            }
            let exited = status.lock().unwrap().unreported_worker_exits();
            if order != Order::ReceiptThenExit { assert_eq!(exited, vec![(41, scope.clone())]); }
            if order == Order::ExitObservedThenReceipt { receipt(); }
            for (id, owner) in exited {
                record_scoped_save_receipt(&status, id, Some(owner.app_id), None, Some(owner),
                    Err("Recording save not confirmed"), None, None);
            }
            assert_eq!(job.phase(), SaveJobPhase::Finished);
            let expected = if order == Order::ExitReapedWithoutReceipt {
                Err("Recording save not confirmed")
            } else { Ok(path.clone()) };
            {
                let s = status.lock().unwrap();
                assert_eq!(s.completed[&41].result, expected);
                assert!(s.delivery_ready(41));
                assert!(!s.has_active_save());
                assert!(!s.replay_reads.contains_key(&41));
            }

            let replacement = ledger();
            let next = admit(42, &replacement); // same 30 seconds, fresh source and job
            receipt(); // stale or duplicate; cannot consume the new job or change the old result
            assert!(!old.try_cancel_save_job());
            let s = status.lock().unwrap();
            assert_eq!(s.pending_delivery.len(), 1);
            assert_eq!(s.completed[&41].result, expected);
            assert_eq!(s.in_flight, 1);
            assert!(s.job_permit(&scope, 41).is_none());
            assert!(s.job_permit(&scope, 42).is_some());
            assert_eq!(s.check_replay_admission(&scope, &ticket(&replacement), &next),
                Err(REPLAY_SEGMENT_REQUESTED));
        }
    }

    #[test]
    fn m28o_finish_phase_distinguishes_cancel_publish_and_unclaimed_open_phases() {
        for phase in [
            SaveJobPhase::Queued,
            SaveJobPhase::ClosingSource,
            SaveJobPhase::PreparingSource,
            SaveJobPhase::WritingClip,
            SaveJobPhase::VerifyingClip,
            SaveJobPhase::WaitingToPublish,
        ] {
            let open = SaveJobControl::new();
            open.advances_to(phase);
            assert_eq!(open.finish_phase(), phase);
            assert_eq!(open.phase(), SaveJobPhase::Finished);
            assert_eq!(open.finish_phase(), SaveJobPhase::Finished);
            assert!(!open.request_cancel());
            assert!(!open.claim_publication());
        }

        let cancelled = SaveJobControl::new();
        cancelled.advances_to(SaveJobPhase::WritingClip);
        assert!(cancelled.request_cancel());
        assert_eq!(cancelled.finish_phase(), SaveJobPhase::Cancelling);
        assert_eq!(cancelled.finish_phase(), SaveJobPhase::Finished);
        assert!(!cancelled.claim_publication());

        let published = SaveJobControl::new();
        published.advances_to(SaveJobPhase::WaitingToPublish);
        assert!(published.claim_publication());
        assert_eq!(published.finish_phase(), SaveJobPhase::Publishing);
        assert_eq!(published.finish_phase(), SaveJobPhase::Finished);
        assert!(!published.request_cancel());
    }
}
