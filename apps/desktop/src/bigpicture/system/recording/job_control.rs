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
    fn m43d_stopped_replay_failure_cannot_consume_a_live_replacement() {
        use super::super::{
            record_scoped_save_receipt, AsyncSaveStatus, PublicationPermit, RecordingScope,
            ReplayLedger, ReplayReadTicket, REPLAY_SEGMENT_REQUESTED,
        };
        use std::{path::PathBuf, sync::{Arc, Mutex}};

        const REVOKED: &str = "Recording publication authorization revoked";
        const CLOSE_FAILED: &str = "Recording close worker failed";
        let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
        // No file or device is opened. Both job ids deliberately share an owner
        // and interval: only the original source and publication grant differ.
        for worker_error in [None, Some(CLOSE_FAILED)] {
            let jobs = Mutex::new(AsyncSaveStatus::default());
            let admit = |id, source: &Arc<ReplayLedger>| {
                let grant = PublicationPermit::new().for_managed_save();
                let read = Arc::new(ReplayReadTicket {
                    source: Arc::downgrade(source), begin: 10_000, end: 40_000,
                    pending_audio_generation: None, deadline: OnceLock::new(), seal: Mutex::new(None),
                });
                let mut jobs = jobs.lock().unwrap();
                assert_eq!(jobs.check_replay_admission(&scope, &read, &grant), Ok(()));
                jobs.in_flight += 1;
                jobs.scoped_pending.insert(id, scope.clone());
                jobs.replay_reads.insert(id, read);
                jobs.save_permits.insert(id, grant.clone());
                grant
            };
            let older = Arc::new(ReplayLedger::new("synthetic-old-ring".into(), "fixture".into()));
            let first = admit(41, &older);
            first.4.as_ref().unwrap().advances_to(SaveJobPhase::WritingClip);
            older.stop_source();
            jobs.lock().unwrap().revoke_replays_for_scope(&scope);
            assert_eq!(first.publish(|| -> Result<(), &'static str> { panic!("revoked write") }), Err(REVOKED));

            let newer = Arc::new(ReplayLedger::new("synthetic-new-ring".into(), "fixture".into()));
            let next = admit(42, &newer);
            let path = PathBuf::from("synthetic.mp4");
            let receipt = |id, result| record_scoped_save_receipt(&jobs, id, Some(scope.app_id),
                Some(path.clone()), Some(scope.clone()), result, Some(30_000), None);
            receipt(41, worker_error.map_or_else(|| Ok(Some(path.clone())), Err));
            {
                let state = jobs.lock().unwrap();
                assert_eq!(state.completed[&41].result, Err(worker_error.unwrap_or(REVOKED)));
                assert_eq!(state.completed[&41].duration_ms, None);
                assert_eq!(state.last_completed_clip, None);
                assert_eq!(state.in_flight, 1);
                assert!(state.job_permit(&scope, 41).is_none());
                assert!(state.job_permit(&scope, 42).unwrap().valid());
                assert_eq!(state.check_replay_admission(&scope, &state.replay_reads[&42], &next),
                    Err(REPLAY_SEGMENT_REQUESTED));
            }
            assert_eq!(next.publish(|| Ok(())), Ok(()));
            receipt(42, Ok(Some(path.clone())));
            receipt(41, Ok(Some(path.clone()))); // late duplicate after successor publication
            let state = jobs.lock().unwrap();
            assert_eq!(state.completed[&41].result, Err(worker_error.unwrap_or(REVOKED)));
            assert_eq!(state.completed[&42].result, Ok(path));
            assert_eq!(state.pending_delivery.iter().map(|r| r.job_id).collect::<Vec<_>>(), [41, 42]);
            assert!(!state.has_active_save());
        }
    }

    #[test]
    fn m43d_old_success_and_new_fault_keep_their_own_receipts_in_either_order() {
        use super::super::{
            record_scoped_save_receipt, AsyncSaveStatus, PublicationPermit, RecordingScope, SaveNoticeAck,
        };
        use std::{path::PathBuf, sync::Mutex};

        const FAULT: &str = "Recording close worker failed";
        let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
        let new_scope = RecordingScope { session: 4, ..scope.clone() };
        for standalone in [true, false] {
            for success_first in [false, true] {
                let path = PathBuf::from("synthetic-published.mp4");
                let jobs = Mutex::new(AsyncSaveStatus::default());
                let old = PublicationPermit::new().for_managed_save();
                {
                    let mut s = jobs.lock().unwrap();
                    s.in_flight = 1;
                    s.scoped_pending.insert(41, scope.clone());
                    s.save_permits.insert(41, old.clone());
                    if !standalone {
                        s.in_flight += 1;
                        s.scoped_pending.insert(42, new_scope.clone());
                        s.save_permits.insert(42, PublicationPermit::new().for_managed_save());
                    }
                }
                assert_eq!(old.publish(|| Ok(())), Ok(())); // in-memory publication claim
                old.revoke(); // too late to undo the old job's committed success
                let success = || record_scoped_save_receipt(&jobs, 41, Some(scope.app_id), Some(path.clone()),
                    Some(scope.clone()), Ok(Some(path.clone())), Some(30_000), None);
                let fail = || {
                    if standalone {
                        jobs.lock().unwrap().note_error(FAULT, None); // reconcile_early_exit
                    } else {
                        record_scoped_save_receipt(&jobs, 42, Some(new_scope.app_id), None,
                            Some(new_scope.clone()), Err(FAULT), None, None);
                    }
                };
                if success_first { success(); fail(); } else { fail(); success(); }
                let mut s = jobs.lock().unwrap();
                assert_eq!(s.completed[&41].result, Ok(path.clone()));
                assert_eq!(s.last_completed_clip, Some(path));
                assert_eq!(s.last_error, Some(FAULT), "old success cleared a new stop failure");
                assert_eq!(s.last_error_job, (!standalone).then_some(42));
                if !standalone {
                    assert_eq!(s.completed[&42].result, Err(FAULT));
                    assert_eq!(s.pending_delivery.pop_front().unwrap().job_id, if success_first { 41 } else { 42 });
                    assert!(!s.clear_settled_error(SaveNoticeAck::DrainedReceipts));
                    assert_eq!(s.last_error, Some(FAULT));
                }
                assert_eq!(s.pending_delivery.pop_front().unwrap().job_id,
                    if standalone || !success_first { 41 } else { 42 });
                assert!(s.clear_settled_error(SaveNoticeAck::DrainedReceipts));
                assert_eq!(s.last_error, standalone.then_some(FAULT));
                assert!(s.clear_settled_error(SaveNoticeAck::OffTransition));
                assert_eq!(s.last_error, None);
            }
        }
    }

    #[test]
    fn m43v_replay_cancel_storage_fault_waits_for_worker_and_releases_same_tail() {
        use super::super::{
            AsyncSaveStatus, ClosedReplaySegment, PublicationPermit, RECORDING_VOLUME_FULL,
            REPLAY_SEGMENT_REQUESTED, RecordingScope, ReplayLedger, ReplayReadTicket, ReplaySegmentSave,
            TrimSourceStamp, record_scoped_save_receipt,
        };
        use std::{
            path::PathBuf,
            sync::{Arc, Mutex, mpsc},
            time::{Duration, Instant, UNIX_EPOCH},
        };

        const OLD: u64 = 41;
        const NEXT: u64 = 42;
        let scope = RecordingScope {
            account: 1,
            app_id: 2,
            session: 3,
            output: "fixture".into(),
        };
        let source = Arc::new(ReplayLedger::new("synthetic-ring".into(), "fixture".into()));
        source
            .state
            .lock()
            .unwrap()
            .closed
            .push_back(ClosedReplaySegment {
                seq: 7,
                start_ms: 10_000,
                end_ms: 40_000,
                path: "synthetic-fragment".into(),
                stamp: TrimSourceStamp {
                    len: 1,
                    modified: UNIX_EPOCH,
                    #[cfg(unix)]
                    unix: (0, 0, 0, 0),
                },
                closed_at: Instant::now(),
            });
        let jobs = Arc::new(Mutex::new(AsyncSaveStatus::default()));
        let read = || {
            Arc::new(ReplayReadTicket {
                source: Arc::downgrade(&source),
                begin: 10_000,
                end: 40_000,
                pending_audio_generation: None,
                deadline: OnceLock::new(),
                seal: Mutex::new(None),
            })
        };
        let admit = |job, grant: &PublicationPermit| {
            let read = read();
            let mut status = jobs.lock().unwrap();
            status.check_replay_admission(&scope, &read, grant)?;
            status.in_flight += 1;
            status.scoped_pending.insert(job, scope.clone());
            status.replay_reads.insert(job, read);
            status.save_permits.insert(job, grant.clone());
            Ok::<_, &'static str>(())
        };
        let old = PublicationPermit::new().for_managed_save();
        let old_handle = old.4.as_ref().unwrap();
        let old_path = PathBuf::from("synthetic-old.mp4");
        let next = PublicationPermit::new().for_managed_save();
        assert_eq!(admit(OLD, &old), Ok(()));
        old_handle.advances_to(SaveJobPhase::WritingClip);

        let segment = ReplaySegmentSave::claim(&source, 7).unwrap();
        let (cancelled, finish) = mpsc::channel();
        let (reported, recorded) = mpsc::channel();
        let (release, exit) = mpsc::channel();
        let (worker_jobs, worker_scope, worker_path, worker_permit) =
            (Arc::clone(&jobs), scope.clone(), old_path.clone(), old.clone());
        let timeout = Duration::from_secs(5);
        old_handle.attach_worker(std::thread::spawn(move || {
            finish.recv_timeout(timeout).unwrap();
            assert_eq!(
                worker_permit.publish::<()>(|| panic!("cancelled worker cannot publish")),
                Err("Recording publication authorization revoked")
            );
            drop(segment); // Production releases the unpublished claim before reporting.
            record_scoped_save_receipt(
                &worker_jobs,
                OLD,
                Some(worker_scope.app_id),
                Some(worker_path),
                Some(worker_scope),
                Err(RECORDING_VOLUME_FULL),
                None,
                None,
            );
            reported.send(()).unwrap();
            let _ = exit.recv_timeout(timeout);
        }));
        let cancel = |job| {
            jobs.lock()
                .unwrap()
                .job_permit(&scope, job)
                .is_some_and(PublicationPermit::try_cancel_save_job)
        };
        assert!(cancel(OLD));
        assert_eq!(admit(NEXT, &next), Err(REPLAY_SEGMENT_REQUESTED));
        assert!(matches!(
            ReplaySegmentSave::claim(&source, 7),
            Err(REPLAY_SEGMENT_REQUESTED)
        ));
        cancelled.send(()).unwrap();
        recorded.recv_timeout(timeout).unwrap();
        assert!(!old_handle.worker_exited());
        {
            let status = jobs.lock().unwrap();
            assert_eq!(status.completed[&OLD].result, Err(RECORDING_VOLUME_FULL));
            assert_eq!(status.completed[&OLD].duration_ms, None);
            assert_eq!(status.completed[&OLD].recovery_path, None);
            assert!(status.last_completed_clip.is_none());
            assert!(
                !status.delivery_ready(OLD),
                "diagnosed cancel escaped its worker-exit fence"
            );
            assert!(status.has_active_save());
        }

        release.send(()).unwrap();
        let deadline = Instant::now() + timeout;
        while !old_handle.worker_exited() {
            assert!(Instant::now() < deadline, "synthetic replay worker did not exit");
            std::thread::yield_now();
        }
        assert!(jobs.lock().unwrap().delivery_ready(OLD));
        assert_eq!(admit(NEXT, &next), Ok(()));
        let mut retry = ReplaySegmentSave::claim(&source, 7).expect("cancelled claim was not released");
        let next_handle = next.4.as_ref().unwrap();
        let (release_next, wait_next) = mpsc::channel::<()>();
        next_handle.attach_worker(std::thread::spawn(move || {
            let _ = wait_next.recv_timeout(timeout);
        }));
        assert_eq!(next_handle.phase(), SaveJobPhase::Queued);
        assert!(!cancel(OLD));
        assert!(!old.try_cancel_save_job());
        record_scoped_save_receipt(
            &jobs,
            OLD,
            Some(scope.app_id),
            Some(old_path.clone()),
            Some(scope.clone()),
            Ok(Some(old_path)),
            Some(30_000),
            None,
        );
        assert!(jobs.lock().unwrap().job_permit(&scope, NEXT).unwrap().valid());

        assert_eq!(
            next.publish(|| {
                retry.mark_linked();
                Ok(())
            }),
            Ok(())
        );
        drop(retry);
        let new_path = PathBuf::from("synthetic-next.mp4");
        record_scoped_save_receipt(
            &jobs,
            NEXT,
            Some(scope.app_id),
            Some(new_path.clone()),
            Some(scope.clone()),
            Ok(Some(new_path.clone())),
            Some(30_000),
            None,
        );
        release_next.send(()).unwrap();
        let status = jobs.lock().unwrap();
        assert_eq!(status.completed[&OLD].result, Err(RECORDING_VOLUME_FULL));
        assert_eq!(status.completed[&NEXT].result, Ok(new_path));
        assert_eq!(
            status
                .pending_delivery
                .iter()
                .map(|r| r.job_id)
                .collect::<Vec<_>>(),
            [OLD, NEXT]
        );
        assert_eq!(status.in_flight, 0);
        assert!(status.replay_reads.is_empty());
        assert!(matches!(
            ReplaySegmentSave::claim(&source, 7),
            Err(REPLAY_SEGMENT_REQUESTED)
        ));
    }


    #[test]
    fn m46d_storage_fault_replay_restart_keeps_same_interval_and_late_terminal_separate() {
        use super::super::{
            AsyncSaveStatus, ClosedReplaySegment, PublicationPermit, RECORDING_FILESYSTEM_QUOTA,
            RECORDING_VOLUME_FULL, REPLAY_SEGMENT_REQUESTED, RecordingScope, ReplayLedger,
            ReplayReadTicket, ReplaySegmentSave, TrimSourceStamp, record_scoped_save_receipt,
        };
        use std::{path::PathBuf, sync::{Arc, Mutex}, time::{Instant, SystemTime}};
        const OLD: u64 = 41;
        const NEW: u64 = 42;
        const TAIL: u64 = 14;
        for fault in [RECORDING_VOLUME_FULL, RECORDING_FILESYSTEM_QUOTA] {
            for old_receipt_first in [false, true] {
                // A recorder may restart within the same game launch. The launch
                // scope, 30-second interval and fragment number are not a ring ID.
                let scope = RecordingScope {
                    account: 1, app_id: 2, session: 3, output: "fixture".into(),
                };
                let old = Arc::new(ReplayLedger::new("old-ring".into(), "old".into()));
                let new = Arc::new(ReplayLedger::new("new-ring".into(), "new".into()));
                let old_path = PathBuf::from("old-replay.mp4");
                let new_path = PathBuf::from("new-replay.mp4");
                let now = Instant::now();
                let tail = |path: &str| ClosedReplaySegment {
                    seq: TAIL, start_ms: 28_000, end_ms: 30_000,
                    path: path.into(), closed_at: now,
                    stamp: TrimSourceStamp {
                        len: 1, modified: SystemTime::UNIX_EPOCH,
                        #[cfg(unix)]
                        unix: (0, 0, 0, 0),
                    },
                };
                old.state.lock().unwrap().closed.push_back(tail("old-tail"));
                let state = Mutex::new(AsyncSaveStatus::default());
                let admit = |id, ledger: &Arc<ReplayLedger>| {
                    let permit = PublicationPermit::new().for_managed_save();
                    let ticket = Arc::new(ReplayReadTicket {
                        source: Arc::downgrade(ledger), begin: 0, end: 30_000,
                        pending_audio_generation: None, deadline: OnceLock::new(),
                        seal: Mutex::new(None),
                    });
                    let mut s = state.lock().unwrap();
                    s.check_replay_admission(&scope, &ticket, &permit)?;
                    s.in_flight += 1;
                    s.scoped_pending.insert(id, scope.clone());
                    s.replay_reads.insert(id, ticket);
                    s.save_permits.insert(id, permit.clone());
                    Ok::<_, &'static str>(permit)
                };
                let first = admit(OLD, &old).unwrap();
                let old_claim = ReplaySegmentSave::claim(&old, TAIL).unwrap();
                old.fail(fault);
                old.stop_source();
                assert!(old.state.lock().unwrap().ended);
                // As in explicit Stop, revoke while only the old job is present.
                state.lock().unwrap().revoke_replays_for_scope(&scope);
                assert_eq!(first.publish::<()>(|| panic!("retired ring published")),
                    Err("Recording publication authorization revoked"));

                // The dying job and its unpublished tail are both still held.
                assert!(matches!(ReplaySegmentSave::claim(&new, TAIL),
                    Err("Requested replay interval expired")));
                let next = admit(NEW, &new).unwrap();
                new.state.lock().unwrap().closed.push_back(tail("new-tail"));
                let mut new_claim = ReplaySegmentSave::claim(&new, TAIL).unwrap();
                drop(old_claim);
                assert_eq!(old.state.lock().unwrap().saved_replay_segments.len(), 0);
                assert!(matches!(ReplaySegmentSave::claim(&new, TAIL),
                    Err(REPLAY_SEGMENT_REQUESTED)));

                let receipt = |id, scope: &RecordingScope, path: &PathBuf, result| {
                    record_scoped_save_receipt(&state, id, Some(scope.app_id), Some(path.clone()),
                        Some(scope.clone()), result, Some(30_000), None);
                };
                let foreign = RecordingScope { session: 4, ..scope.clone() };
                receipt(NEW, &foreign, &new_path, Ok(Some(new_path.clone())));
                {
                    let s = state.lock().unwrap();
                    assert!(s.completed.is_empty() && s.pending_delivery.is_empty());
                    assert!(s.last_completed_clip.is_none());
                    assert_eq!(s.in_flight, 2);
                    assert!(s.job_permit(&scope, NEW).unwrap().valid());
                }
                let old_failure = || receipt(OLD, &scope, &old_path, Err(fault));
                if old_receipt_first {
                    old_failure();
                    let s = state.lock().unwrap();
                    assert!(s.last_completed_clip.is_none());
                    assert!(s.job_permit(&scope, NEW).unwrap().valid());
                }
                assert_eq!(next.publish(|| { new_claim.mark_linked(); Ok(()) }), Ok(()));
                drop(new_claim);
                receipt(NEW, &scope, &new_path, Ok(Some(new_path.clone())));
                if !old_receipt_first { old_failure(); }
                // A repeated old terminal cannot displace the exact new success.
                receipt(OLD, &scope, &old_path, Ok(Some(old_path.clone())));
                let s = state.lock().unwrap();
                assert_eq!(s.completed[&OLD].result, Err(fault));
                assert_eq!(s.completed[&OLD].duration_ms, None);
                assert_eq!(s.completed[&OLD].recovery_path, None);
                assert_eq!(s.completed[&NEW].result, Ok(new_path.clone()));
                assert_eq!(s.completed[&NEW].duration_ms, Some(30_000));
                assert_eq!(s.last_completed_clip, Some(new_path));
                let asserted_order = if old_receipt_first { [OLD, NEW] } else { [NEW, OLD] };
                assert_eq!(s.pending_delivery.iter().map(|r| r.job_id).collect::<Vec<_>>(),
                    asserted_order);
                assert!(!s.has_active_save() && s.replay_reads.is_empty());
            }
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

    #[test]
    fn m48p_cancelled_replay_does_not_hold_the_successor_manual_terminal_or_tail() {
        use super::super::{
            proved_replay_spans, record_scoped_save_receipt, select_replay_span,
            AsyncSaveStatus, ClosedReplaySegment, PublicationPermit, RecordingScope,
            ReplayLedger, ReplayReadTicket, ReplaySegmentSave, TrimSourceStamp,
        };
        use std::{
            path::PathBuf,
            sync::{Arc, Mutex, mpsc},
            time::{Duration, Instant, SystemTime},
        };

        const OLD: u64 = 41;
        const MANUAL: u64 = 42;
        const REPLAY: u64 = 43;
        let original = RecordingScope {
            account: 1, app_id: 2, session: 3, output: "fixture".into(),
        };
        let current = RecordingScope { session: 4, ..original.clone() };
        let jobs = Mutex::new(AsyncSaveStatus::default());
        let now = Instant::now();
        let first_arrival = now.checked_sub(Duration::from_secs(30)).unwrap();
        let ring = |name: &str| {
            let ring = Arc::new(ReplayLedger::new(PathBuf::from(name), name.into()));
            // Drive the real source-frame admission instead of hand-setting
            // latest_ms/source_pts. The ledger must retain the actual local
            // arrival witnesses as well as the compositor-relative PTS.
            // Synthetic monotonic arrivals end exactly at this save cutoff.
            for ms in (0_u64..30_000).step_by(100).chain([29_980, 30_000]) {
                ring.note_source_frame(
                    first_arrival + Duration::from_millis(ms), 1 + ms * 1_000_000,
                ).unwrap();
            }
            {
                let mut state = ring.state.lock().unwrap();
                let stamp = TrimSourceStamp {
                    len: 1,
                    modified: SystemTime::UNIX_EPOCH,
                    #[cfg(unix)]
                    unix: (0, 0, 0, 0),
                };
                state.closed.extend([
                    ClosedReplaySegment {
                        seq: 13, start_ms: 0, end_ms: 28_000, path: "head".into(),
                        stamp, closed_at: now,
                    },
                    ClosedReplaySegment {
                        seq: 14, start_ms: 28_000, end_ms: 29_999, path: "tail".into(),
                        stamp, closed_at: now,
                    },
                ]);
                assert_eq!(state.latest_ms, 30_000);
                assert_eq!(state.source_pts, Some((1, 30_000_000_001)));
                assert_eq!(state.source_arrivals.back(), Some(&(now, 30_000)));
                state.last_end = Some(29_999);
                state.next_seq = 15;
            }
            ring
        };
        // Closed receipts and even a fully populated PTS history cannot
        // substitute for a live arrival witness. Preserve the exact old
        // fixture's missing-arrival failure as a negative control.
        let empty_ring = Arc::new(ReplayLedger::new("empty".into(), "empty".into()));
        assert_eq!(empty_ring.admit_at(30, now).err(),
            Some("Replay has no live frame timeline yet"));
        assert_eq!(empty_ring.state.lock().unwrap().readers, 0);
        let no_arrival = ring("missing-arrivals");
        no_arrival.state.lock().unwrap().source_arrivals.clear();
        assert_eq!(no_arrival.admit_at(30, now).err(),
            Some("Replay has no live frame timeline yet"));
        assert_eq!(no_arrival.state.lock().unwrap().readers, 0);

        let old_ring = ring("old");
        let new_ring = ring("replacement");
        let old_read = old_ring.admit_at(30, now).unwrap();
        let add = |id, scope: &RecordingScope, read: Option<Arc<ReplayReadTicket>>| {
            let permit = PublicationPermit::new().for_managed_save();
            let mut state = jobs.lock().unwrap();
            if let Some(read) = read {
                assert_eq!(state.check_replay_admission(scope, &read, &permit), Ok(()));
                state.replay_reads.insert(id, read);
            }
            state.in_flight += 1;
            state.scoped_pending.insert(id, scope.clone());
            state.save_permits.insert(id, permit.clone());
            permit
        };
        let old = add(OLD, &original, old_read.ticket.clone());
        let old_control = old.4.as_ref().unwrap();
        let (release, wait) = mpsc::channel::<()>();
        let old_claim = ReplaySegmentSave::claim(&old_ring, 14).unwrap();
        old_control.attach_worker(std::thread::spawn(move || {
            let _ = wait.recv();
            drop(old_claim);
            drop(old_read);
        }));
        assert!(old.try_cancel_save_job());
        old_ring.stop_source();
        jobs.lock().unwrap().revoke_replays_for_scope(&original);

        let manual = add(MANUAL, &current, None);
        let manual_path = PathBuf::from("synthetic-manual.mp4");
        let replay_path = PathBuf::from("synthetic-replay.mp4");
        let manual_receipt = |scope: &RecordingScope, result| {
            record_scoped_save_receipt(
                &jobs, MANUAL, Some(scope.app_id), Some(manual_path.clone()),
                Some(scope.clone()), result, Some(45_000), None,
            );
        };
        manual_receipt(&original, Err("retired save"));
        assert!(jobs.lock().unwrap().completed.is_empty());
        assert_eq!(manual.publish(|| Ok(())), Ok(())); // in-memory claim only

        let old_receipt = |result| record_scoped_save_receipt(
            &jobs, OLD, Some(original.app_id), Some(replay_path.clone()),
            Some(original.clone()), result, Some(30_000), None,
        );
        old_receipt(Err("closed after cancellation"));
        manual_receipt(&current, Ok(Some(manual_path.clone())));
        {
            let state = jobs.lock().unwrap();
            assert!(!state.delivery_ready(OLD), "still-running cancelled worker cannot deliver");
            assert!(state.delivery_ready(MANUAL));
            assert!(state.has_active_save() && state.scope_has_pending_save(&original));
            assert!(!state.scope_has_pending_save(&current));
            assert_eq!(state.completed[&MANUAL].result, Ok(manual_path));
            assert_eq!(state.completed[&MANUAL].duration_ms, Some(45_000));
        }

        let new_read = new_ring.admit_at(30, now).unwrap();
        assert_eq!((new_read.begin, new_read.end), (0, 30_000));
        assert_eq!(new_read.coverage.as_ref().unwrap().pts_ms.last(), Some(&29_980));
        {
            let state = new_ring.state.lock().unwrap();
            assert_eq!(state.closed.back().unwrap().end_ms, 29_999);
            let fragments = select_replay_span(&proved_replay_spans(&state), 0, 30_000)
                .unwrap().expect("successor's proved exclusive edge must retain the final frame");
            assert_eq!((fragments.last().unwrap().seq, fragments.last().unwrap().end_ms), (14, 30_000));
        }
        let new = add(REPLAY, &current, new_read.ticket.clone());
        let mut claim = ReplaySegmentSave::claim(&new_ring, 14).unwrap();
        assert_eq!(new.publish(|| { claim.mark_linked(); Ok(()) }), Ok(()));
        drop(claim);
        record_scoped_save_receipt(
            &jobs, REPLAY, Some(current.app_id), Some(replay_path.clone()),
            Some(current), Ok(Some(replay_path.clone())), Some(30_000), None,
        );

        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !old_control.worker_exited() {
            assert!(Instant::now() < deadline, "original synthetic worker did not exit");
            std::thread::yield_now();
        }
        old_receipt(Ok(Some(replay_path.clone()))); // repeated old terminal, not new evidence
        let state = jobs.lock().unwrap();
        assert!(state.delivery_ready(OLD));
        assert_eq!(state.completed[&OLD].result, Err(USER_CANCELLED));
        assert_eq!(state.completed[&OLD].duration_ms, None);
        assert_eq!(state.completed[&REPLAY].result, Ok(replay_path.clone()));
        assert_eq!(state.completed[&REPLAY].duration_ms, Some(30_000));
        assert_eq!(state.last_completed_clip, Some(replay_path));
        assert_eq!(state.pending_delivery.iter().map(|receipt| receipt.job_id).collect::<Vec<_>>(),
            [OLD, MANUAL, REPLAY]);
        assert!(state.replay_reads.is_empty() && state.scoped_pending.is_empty());
        assert_eq!(old_ring.state.lock().unwrap().readers, 0);
        assert!(old_ring.state.lock().unwrap().saved_replay_segments.is_empty());
        assert!(new_ring.state.lock().unwrap().saved_replay_segments.contains(&14));
    }
    #[test]
    fn m52h_same_directory_hot_swap_early_exit_never_publishes_unsealed_successor() {
        use super::super::{AsyncSaveStatus, ClosedReplaySegment, PublicationPermit, RecordingScope,
            ReplayLedger, ReplayReadTicket, TrimSourceStamp, record_scoped_save_receipt};
        use std::{path::PathBuf, sync::{Arc,Mutex,mpsc}, time::{Duration,Instant,SystemTime}};
        let scope=RecordingScope {account:1,app_id:2,session:3,output:"same-synthetic-output".into()};
        let root=PathBuf::from("same-synthetic-ring");
        let old=Arc::new(ReplayLedger::new(root.clone(),"same-prefix".into()));
        let replacement=Arc::new(ReplayLedger::new(root,"same-prefix".into()));
        assert!(!Arc::ptr_eq(&old,&replacement));
        let now=Instant::now();
        let cutoff=now+Duration::from_millis(30);
        let stamp=TrimSourceStamp {len:8,modified:SystemTime::UNIX_EPOCH,
            #[cfg(unix)] unix:(0,0,0,0)};
        let segment=|seq,start_ms,end_ms,path:&str,closed_at| ClosedReplaySegment {
            seq,start_ms,end_ms,path:PathBuf::from(path),stamp,closed_at
        };
        {
            let mut state=replacement.state.lock().unwrap();
            state.origin=Some((now,SystemTime::UNIX_EPOCH));
            state.last_frame=Some(now);
            state.latest_ms=30_000;
            state.source_pts=Some((1,30_000_000_001));
            state.accepted_source_ms.extend((0..30_000).step_by(100));
            state.accepted_source_ms.extend([29_980,30_000]);
            state.closed.push_back(segment(13,0,28_000,"synthetic-head",now));
            state.last_end=Some(28_000);
            state.next_seq=14;
        }
        let status=Mutex::new(AsyncSaveStatus::default());
        let admit=|id,source:&Arc<ReplayLedger>| {
            let permit=PublicationPermit::new().for_managed_save();
            let ticket=Arc::new(ReplayReadTicket {
                source:Arc::downgrade(source),begin:0,end:30_000,
                pending_audio_generation:None,deadline:OnceLock::new(),seal:Mutex::new(None)
            });
            ticket.deadline.set(now+Duration::from_secs(2)).unwrap();
            let mut s=status.lock().unwrap();
            s.check_replay_admission(&scope,&ticket,&permit).unwrap();
            s.in_flight+=1;
            s.scoped_pending.insert(id,scope.clone());
            s.replay_reads.insert(id,ticket.clone());
            s.save_permits.insert(id,permit.clone());
            (permit,ticket)
        };
        let (prior,_prior_read)=admit(41,&old);
        let control=prior.4.as_ref().unwrap();
        control.advances_to(SaveJobPhase::WritingClip);
        let (release,wait)=mpsc::channel::<()>();
        control.attach_worker(std::thread::spawn(move||{let _=wait.recv();}));
        assert!(prior.try_cancel_save_job());
        old.stop_source();
        status.lock().unwrap().revoke_replays_for_scope(&scope);
        let (current,read)=admit(42,&replacement);
        current.4.as_ref().unwrap().advances_to(SaveJobPhase::ClosingSource);
        {
            let state=replacement.state.lock().unwrap();
            assert!(read.proved_segments(&state,cutoff).unwrap().is_none());
            assert!(read.seal.lock().unwrap().is_none());
        }
        assert!(status.lock().unwrap().last_completed_clip.is_none());
        release.send(()).unwrap();
        let limit=Instant::now()+Duration::from_secs(5);
        while !control.worker_exited(){
            assert!(Instant::now()<limit,"synthetic retired worker did not exit");
            std::thread::yield_now();
        }
        let path=PathBuf::from("same-synthetic-replay.mp4");
        let exited=status.lock().unwrap().unreported_worker_exits();
        assert_eq!(exited,vec![(41,scope.clone())]);
        for (id,owner) in exited {
            record_scoped_save_receipt(&status,id,Some(owner.app_id),None,Some(owner),
                Err("Recording save not confirmed"),None,None);
        }
        let receipt=|job,result|record_scoped_save_receipt(&status,job,Some(scope.app_id),
            Some(path.clone()),Some(scope.clone()),result,Some(30_000),None);
        receipt(41,Ok(Some(path.clone())));
        {
            let s=status.lock().unwrap();
            assert_eq!(s.completed[&41].result,Err(USER_CANCELLED));
            assert!(s.last_completed_clip.is_none());
            assert!(s.job_permit(&scope,42).unwrap().valid());
            assert_eq!(s.in_flight,1);
            assert!(!s.completed.contains_key(&42));
        }
        {
            let mut state=replacement.state.lock().unwrap();
            state.closed.push_back(segment(14,28_000,29_999,"synthetic-tail",now+Duration::from_millis(10)));
            state.last_end=Some(29_999);state.next_seq=15;
            let frozen=read.proved_segments(&state,cutoff).unwrap().unwrap();
            assert_eq!(frozen.last().unwrap().end_ms,30_000);
            assert_eq!(frozen.last().unwrap().seq,14);
            assert!(read.seal.lock().unwrap().is_some());
        }
        current.4.as_ref().unwrap().advances_to(SaveJobPhase::VerifyingClip);
        assert_eq!(current.publish(||Ok(())),Ok(())); // in-memory authorization only
        receipt(42,Ok(Some(path.clone())));
        receipt(41,Ok(Some(path.clone())));
        let s=status.lock().unwrap();
        assert_eq!(s.completed[&42].result,Ok(path.clone()));
        assert_eq!(s.completed[&42].duration_ms,Some(30_000));
        assert_eq!(s.last_completed_clip,Some(path));
        assert_eq!(s.pending_delivery.iter().map(|r|r.job_id).collect::<Vec<_>>(),[41,42]);
        assert!(s.replay_reads.is_empty()&&s.scoped_pending.is_empty()&&s.in_flight==0);
        // The old cancellation remains a FIFO-delivery obligation even
        // after its worker exited. It must not own the successor's permit.
        assert!(s.delivery_ready(41)&&s.delivery_ready(42));
        assert_eq!(s.cancel_exits.keys().copied().collect::<Vec<_>>(),[41]);
        assert!(s.has_active_save(),"the old cancellation is still queued for delivery");
    }

    #[test]
    fn m55z_restarted_one_ms_tail_keeps_its_own_failure_and_retry_receipt() {
        use super::super::{
            AsyncSaveStatus, ClosedReplaySegment, PublicationPermit, RecordingScope,
            ReplayLedger, ReplaySegmentSave, REPLAY_SEGMENT_REQUESTED, RECORDING_VOLUME_FULL,
            TrimSourceStamp, record_scoped_save_receipt,
        };
        use std::{path::PathBuf, sync::{Arc, Mutex, mpsc}, time::{Duration, Instant, UNIX_EPOCH}};

        // Same app and output, different launch. The old worker still owns its 30s read;
        // a new press can have only one millisecond of proven source, not the old 30s.
        for reported_ms in [1, 30_000] {
            let first = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
            let next = RecordingScope { session: 4, ..first.clone() };
            let start = Instant::now();
            let now = start + Duration::from_secs(30);
            let ring = || Arc::new(ReplayLedger::new("synthetic-ring".into(), "same".into()));
            let closed = |seq, start_ms, end_ms| ClosedReplaySegment {
                seq, start_ms, end_ms, path: format!("synthetic-{seq}").into(), closed_at: now,
                stamp: TrimSourceStamp { len: 1, modified: UNIX_EPOCH, #[cfg(unix)] unix: (0, 0, 0, 0) },
            };
            let old_ring = ring();
            for ms in (0_u64..=30_000).step_by(100) {
                old_ring.note_source_frame(start + Duration::from_millis(ms), 1 + ms * 1_000_000).unwrap();
            }
            {
                let mut s = old_ring.state.lock().unwrap();
                s.closed.extend((0..15).map(|i| closed(i, i * 2_000, (i + 1) * 2_000)));
                s.next_seq = 15;
                s.last_end = Some(30_000);
            }

            let jobs = Mutex::new(AsyncSaveStatus::default());
            let admit = |id, scope: &RecordingScope, source: &Arc<ReplayLedger>| {
                let lease = source.admit_press(30, now, now)?;
                let ticket = lease.ticket.as_ref().unwrap().clone();
                let grant = PublicationPermit::new().for_managed_save();
                let mut s = jobs.lock().unwrap();
                s.check_replay_admission(scope, &ticket, &grant)?;
                s.in_flight += 1;
                s.scoped_pending.insert(id, scope.clone());
                s.save_permits.insert(id, grant.clone());
                s.replay_reads.insert(id, ticket);
                Ok::<_, &'static str>((lease, grant))
            };
            let path = PathBuf::from("synthetic-replay.mp4");
            let receipt = |id, scope: &RecordingScope, result, ms| record_scoped_save_receipt(
                &jobs, id, Some(scope.app_id), Some(path.clone()), Some(scope.clone()), result, ms, None,
            );
            let (lease, old) = admit(11, &first, &old_ring).unwrap();
            assert_eq!((lease.begin, lease.end), (0, 30_000));
            let (release, wait) = mpsc::channel::<()>();
            let control = old.4.as_ref().unwrap();
            control.attach_worker(std::thread::spawn(move || { let _ = wait.recv(); drop(lease); }));
            assert!(old.try_cancel_save_job());
            old_ring.stop_source();
            jobs.lock().unwrap().revoke_replays_for_scope(&first);

            let new_ring = ring();
            new_ring.note_source_frame(now - Duration::from_millis(1), 1).unwrap();
            assert_eq!(admit(12, &next, &new_ring).err(), Some("Replay has no live frame timeline yet"));
            new_ring.note_source_frame(now, 1_000_001).unwrap();
            let (short, _) = admit(12, &next, &new_ring).unwrap();
            assert_eq!((short.begin, short.end), (0, 1));
            assert_eq!(admit(13, &next, &new_ring).err(), Some(REPLAY_SEGMENT_REQUESTED));
            receipt(12, &first, Ok(Some(path.clone())), Some(30_000));
            receipt(12, &first, Err("late old error"), None);
            assert!(jobs.lock().unwrap().job_permit(&next, 12).unwrap().valid());
            receipt(12, &next, Err(RECORDING_VOLUME_FULL), None);
            drop(short);
            assert_eq!(new_ring.state.lock().unwrap().readers, 0);

            // A cancelled terminal releases its own admission but not its worker-exit fence.
            receipt(11, &first, Ok(Some(path.clone())), Some(30_000));
            let (retry, grant) = admit(13, &next, &new_ring).unwrap();
            let ticket = retry.ticket.as_ref().unwrap();
            ticket.deadline.set(now + Duration::from_secs(1)).unwrap();
            {
                let mut s = new_ring.state.lock().unwrap();
                assert!(ticket.proved_segments(&s, now).unwrap().is_none());
                s.closed.push_back(closed(0, 0, 1));
                s.next_seq = 1;
                s.last_end = Some(1);
                let proof = ticket.proved_segments(&s, now).unwrap().unwrap();
                assert_eq!((proof.len(), proof[0].end_ms), (1, 1));
            }
            receipt(11, &first, Err("late old error"), None);
            let mut claim = ReplaySegmentSave::claim(&new_ring, 0).unwrap();
            grant.publish(|| { claim.mark_linked(); Ok(()) }).unwrap(); // in-memory claim
            receipt(13, &next, Ok(Some(path.clone())), Some(reported_ms));
            drop(claim);
            drop(retry);
            {
                let s = jobs.lock().unwrap();
                assert!(!s.delivery_ready(11) && s.delivery_ready(12) && s.delivery_ready(13));
                assert_eq!(s.pending_delivery.iter().map(|r| r.job_id).collect::<Vec<_>>(), [12, 11, 13]);
                assert_eq!(s.completed[&11].result, Err(USER_CANCELLED));
                assert_eq!(s.completed[&12].result, Err(RECORDING_VOLUME_FULL));
                let last = &s.completed[&13];
                assert_eq!(last.scope.as_ref(), Some(&next));
                if reported_ms == 1 {
                    assert_eq!((&last.result, last.duration_ms), (&Ok(path.clone()), Some(1)));
                } else {
                    assert_eq!(last.result, Err("Recording result duration disagrees with admitted interval"));
                    assert_eq!(last.duration_ms, None);
                    assert!(s.last_completed_clip.is_none());
                }
                assert_eq!(s.in_flight, 0);
                assert!(s.scoped_pending.is_empty() && s.replay_reads.is_empty() && s.save_permits.is_empty());
            }
            release.send(()).unwrap();
            let limit = Instant::now() + Duration::from_secs(5);
            while !control.worker_exited() {
                assert!(Instant::now() < limit, "cancelled fixture worker did not exit");
                std::thread::yield_now();
            }
            assert!(jobs.lock().unwrap().delivery_ready(11));
            assert_eq!(old_ring.state.lock().unwrap().readers, 0);
            assert_eq!(new_ring.state.lock().unwrap().readers, 0);
        }
    }


    fn m55z_standalone_fault_order(late_old: bool) {
        use super::super::{AsyncSaveStatus, PublicationPermit, RECORDING_VOLUME_FULL, RecordingScope,
            ReplayLedger, ReplayReadTicket, SaveNoticeAck, record_scoped_save_receipt};
        use std::{sync::{Arc, Mutex}, path::PathBuf};
        let scope = RecordingScope {account:1, app_id:2, session:3, output:"fixture".into()};
        let status = Mutex::new(AsyncSaveStatus::default());
        let src = Arc::new(ReplayLedger::new("probe-ring".into(), "fixture".into()));
        let read = Arc::new(ReplayReadTicket { source:Arc::downgrade(&src), begin:0, end:30_000,
            pending_audio_generation:None, deadline:OnceLock::new(), seal:Mutex::new(None)});
        let permit = PublicationPermit::new().for_managed_save();
        {
            let mut s=status.lock().unwrap();
            s.check_replay_admission(&scope,&read,&permit).unwrap();
            s.in_flight+=1;
            s.scoped_pending.insert(41,scope.clone());s.save_permits.insert(41,permit.clone());
            s.replay_reads.insert(41,read);
        }
        // Production stop revokes the old replay. A diagnosed worker failure is still
        // delivered under its original id. No synthetic success and no device/IO.
        src.stop_source();
        status.lock().unwrap().revoke_replays_for_scope(&scope);
        const NEW_CAPTURE_FAULT: &str = "Recording process exited unexpectedly";
        let current = || status.lock().unwrap().note_error(NEW_CAPTURE_FAULT, None);
        let older = || record_scoped_save_receipt(&status,41,Some(scope.app_id),Some(PathBuf::from("synthetic.mp4")),
                   Some(scope.clone()),Err(RECORDING_VOLUME_FULL),None,None);
        if late_old {current();older()} else {older();current()}
        let mut s=status.lock().unwrap();
        assert_eq!(s.completed[&41].result,Err(RECORDING_VOLUME_FULL));
        let idx = s.pending_delivery.iter().position(|r|s.delivery_ready(r.job_id)).unwrap();
        let r=s.pending_delivery.remove(idx).unwrap();s.cancel_exits.remove(&r.job_id);
        assert!(s.clear_settled_error(SaveNoticeAck::DrainedReceipts));
        assert_eq!(s.last_error,Some(NEW_CAPTURE_FAULT), "draining old terminal must not acknowledge a newer independent capture failure");
    }
    #[test] fn m55z_standalone_notice_control() {m55z_standalone_fault_order(false)}
    #[test] fn m55z_standalone_notice_delayed_old_receipt() {m55z_standalone_fault_order(true)}

    #[test]
    fn m56e_cross_session_failure_keeps_its_owner_through_fifo_and_explicit_recovery() {
        use super::super::{record_scoped_save_receipt, AsyncSaveStatus, PublicationPermit,
            RecordingScope, SaveNoticeAck, RECORDING_VOLUME_FULL};
        use std::{path::PathBuf, sync::Mutex};

        let old = RecordingScope { account: 1, app_id: 2, session: 3, output: "fixture".into() };
        let current = RecordingScope { session: 4, ..old.clone() };
        let path = PathBuf::from("same-synthetic-path.mp4");
        const FAULT: &str = "Recording process exited unexpectedly";
        for delayed in [false, true] {
            let state = Mutex::new(AsyncSaveStatus::default());
            let admit = |job, scope: &RecordingScope| {
                let permit = PublicationPermit::new().for_managed_save();
                let mut s = state.lock().unwrap();
                s.in_flight += 1;
                s.scoped_pending.insert(job, scope.clone());
                s.save_permits.insert(job, permit.clone());
                permit
            };
            let _old_permit = admit(41, &old);
            let current_permit = admit(42, &current);
            let error = || state.lock().unwrap().note_error(FAULT, None);
            let old_receipt = || record_scoped_save_receipt(&state, 41, Some(old.app_id),
                Some(path.clone()), Some(old.clone()), Err(RECORDING_VOLUME_FULL), None, None);
            if delayed { error(); old_receipt(); } else { old_receipt(); error(); }
            {
                let s = state.lock().unwrap();
                assert_eq!((s.last_error, s.last_error_job), (Some(FAULT), None));
            }

            // A forged cross-session response neither consumes the live admission
            // nor changes the notice; the actual publication below is in-memory.
            record_scoped_save_receipt(&state, 42, Some(old.app_id), Some(path.clone()),
                Some(old.clone()), Err("wrong session"), None, None);
            assert!(state.lock().unwrap().job_permit(&current, 42).is_some());
            current_permit.publish(|| Ok(())).unwrap();
            record_scoped_save_receipt(&state, 42, Some(current.app_id), Some(path.clone()),
                Some(current.clone()), Ok(Some(path.clone())), Some(1_234), None);
            let mut s = state.lock().unwrap();
            assert!(!s.clear_settled_error(SaveNoticeAck::OffTransition));
            let (first, retired, settled) = s.take_ready_receipt().unwrap();
            assert!(!retired && !settled);
            assert_eq!((first.job_id, first.scope.as_ref(), first.result),
                (41, Some(&old), Err(RECORDING_VOLUME_FULL)));
            assert_eq!(s.last_error, Some(FAULT));
            let (next, retired, settled) = s.take_ready_receipt().unwrap();
            assert!(!retired && settled);
            assert_eq!((next.job_id, next.scope.as_ref(), next.result.as_ref(), next.duration_ms),
                (42, Some(&current), Ok(&path), Some(1_234)));
            assert!(s.take_ready_receipt().is_none());
            assert_eq!((s.last_error, s.last_error_job), (Some(FAULT), None));
            assert_eq!(s.completed[&41].result, Err(RECORDING_VOLUME_FULL));
            assert_eq!(s.completed[&42], next);

            // An actual later independent event can replace its predecessor.
            s.note_error("new independent start failure", None);
            assert_eq!(s.last_error, Some("new independent start failure"));
            assert!(s.clear_settled_error(SaveNoticeAck::OffTransition));
            assert_eq!((s.last_error, s.last_error_job), (None, None));
            drop(s);

            // After legitimate reset, a different job may again report, be
            // delivered and acknowledged. Same error TEXT is not the owner.
            let _retry = admit(43, &current);
            record_scoped_save_receipt(&state, 43, Some(current.app_id), None,
                Some(current.clone()), Err(FAULT), None, None);
            let mut s = state.lock().unwrap();
            assert_eq!((s.last_error, s.last_error_job), (Some(FAULT), Some(43)));
            assert_eq!(s.take_ready_receipt().unwrap().0.result, Err(FAULT));
            assert_eq!((s.last_error, s.last_error_job), (None, None));
            assert_eq!(s.completed[&43].result, Err(FAULT));
        }
    }

    #[test]
    fn m56e_empty_old_output_doesnt_claim_standalone_notice_with_identical_text() {
        use super::super::{record_scoped_save_receipt, AsyncSaveStatus, RecordingScope};
        use std::sync::Mutex;
        const EMPTY: &str = "Recording produced no video data";
        let scope = RecordingScope { account: 7, app_id: 8, session: 9, output: "fixture".into() };
        let mut s = AsyncSaveStatus::default();
        s.in_flight = 1;
        s.scoped_pending.insert(91, scope.clone());
        s.note_error(EMPTY, None);
        let jobs = Mutex::new(s);
        record_scoped_save_receipt(&jobs, 91, Some(scope.app_id), None,
            Some(scope.clone()), Ok(None), None, None);
        let mut s = jobs.lock().unwrap();
        assert_eq!((s.last_error, s.last_error_job), (Some(EMPTY), None));
        assert_eq!(s.take_ready_receipt().unwrap().0.result, Err(EMPTY));
        assert_eq!((s.last_error, s.last_error_job), (Some(EMPTY), None));
        assert_eq!(s.completed[&91].scope.as_ref(), Some(&scope));
        s.clear_error();
        assert_eq!((s.last_error, s.last_error_job), (None, None));
    }
}
