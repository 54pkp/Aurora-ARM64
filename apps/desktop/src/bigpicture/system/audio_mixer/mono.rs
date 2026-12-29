//! Session-owned playback accessibility routing. An inactive controller never
//! starts a process, reads audio state or changes the user's audio settings.
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "linux", test))]
mod route;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MonoSnapshot {
    pub(crate) enabled: bool,
    pub(crate) pending: bool,
    pub(crate) failed: bool,
}

const RECEIPT_AGE: Duration = Duration::from_millis(1800);

#[derive(Debug, Default)]
struct State {
    desired: bool,
    revision: u64,
    closed: bool,
    receipt: Option<Instant>,
    pending: bool,
    failed: bool,
}
impl State {
    fn snapshot(&self, now: Instant) -> MonoSnapshot {
        let enabled = self.receipt.is_some_and(|at| {
            now.checked_duration_since(at).is_some_and(|age| age <= RECEIPT_AGE)
        });
        MonoSnapshot {
            enabled,
            pending: self.pending,
            failed: self.failed || (self.receipt.is_some() && !enabled),
        }
    }
    fn request(&mut self, value: bool) -> bool {
        if self.closed || (self.desired == value && (self.pending || !self.failed)) {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        self.desired = value;
        self.pending = true;
        self.failed = false;
        true
    }
    fn current(&self, revision: u64) -> bool {
        !self.closed && self.desired && self.revision == revision
    }
    #[cfg(any(target_os = "linux", test))]
    fn suspend_receipt(&mut self, revision: u64) -> bool {
        if !self.current(revision) {
            return false;
        }
        self.receipt = None;
        self.pending = true;
        true
    }

    fn finish(&mut self, revision: u64, failed: bool) {
        if self.revision == revision {
            self.desired = false;
            self.pending = false;
            self.failed = failed;
        }
        // Only one worker owns the resource. No other generation may have
        // published an enabled receipt while this worker was releasing it.
        self.receipt = None;
    }
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    change: Condvar,
}

/// Only explicit request() starts a worker. A controller is not clonable, and
/// a worker never owns the UI controller; Drop retires its authority.
#[derive(Debug, Default)]
pub(crate) struct MonoController {
    shared: Arc<Shared>,
    #[cfg(target_os = "linux")]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl MonoController {
    pub(crate) fn snapshot(&self) -> MonoSnapshot {
        self.shared.state.lock().map(|s| s.snapshot(Instant::now()))
            .unwrap_or(MonoSnapshot { failed: true, ..Default::default() })
    }
    pub(crate) fn request(&mut self, enabled: bool) {
        let Ok(mut state) = self.shared.state.lock() else { return };
        if !state.request(enabled) { return; }
        #[cfg(target_os = "linux")]
        {
            // No thread even for an initial explicit Off. After a failure a
            // completed worker can be replaced only by an explicit request.
            if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
                self.worker.take();
            }
            if self.worker.is_none() {
                if !enabled {
                    let revision = state.revision;
                    state.finish(revision, false);
                    return;
                }
                let shared = self.shared.clone();
                match std::thread::Builder::new().name("aurora-mono-route".into())
                    .spawn(move || worker(shared)) {
                    Ok(handle) => self.worker = Some(handle),
                    Err(_) => { let revision = state.revision; state.finish(revision, true); }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let revision = state.revision;
            state.finish(revision, enabled);
        }
        self.shared.change.notify_all();
    }
}

impl Drop for MonoController {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.closed = true;
            state.desired = false;
            state.revision = state.revision.wrapping_add(1);
            self.shared.change.notify_all();
        }
        // Never join / wait for PipeWire on a UI frame. The worker unwinds
        // its own lease; the Linux child also has a parent-death guard.
    }
}

#[cfg(target_os = "linux")]
fn worker(shared: Arc<Shared>) {
    loop {
        let revision = {
            let mut s = match shared.state.lock() { Ok(s) => s, Err(_) => return };
            while !s.closed && !s.desired {
                if s.pending {
                    let rev = s.revision;
                    s.finish(rev, false);
                }
                s = match shared.change.wait(s) { Ok(s) => s, Err(_) => return };
            }
            if s.closed { return; }
            s.revision
        };
        let current = || shared.state.lock().is_ok_and(|s| s.current(revision));
        let (mut lease, mut failed) = match route::Lease::activate(&current) {
            Ok(lease) => (Some(lease), false),
            Err(cleanup_failed) => (None, cleanup_failed || current()),
        };
        if let Some(active) = lease.as_mut() {
            use route::Readback;
            // Activation already obtained exact graph/default readback.
            let mut confirmed_at = Instant::now();
            loop {
                let deadline = confirmed_at + RECEIPT_AGE;
                {
                    let Ok(mut s) = shared.state.lock() else { break };
                    if !s.current(revision) { break; }
                    if Instant::now() >= deadline {
                        s.suspend_receipt(revision);
                        failed = true;
                        break;
                    }
                    s.receipt = Some(confirmed_at);
                    s.pending = false;
                    s.failed = false;
                    let Ok((s, _)) = shared.change.wait_timeout(s, Duration::from_millis(400)) else { break };
                    if !s.current(revision) { break; }
                }

                let fresh = || current() && Instant::now() < deadline;
                let mut readback = active.readback(&fresh);
                if readback == Readback::Unavailable && fresh() {
                    {
                        let Ok(mut s) = shared.state.lock() else { break };
                        if !s.suspend_receipt(revision) { break; }
                    }
                    // A torn/unavailable sample warrants at most one read-only
                    // resample inside the original receipt's lifetime. Never
                    // reactivate, select a target, or reassert the default.
                    readback = active.readback(&fresh);
                }

                let observed_at = Instant::now();
                if readback == Readback::Confirmed && observed_at < deadline {
                    confirmed_at = observed_at;
                    continue;
                }

                failed = current();
                if let Ok(mut s) = shared.state.lock() { s.suspend_receipt(revision); }
                break;
            }
            if !active.release() { failed = true; }
        }
        let Ok(mut s) = shared.state.lock() else { return };
        // A different explicit request can have arrived during cleanup.
        // Never publish a failure/success of an older enable over it.
        if s.revision == revision {
            s.finish(revision, failed);
        } else {
            s.receipt = None;
            if !s.desired {
                let rev = s.revision;
                s.finish(rev, failed);
            }
        }
        if s.closed { return; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w50_mono_controller_is_off_by_default_and_generation_scoped() {
        fn traits<T: Default + std::fmt::Debug + Send + Sync>() {}
        traits::<MonoController>();
        let c = MonoController::default();
        assert_eq!(c.snapshot(), MonoSnapshot::default());
        let mut s = State::default();
        let t = Instant::now();
        assert!(!s.request(false));
        assert!(s.request(true));
        let first = s.revision;
        assert!(!s.request(true));
        assert!(s.snapshot(t).pending && !s.snapshot(t).enabled);
        s.receipt = Some(t);
        s.pending = false;
        assert!(s.snapshot(t).enabled);
        assert!(!s.snapshot(t + RECEIPT_AGE + Duration::from_millis(1)).enabled);
        assert!(s.request(false));
        assert!(!s.current(first));
        assert!(s.snapshot(t).pending);
        assert!(s.request(true));
        let fresh = s.revision;
        s.finish(first, true);
        assert!(s.current(fresh) && s.pending && !s.failed);
        s.finish(fresh, true);
        assert!(s.failed && !s.desired && !s.snapshot(t).enabled);
        assert!(s.request(true)); // only an explicit retry
    }

    #[test]
    fn w52_mono_readback_recovery_is_pending_without_old_receipt_or_new_request() {
        let mut s = State::default();
        let t = Instant::now();
        assert!(s.request(true));
        let original = s.revision;
        s.receipt = Some(t);
        s.pending = false;

        assert!(s.suspend_receipt(original));
        assert_eq!(s.snapshot(t), MonoSnapshot { enabled: false, pending: true, failed: false });
        assert!(s.current(original));
        assert!(!s.request(true));

        assert!(s.request(false));
        assert!(!s.suspend_receipt(original));
        assert!(!s.current(original));
        assert_eq!(s.snapshot(t), MonoSnapshot { enabled: false, pending: true, failed: false });
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn w50_mono_unsupported_host_reports_failure_without_side_effects() {
        let mut c = MonoController::default();
        c.request(true);
        assert_eq!(c.snapshot(), MonoSnapshot { enabled: false, pending: false, failed: true });
        c.request(false);
        assert_eq!(c.snapshot(), MonoSnapshot::default());
    }
}
