//! Bound setup as seen by the game launcher. Existing Proton prefixes may
//! have shared servers, even when a new launcher owns its process group.
//! Never signal an installer, a process group, a prefix, or a game here.
use super::{Pending, RunOutcome, MarkerStore};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(300);
const FAILED: &str = "A game installation step failed. The game was not started. Check the installer before pressing Play again.";
const TIMEOUT: &str = "Game installation timed out. The game was not started. Wait for the installer to finish before retrying.";
const BUSY: &str = "An installation step for this game is still running.";
const RETRY: &str = "The previous installation did not finish in time or failed. Check its status and press Play again.";

type Outcome = Result<(), &'static str>;

pub(crate) fn enabled() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var_os("AURORA_ODIN_SESSION").as_deref() == Some(std::ffi::OsStr::new("1"))
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    Ready,
    Running,
    Draining,
    Retry,
}

#[derive(Default)]
struct Record {
    phase: Phase,
    deadline: Option<Instant>,
    // Volatile resume points. Never persist command lines or treat these
    // as proof that the full Run Process group completed.
    completed: BTreeSet<u64>,
}

static INSTALLS: Mutex<BTreeMap<u32, Record>> = Mutex::new(BTreeMap::new());

/// Only a new Play command may retry. Old cloud, shader and launch callbacks
/// cannot resume an attempt that failed or timed out.
pub(crate) fn new_play(id: u32) {
    if let Some(job) = INSTALLS.lock().unwrap().get_mut(&id)
        && job.phase == Phase::Retry
    {
        job.phase = Phase::Ready;
    }
}

pub(crate) fn check(id: u32) -> Outcome {
    match INSTALLS.lock().unwrap().get(&id).map(|r| r.phase) {
        Some(Phase::Running | Phase::Draining) => Err(BUSY),
        Some(Phase::Retry) => Err(RETRY),
        _ => Ok(()),
    }
}

pub(crate) fn running(id: u32) -> bool {
    INSTALLS.lock().unwrap().get(&id).is_some_and(|r| r.phase == Phase::Running)
}

/// Preparing a command may itself take time. Recheck immediately before
/// status(), after the existing prefix, URI and argument configuration.
pub(super) fn before_spawn(id: u32) -> Outcome {
    if let Some(job) = INSTALLS.lock().unwrap().get(&id)
        && (job.phase != Phase::Running || job.deadline.is_none_or(|d| Instant::now() >= d))
    {
        return Err(TIMEOUT);
    }
    Ok(())
}

/// The worker holds this lease until its current command really returns.
/// A timeout releases the UI, not the unfinished installer's reservation.
struct Lease {
    id: u32,
    start: Instant,
    limit: Duration,
    accepted: AtomicBool,
    cancelled: AtomicBool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut installs = INSTALLS.lock().unwrap();
        if self.accepted.load(Ordering::Acquire) {
            installs.remove(&self.id);
        } else if let Some(job) = installs.get_mut(&self.id) {
            job.phase = Phase::Retry;
        }
    }
}

impl Lease {
    fn remaining(&self) -> Result<Duration, &'static str> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(TIMEOUT);
        }
        self.limit
            .checked_sub(self.start.elapsed())
            .filter(|d| !d.is_zero())
            .ok_or(TIMEOUT)
    }

    fn part(&self, identity: impl Hash, action: impl FnOnce() -> Result<(), String>) -> Outcome {
        let mut hash = DefaultHasher::new();
        identity.hash(&mut hash);
        let key = hash.finish();
        self.remaining()?;
        if INSTALLS.lock().unwrap()[&self.id].completed.contains(&key) {
            return Ok(());
        }
        let result = action();
        self.remaining()?;
        result.map_err(|_| FAILED)?;
        INSTALLS.lock().unwrap().get_mut(&self.id).unwrap().completed.insert(key);
        Ok(())
    }

    fn execute(&self,p:Pending,events:&mpsc::Sender<Update>,completed:&AtomicUsize,attempted:&AtomicBool)->RunOutcome{
        if crate::store::qa_play_active(){return RunOutcome::Rejected(super::QA_SCRIPT_SCOPE);}
        let markers=match MarkerStore::production(){Ok(m)=>m,Err(reason)=>return RunOutcome::Rejected(reason)};
        super::execute_checked_with(&p,
            |label|events.send(Update::Progress(label.to_owned())).map_err(|_|FAILED),
            ||self.remaining().map(|_|()),super::prevalidate,
            |key|markers.begin(key),|key|markers.finish(key),super::execute_member,
            |count,began|{completed.store(count,Ordering::Release);if began{attempted.store(true,Ordering::Release);}})
    }

}

enum Update {
    Progress(String),
    Finished(Outcome),
}

pub(crate) struct Ticket(Arc<Lease>);

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.0.accepted.load(Ordering::Acquire) {
            self.0.cancelled.store(true, Ordering::Release);
            INSTALLS.lock().unwrap().get_mut(&self.0.id).unwrap().phase = Phase::Draining;
        }
    }
}

pub(crate) fn reserve(id: u32) -> Result<Ticket, &'static str> {
    Ticket::claim(id, LIMIT)
}

impl Ticket {
    fn claim(id: u32, limit: Duration) -> Result<Self, &'static str> {
        if id == 0 {
            return Err(FAILED);
        }
        let mut installs = INSTALLS.lock().unwrap();
        let job = installs.entry(id).or_default();
        match job.phase {
            Phase::Ready => job.phase = Phase::Running,
            Phase::Retry => return Err(RETRY),
            _ => return Err(BUSY),
        }
        let start = Instant::now();
        job.deadline = Some(start + limit);
        Ok(Self(Arc::new(Lease {
            id,
            start,
            limit,
            accepted: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        })))
    }

    pub(crate) fn run(self,p:Pending,progress:impl FnMut(&str))->RunOutcome{
        if self.0.id!=p.app.app_id{return RunOutcome::Rejected(FAILED);}
        let report=Arc::new(Mutex::new(None::<RunOutcome>));
        let completed=Arc::new(AtomicUsize::new(0));
        let attempted=Arc::new(AtomicBool::new(false));
        let (recorded,count,began)=(report.clone(),completed.clone(),attempted.clone());
        let result=self.supervise(move|lease,events|{
            let outcome=lease.execute(p,events,&count,&began);
            *recorded.lock().unwrap_or_else(|e|e.into_inner())=Some(outcome);
            outcome.into_result()
        },progress,||{});
        if result==Ok(()){return RunOutcome::Completed;}
        if result==Err(TIMEOUT){
            // The worker can still be draining. Treat the actual timeout as
            // unconfirmed even if a late success is subsequently observed.
            return if attempted.load(Ordering::Acquire){
                RunOutcome::ExecutedUnconfirmed{completed:completed.load(Ordering::Acquire),reason:TIMEOUT}
            }else{RunOutcome::Rejected(TIMEOUT)};
        }
        report.lock().unwrap_or_else(|e|e.into_inner()).unwrap_or_else(||{
            if attempted.load(Ordering::Acquire){RunOutcome::ExecutedUnconfirmed{completed:completed.load(Ordering::Acquire),reason:FAILED}}
            else{RunOutcome::Rejected(FAILED)}
        })
    }

    fn supervise(
        self,
        work: impl FnOnce(&Lease, &mpsc::Sender<Update>) -> Outcome + Send + 'static,
        mut progress: impl FnMut(&str),
        accept: impl FnOnce(),
    ) -> Outcome {
        let (tx, rx) = mpsc::channel();
        let worker = Arc::clone(&self.0);
        // Do not put an unbounded waitpid on Tokio's blocking pool: runtime
        // shutdown waits for that pool. This worker owns the existing status()
        // and the temporary .reg file until they are finished. No polling.
        std::thread::Builder::new()
            .name("odin-installer".into())
            .spawn(move || {
                let result = work(&worker, &tx);
                drop(worker);
                let _ = tx.send(Update::Finished(result));
            })
            .map_err(|_| FAILED)?;
        loop {
            let update = self.0.remaining().and_then(|left| {
                rx.recv_timeout(left).map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => TIMEOUT,
                    mpsc::RecvTimeoutError::Disconnected => FAILED,
                })
            });
            if self.0.remaining().is_err() || matches!(update, Err(TIMEOUT)) {
                return Err(TIMEOUT);
            }
            match update? {
                Update::Progress(label) => progress(&label),
                Update::Finished(result) => {
                    result?;
                    accept();
                    self.0.accepted.store(true, Ordering::Release);
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_host_policy_installer_one_reservation_per_app_and_no_automatic_retry() {
        assert!(reserve(0).is_err());
        let id = 0xf0100001;
        let first = reserve(id).unwrap();
        assert!(running(id));
        assert_eq!(check(id), Err(BUSY));
        assert!(reserve(id).is_err());
        new_play(id);
        assert!(running(id));
        let independent = reserve(id + 1).unwrap();
        drop(first);
        assert_eq!(check(id), Err(RETRY));
        assert!(reserve(id).is_err());
        assert!(running(id + 1));
        independent.supervise(|_, _| Ok(()), |_| {}, || {}).unwrap();
        assert_eq!(check(id + 1), Ok(()));
        new_play(id);
        reserve(id).unwrap().supervise(|_, _| Ok(()), |_| {}, || {}).unwrap();
        assert_eq!(check(id), Ok(()));
    }

    #[test]
    fn launch_host_policy_installer_expired_job_never_starts_a_late_command() {
        let id = 0xf0100003;
        let job = Ticket::claim(id, Duration::ZERO).unwrap();
        let worker = Arc::clone(&job.0);
        assert_eq!(before_spawn(id), Err(TIMEOUT));
        drop(job);
        assert_eq!(check(id), Err(BUSY));
        new_play(id);
        assert!(reserve(id).is_err());
        assert_eq!(worker.part("not-run", || panic!("expired command")), Err(TIMEOUT));
        drop(worker);
        assert_eq!(check(id), Err(RETRY));
    }

    #[test]
    fn launch_host_policy_installer_wait_is_bounded_and_late_success_is_not_committed() {
        let id = 0xf0100004;
        let (release, blocked) = mpsc::channel();
        let (done, outcome) = mpsc::channel();
        let ticket = Ticket::claim(id, Duration::from_millis(250)).unwrap();
        let start = Instant::now();
        let mut committed = false;
        let result = ticket.supervise(
            move |lease, _| {
                let value = lease.part("late", || {
                    blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                });
                let _ = done.send(value);
                value
            },
            |_| {},
            || committed = true,
        );
        assert_eq!(result, Err(TIMEOUT));
        assert!(!committed);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(check(id), Err(BUSY));
        assert_eq!(before_spawn(id), Err(TIMEOUT));
        new_play(id);
        assert!(reserve(id).is_err());
        release.send(()).unwrap();
        assert_eq!(outcome.recv_timeout(Duration::from_secs(3)).unwrap(), Err(TIMEOUT));
    }

    #[test]
    fn launch_host_policy_installer_keeps_only_confirmed_parts_for_manual_retry() {
        let id = 0xf0100005;
        let first = reserve(id).unwrap().supervise(
            |lease, _| {
                lease.part(("step", 0, "first"), || Ok(()))?;
                lease.part(("step", 1, "second"), || Err("synthetic failure".into()))
            },
            |_| {},
            || panic!("must not accept"),
        );
        assert_eq!(first, Err(FAILED));
        assert_eq!(check(id), Err(RETRY));
        new_play(id);
        let executed = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&executed);
        reserve(id)
            .unwrap()
            .supervise(
                move |lease, _| {
                    lease.part(("step", 0, "first"), || panic!("repeated completed command"))?;
                    lease.part(("step", 1, "second"), || {
                        count.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    })?;
                    lease.part(("step", 0, "changed"), || {
                        count.fetch_add(1, Ordering::Relaxed);
                        Ok(())
                    })
                },
                |_| {},
                || {},
            )
            .unwrap();
        assert_eq!(executed.load(Ordering::Relaxed), 2);
        assert_eq!(check(id), Ok(()));
    }
}
