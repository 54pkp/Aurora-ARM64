//! One explicit StopGame can authorize one pass over a proven game scope.
//! There is no retry, process-name search, directory fallback or escalation.
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod system;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use system::Scope;

pub(super) const UNVERIFIED: &str = "Cannot safely identify this game for closing. Exit from inside the game.";
pub(super) const FAILED: &str = "Could not close the verified game processes. Exit from inside the game.";

// Independent of wall time, monotonic across reconnects and concurrent senders.
// Zero is a permanently invalid request, including on counter exhaustion.
pub(super) fn order() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut next = NEXT.load(Ordering::Relaxed);
    while let Some(value) = next.checked_add(1) {
        match NEXT.compare_exchange_weak(next, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(n) => return n,
            Err(n) => next = n,
        }
    }
    0
}

// A preparation is session-local and grants no authority over processes.
// The Cloud turn labels asynchronous continuations. The queue stamp also
// rejects a cancellation queued before the next Play for the same title.
struct Preparation {
    turn: u64,
    issued: u64,
    live: Arc<()>,
}

#[derive(Default)]
pub(super) struct Preparations {
    active: std::collections::BTreeMap<u32, Preparation>,
    files: std::collections::BTreeMap<u32, u64>,
}

impl Preparations {
    pub(super) fn begin(&mut self, app: u32, turn: u64, issued: u64) {
        self.active.insert(app, Preparation { turn, issued, live: Arc::new(()) });
    }

    pub(super) fn turn(&self, app: u32) -> Option<u64> {
        self.active.get(&app).map(|job| job.turn)
    }

    // Queued work cannot keep an abandoned launch alive.
    pub(super) fn queued(&self, app: u32) -> Weak<()> {
        self.active.get(&app).map(|job| Arc::downgrade(&job.live)).unwrap_or_default()
    }

    // Cancellation revokes the launch, not an in-flight filesystem writer.
    // A retry may start only after that worker's own receipt.
    pub(super) fn wait_for_files(&mut self, app: u32, turn: u64) {
        self.files.insert(app, turn);
    }

    pub(super) fn busy(&self, app: u32) -> bool {
        self.files.contains_key(&app)
    }

    pub(super) fn owns_files(&self, app: u32, turn: u64) -> bool {
        self.files.get(&app) == Some(&turn)
    }

    pub(super) fn files_done(&mut self, app: u32, turn: u64) -> bool {
        if !self.owns_files(app, turn) {
            return false;
        }
        self.files.remove(&app);
        self.turn(app) == Some(turn)
    }

    pub(super) fn cancel(&mut self, app: u32, issued: u64) -> Option<u64> {
        let job = self.active.get(&app)?;
        if job.issued == 0 || issued <= job.issued {
            return None;
        }
        let turn = job.turn;
        self.finish(app);
        Some(turn)
    }

    pub(super) fn finish(&mut self, app: u32) {
        self.active.remove(&app);
    }
}

fn members(stat: &str, procs: &str) -> Result<BTreeSet<u32>, ()> {
    // No delegated subgroups or recursive tree traversal. The kernel may
    // repeat a PID during a read, so collapse duplicates in one snapshot.
    let mut rows = stat.lines().filter(|s| s.split_ascii_whitespace().next() == Some("nr_descendants"));
    if rows.next() != Some("nr_descendants 0") || rows.next().is_some() {
        return Err(());
    }
    procs.lines().map(|s| s.parse::<u32>().map_err(|_| ())).collect()
}

fn start_ticks(stat: &str) -> Result<u64, ()> {
    // /proc/PID/stat field 22. The comm in parentheses can contain spaces,
    // parentheses or a newline, so count fields only after its last ')'.
    let tail = stat.rsplit_once(") ").ok_or(())?.1;
    if tail.starts_with("Z ") || tail.starts_with("X ") || tail.starts_with("x ") {
        return Err(());
    }
    tail.split_ascii_whitespace().nth(19).ok_or(())?.parse().map_err(|_| ())
}

pub(super) trait Owned {
    type Process;
    fn app(&self) -> u32;
    fn members(&self) -> Result<BTreeSet<u32>, ()>;
    fn birth(&self, pid: u32) -> Result<u64, ()>;
    fn pin(&self, pid: u32) -> Result<Self::Process, ()>;
    fn terminate(&self, process: &Self::Process) -> Result<(), ()>;
}

pub(super) enum Action<T> {
    Legacy,
    Ignore,
    Unverified,
    Run(Request<T>),
}

enum Route<T> {
    Legacy,
    Scoped(Option<T>),
}

pub(super) struct Gate<T> {
    since: u64,
    route: Route<T>,
    live: Arc<Mutex<bool>>,
    sent: bool,
}

impl<T> Gate<T> {
    pub(super) fn legacy() -> Self {
        Self {
            since: order(),
            route: Route::Legacy,
            live: Arc::new(Mutex::new(true)),
            sent: false,
        }
    }

    pub(super) fn game(target: Option<T>) -> Self {
        let mut gate = Self::legacy();
        gate.route = Route::Scoped(target);
        gate
    }

    pub(super) fn scoped(&self) -> bool {
        matches!(self.route, Route::Scoped(_))
    }

    pub(super) fn revoke(&self) {
        if let Ok(mut live) = self.live.lock() {
            *live = false;
        }
    }

    pub(super) fn current(&self, serial: u64) -> bool {
        self.since == serial && self.live.lock().is_ok_and(|live| *live)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn accepts_join(&self, issued: u64) -> bool {
        self.since != 0 && issued > self.since && !self.sent && self.current(self.since)
    }

    pub(super) fn request(&mut self, id: u32, current: Option<u32>, issued: u64) -> Action<T>
    where
        T: Owned,
    {
        if self.since == 0 || issued <= self.since || self.sent || !self.current(self.since) {
            return Action::Ignore;
        }
        let Route::Scoped(target) = &mut self.route else {
            return Action::Legacy;
        };
        if current != Some(id) {
            return Action::Ignore;
        }
        let Some(scope) = target.take().filter(|target| target.app() == id) else {
            return Action::Unverified;
        };
        self.sent = true;
        Action::Run(Request {
            serial: self.since,
            live: Arc::downgrade(&self.live),
            scope,
        })
    }
}

impl<T> Drop for Gate<T> {
    fn drop(&mut self) {
        self.revoke();
    }
}

pub(super) struct Request<T> {
    pub(super) serial: u64,
    live: Weak<Mutex<bool>>,
    scope: T,
}

impl<T: Owned> Request<T> {
    /// Pin the entire snapshot before sending anything. Exit or movement
    /// during validation aborts this attempt. Never follow a replacement PID.
    pub(super) fn send(self) -> Result<bool, ()> {
        if !self.live.upgrade().is_some_and(|live| live.lock().is_ok_and(|v| *v)) {
            return Ok(false);
        }
        let members = self.scope.members()?;
        if members.is_empty() {
            return Ok(false);
        }
        if members.len() > 256 || members.first().is_none_or(|n| *n <= 1) {
            return Err(());
        }
        let mut pinned = Vec::with_capacity(members.len());
        for &pid in &members {
            let birth = self.scope.birth(pid)?;
            let handle = self.scope.pin(pid)?;
            if birth != self.scope.birth(pid)? {
                return Err(());
            }
            pinned.push((pid, birth, handle));
        }
        if self.scope.members()? != members {
            return Err(());
        }
        for (pid, birth, handle) in pinned {
            if birth != self.scope.birth(pid)? {
                return Err(());
            }
            let Some(token) = self.live.upgrade() else { return Ok(false) };
            let live = token.lock().map_err(|_| ())?;
            if !*live {
                return Ok(false);
            }
            // Only this bounded syscall shares a lock with retirement.
            self.scope.terminate(&handle)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

    #[test]
    fn preparation_cancel_is_local_and_does_not_authorize_a_later_stop() {
        let mut active = Preparations::default();
        let before = order();
        active.begin(7, 10, order());
        active.wait_for_files(7, 10);
        assert!(active.busy(7));
        active.begin(8, 11, order());
        let cancel = order();
        assert_eq!(active.cancel(7, before), None);
        assert_eq!(active.cancel(7, 0), None);
        assert_eq!(active.cancel(7, cancel), Some(10));
        assert_eq!(active.turn(7), None);
        assert_eq!(active.turn(8), Some(11));
        assert!(active.busy(7));
        assert!(!active.files_done(7, 9));
        assert!(active.busy(7));
        assert!(!active.files_done(7, 10));
        assert!(!active.busy(7));
        active.begin(7, 12, order());
        active.wait_for_files(7, 12);
        assert!(!active.files_done(7, 10));
        assert!(active.busy(7));
        assert!(active.files_done(7, 12));
        assert_eq!(active.cancel(7, cancel), None);
        assert_ne!(active.turn(7), Some(10));
        assert_eq!(active.turn(7), Some(12));
        active.finish(7);
        assert_eq!(active.cancel(7, order()), None);
    }

    #[test]
    fn queued_work_does_not_keep_a_cancelled_or_replaced_launch_alive() {
        let mut jobs = Preparations::default();
        assert!(jobs.queued(7).upgrade().is_none());
        jobs.begin(7, 1, order());
        let first = jobs.queued(7);
        assert_eq!(jobs.cancel(7, order()), Some(1));
        jobs.begin(7, 2, order());
        assert!(first.upgrade().is_none());
        let second = jobs.queued(7);
        assert!(second.upgrade().is_some());
        jobs.begin(7, 3, order());
        assert!(second.upgrade().is_none());
        let current = jobs.queued(7);
        drop(jobs);
        assert!(current.upgrade().is_none());
    }

    // Simulation only. No procfs, signals, executables or live cgroups.
    #[derive(Clone, Copy, Default, PartialEq, Eq)]
    enum Fault {
        #[default]
        None,
        NewInode,
        ForeignUid,
        Moved,
        ReuseAtPin,
        ReuseAfterPin,
        NoPidfd,
        Delegated,
        NewMember,
        Denied,
    }

    #[derive(Default)]
    struct Model {
        members: BTreeMap<u32, u64>,
        fault: Fault,
        reads: usize,
        sent: Vec<(u32, u64)>,
        revoked: Option<Weak<Mutex<bool>>>,
    }

    #[derive(Clone)]
    struct Fake(Rc<RefCell<Model>>);

    impl Fake {
        fn new(fault: Fault) -> Self {
            Self(Rc::new(RefCell::new(Model {
                members: BTreeMap::from([(31, 480), (42, 540)]),
                fault,
                ..Default::default()
            })))
        }

        fn start(&self) -> Gate<Self> {
            Gate::game(Some(self.clone()))
        }
    }

    impl Owned for Fake {
        type Process = (u32, u64);
        fn app(&self) -> u32 {
            11
        }
        fn members(&self) -> Result<BTreeSet<u32>, ()> {
            let mut m = self.0.borrow_mut();
            m.reads += 1;
            if matches!(m.fault, Fault::NewInode | Fault::Delegated) {
                return Err(());
            }
            if m.reads == 2 {
                match m.fault {
                    Fault::NewMember => {
                        m.members.insert(52, 730);
                    }
                    Fault::ReuseAfterPin => {
                        m.members.insert(31, 666);
                    }
                    _ => {}
                }
                if let Some(gate) = m.revoked.take().and_then(|w| w.upgrade()) {
                    *gate.lock().unwrap() = false;
                }
            }
            Ok(m.members.keys().copied().collect())
        }
        fn birth(&self, pid: u32) -> Result<u64, ()> {
            let m = self.0.borrow();
            if pid == 42 && matches!(m.fault, Fault::ForeignUid | Fault::Moved) {
                return Err(());
            }
            m.members.get(&pid).copied().ok_or(())
        }
        fn pin(&self, pid: u32) -> Result<Self::Process, ()> {
            let mut m = self.0.borrow_mut();
            let handle = (pid, m.members[&pid]);
            if pid == 42 {
                match m.fault {
                    Fault::NoPidfd => return Err(()),
                    Fault::ReuseAtPin => {
                        m.members.insert(pid, 733);
                    }
                    _ => {}
                }
            }
            Ok(handle)
        }
        fn terminate(&self, handle: &Self::Process) -> Result<(), ()> {
            let mut m = self.0.borrow_mut();
            assert_eq!(m.members.get(&handle.0), Some(&handle.1));
            m.sent.push(*handle);
            if m.fault == Fault::Denied { Err(()) } else { Ok(()) }
        }
    }

    fn worker(gate: &mut Gate<Fake>) -> Request<Fake> {
        let Action::Run(job) = gate.request(11, Some(11), order()) else {
            panic!("expected authorized request")
        };
        job
    }

    #[test]
    fn detached_members_get_one_pass_without_the_original_leader() {
        let f = Fake::new(Fault::None);
        let mut gate = f.start();
        assert!(f.0.borrow().sent.is_empty());
        let job = worker(&mut gate);
        assert!(gate.current(job.serial));
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        assert_eq!(job.send(), Ok(true));
        assert_eq!(f.0.borrow().sent, [(31, 480), (42, 540)]);
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
    }

    #[test]
    fn current_app_identity_and_fresh_intent_are_required() {
        let before = order();
        let f = Fake::new(Fault::None);
        let mut gate = f.start();
        for stale in [0, before, gate.since] {
            assert!(matches!(gate.request(11, Some(11), stale), Action::Ignore));
        }
        for current in [None, Some(12)] {
            assert!(matches!(gate.request(11, current, order()), Action::Ignore));
        }
        assert_eq!(f.0.borrow().reads, 0);
        assert!(matches!(gate.request(12, Some(12), order()), Action::Unverified));
        let mut missing = Gate::<Fake>::game(None);
        assert!(missing.scoped());
        assert!(matches!(missing.request(11, Some(11), order()), Action::Unverified));
        assert!(f.0.borrow().sent.is_empty());
    }

    #[test]
    fn a_queued_request_and_a_started_job_do_not_cross_relaunch() {
        let f = Fake::new(Fault::None);
        let mut first = f.start();
        let queued = order();
        let job = worker(&mut first);
        drop(first);
        let mut reopened = f.start();
        assert!(!reopened.current(job.serial));
        assert!(matches!(reopened.request(11, Some(11), queued), Action::Ignore));
        assert_eq!(job.send(), Ok(false));
        assert_eq!(f.0.borrow().reads, 0);
        assert_eq!(worker(&mut reopened).send(), Ok(true));
    }

    #[test]
    fn revocation_before_or_during_validation_cancels_without_signalling() {
        let f = Fake::new(Fault::None);
        let mut gate = f.start();
        let job = worker(&mut gate);
        gate.revoke();
        assert_eq!(job.send(), Ok(false));
        let mut gate = f.start();
        f.0.borrow_mut().revoked = Some(Arc::downgrade(&gate.live));
        assert_eq!(worker(&mut gate).send(), Ok(false));
        assert!(f.0.borrow().sent.is_empty());
    }

    #[test]
    fn refusal_during_validation_has_no_partial_effect_or_fallback() {
        for fault in [
            Fault::NewInode,
            Fault::ForeignUid,
            Fault::Moved,
            Fault::ReuseAtPin,
            Fault::ReuseAfterPin,
            Fault::NoPidfd,
            Fault::Delegated,
            Fault::NewMember,
        ] {
            let f = Fake::new(fault);
            let mut gate = f.start();
            assert_eq!(worker(&mut gate).send(), Err(()));
            assert!(f.0.borrow().sent.is_empty());
            assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        }
    }

    #[test]
    fn empty_reserved_and_oversized_snapshots_never_signal() {
        for pids in [vec![], vec![0, 7], vec![1, 7], (2..=258).collect()] {
            let f = Fake::new(Fault::None);
            f.0.borrow_mut().members = pids.iter().map(|&pid| (pid, 100)).collect();
            let mut gate = f.start();
            assert_eq!(worker(&mut gate).send(), if pids.is_empty() { Ok(false) } else { Err(()) });
            assert!(f.0.borrow().sent.is_empty());
        }
    }

    #[test]
    fn direct_members_require_a_single_empty_descendant_count() {
        let ok = "nr_descendants 0\nnr_dying_descendants 0\n";
        assert_eq!(members(ok, "21\n29\n21\n"), Ok(BTreeSet::from([21, 29])));
        assert_eq!(members(ok, ""), Ok(BTreeSet::new()));
        for snapshot in ["", "nr_descendants 2", "nr_descendants 0\nnr_descendants 1"] {
            assert!(members(snapshot, "21\n").is_err());
        }
        assert!(members(ok, "21\nunknown\n").is_err());
    }

    #[test]
    fn proc_stat_start_field_survives_unusual_comm_and_rejects_dead_tasks() {
        let stat = format!("31 (game) )\n console) S {}478203 999 111", "0 ".repeat(18));
        assert_eq!(start_ticks(&stat), Ok(478203));
        for dead in [" Z ", " X ", " x "] {
            assert!(start_ticks(&stat.replace(" S ", dead)).is_err());
        }
        assert!(start_ticks("31 (game) S 43").is_err());
    }

    #[test]
    fn permission_denied_does_not_escalate_or_retry() {
        let f = Fake::new(Fault::Denied);
        let mut gate = f.start();
        assert_eq!(worker(&mut gate).send(), Err(()));
        assert_eq!(f.0.borrow().sent, [(31, 480)]);
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
    }

    #[test]
    fn explicit_legacy_routes_keep_the_original_dispatch() {
        let stale = order();
        let mut legacy = Gate::<Fake>::legacy();
        assert!(!legacy.scoped());
        assert!(matches!(legacy.request(11, None, stale), Action::Ignore));
        assert!(matches!(legacy.request(11, None, order()), Action::Legacy));
    }
}
