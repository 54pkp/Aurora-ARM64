//! One explicit StopGame or an exact pending launch abort can authorize one pass over a proven game scope.
//! There is no retry, process-name search, directory fallback or escalation.
use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// A slow Proton boot may take over a minute. Never carry that tolerance
/// over to an already visible window, a queued job, or a different launch.
pub(super) const ABORT_WAIT: Duration = Duration::from_secs(120);
const FIRST_FRAME_LIMIT: Duration = Duration::from_secs(2);

pub(super) struct PendingAbort {
    pub(super) app: u32,
    run: Weak<std::sync::atomic::AtomicBool>,
    owner: u64,
    turn: u64,
    at: Instant,
}

impl PendingAbort {
    pub(super) fn arm(ticket: &crate::LaunchAbortTicket, owner: u64, turn: u64,
        worker: &Arc<std::sync::atomic::AtomicBool>, now: Instant) -> Option<Self> {
        (owner != 0 && owner == ticket.owner && turn != 0 && ticket.app != 0
            && ticket.run.ptr_eq(&Arc::downgrade(worker)) && !worker.load(Ordering::Acquire)
            && !ticket.claimed.swap(true, Ordering::AcqRel))
            .then(|| Self { app: ticket.app, owner, turn, run: ticket.run.clone(), at: now })
    }

    pub(super) fn current(&self, app: u32, owner: u64, turn: u64, worker: Option<&Arc<std::sync::atomic::AtomicBool>>) -> bool {
        self.app == app && self.owner == owner && self.turn == turn
            && worker.is_some_and(|w| self.run.ptr_eq(&Arc::downgrade(w)))
    }

    pub(super) fn deadline(&self) -> Instant { self.at + ABORT_WAIT }
}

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

    pub(super) fn accepts_abort(&self, app: u32, turn: u64, issued: u64) -> bool {
        self.active.get(&app).is_some_and(|p| p.issued != 0 && issued > p.issued && turn == p.turn)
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

// Absence from a second cgroup.procs read does not prove exit. A pinned
// task may instead have moved, or the scope may have become unreadable.
pub(super) trait ExitProof {
    fn exited(&self) -> bool;
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl ExitProof for std::os::fd::OwnedFd {
    fn exited(&self) -> bool {
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd { fd: self.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one live pidfd obtained from Scope::pin. A zero timeout
        // reads readiness once without blocking, reaping or sending a signal.
        let ready = unsafe { libc::poll(&mut fd, 1, 0) };
        ready == 1 && fd.revents & libc::POLLIN != 0 && fd.revents & !(libc::POLLIN | libc::POLLHUP) == 0
    }
}

pub(super) trait Owned {
    type Process: ExitProof;
    fn app(&self) -> u32;
    fn members(&self) -> Result<BTreeSet<u32>, ()>;
    fn birth(&self, pid: u32) -> Result<u64, ()>;
    fn pin(&self, pid: u32) -> Result<Self::Process, ()>;
    fn terminate(&self, process: &Self::Process) -> Result<(), ()>;
}

// A game-window peer already pinned by the original accepted private launch.
// No fresh enumeration, name, launcher PID or directory creates this authority.
pub(super) struct ForcePeer<P> {
    pid: u32,
    birth: u64,
    process: P,
}

impl<P: ExitProof> ForcePeer<P> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(super) fn from_original<T: Owned<Process = P>>(
        scope: &T, pid: u32, birth: u64, process: P,
    ) -> Option<Self> {
        let peer = Self { pid, birth, process };
        (!peer.process.exited() && scope.birth(pid) == Ok(birth)
            && scope.members().is_ok_and(|pids| pids.contains(&pid))
            && scope.birth(pid) == Ok(birth) && !peer.process.exited()).then_some(peer)
    }

    // Conservative admission: no other remaining member can be mistaken for
    // the one originally proved game peer. A live helper also bars force.
    fn current_unique<T: Owned<Process = P>>(&self, scope: &T) -> bool {
        !self.process.exited() && scope.birth(self.pid) == Ok(self.birth)
            && scope.members().is_ok_and(|pids| pids == BTreeSet::from([self.pid]))
            && scope.birth(self.pid) == Ok(self.birth) && !self.process.exited()
    }
}

/// A process ID/birth pair cannot establish that the original reviewed
/// game *window* and login have stayed current through a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ForceReviewIdentity {
    owner: u64,
    login: u64,
    wake: u64,
    window: u64,
    occupancy: u64,
}

impl ForceReviewIdentity {
    fn complete(self) -> bool {
        [self.owner, self.login, self.wake, self.window, self.occupancy].into_iter().all(|value| value != 0)
    }
}

pub(super) trait ForceOwned: Owned {
    // None means there is no continuous, current proof. Never substitute a
    // PID, a fresh launcher, or an ordinary stop receipt for this witness.
    fn review_identity(&self) -> Option<ForceReviewIdentity> { None }
    fn force_peer(&self) -> Option<&ForcePeer<Self::Process>>;
    fn force_one(&self, _: &Self::Process) -> Result<(), ()> { Err(()) }
}

// Possesses the original scope and original peer FD, not a future lookup.
// Only a successfully sent reviewed ordinary stop may create this value.
pub(super) struct ForceRequest<T> {
    pub(super) serial: u64,
    identity: ForceReviewIdentity,
    retired: AtomicBool,
    live: Weak<Mutex<bool>>,
    scope: T,
}

impl<T: ForceOwned> ForceRequest<T> {
    pub(super) fn ready(&self) -> bool {
        if self.retired.load(Ordering::Acquire) { return false; }
        let current = self.live.upgrade().is_some_and(|live| live.lock().is_ok_and(|v| *v))
            && self.scope.review_identity() == Some(self.identity)
            && self.scope.force_peer().is_some_and(|peer| peer.current_unique(&self.scope));
        if !current { self.retired.store(true, Ordering::Release); }
        current
    }

    pub(super) fn send(self) -> Result<bool, ()> {
        let Some(live) = self.live.upgrade() else { return Ok(false); };
        let live = live.lock().map_err(|_| ())?;
        if !*live || self.retired.load(Ordering::Acquire) { return Ok(false); }
        let Some(peer) = self.scope.force_peer() else { return Err(()); };
        if !peer.current_unique(&self.scope) || self.scope.review_identity() != Some(self.identity) { return Err(()); }
        self.scope.force_one(&peer.process)?;
        Ok(true)
    }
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

    /// Read-only projection of the actor's real one-shot scoped gate.
    /// Neither a legacy route nor a scope-less observer admits ordinary Exit.
    pub(super) fn normal_exit_ready(&self, app: u32, current: Option<u32>) -> bool
    where T: Owned {
        self.since != 0 && !self.sent && current == Some(app) && self.current(self.since)
            && matches!(&self.route, Route::Scoped(Some(scope)) if scope.app() == app)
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
        Self::take(target, id, current, self.since, &self.live, &mut self.sent, None)
    }

    /// This is not an ordinary Stop with a fabricated post-start issue stamp.
    /// The consuming caller has matched the pending worker and a fresh,
    /// directly owned window. A normal cancellation never creates this permit.
    pub(super) fn abort(&mut self, intent: PendingAbort, current: Option<u32>, first: Instant, now: Instant) -> Action<T>
    where T: Owned {
        let deadline = (first + FIRST_FRAME_LIMIT).min(intent.deadline());
        if first < intent.at || now < first || now >= deadline || self.sent || self.since == 0
            || !self.current(self.since) || !intent.run.upgrade().is_some_and(|w| !w.load(Ordering::Acquire)) {
            return Action::Ignore;
        }
        let Route::Scoped(target) = &mut self.route else { return Action::Ignore; };
        Self::take(target, intent.app, current, self.since, &self.live, &mut self.sent, Some(deadline))
    }

    fn take(target: &mut Option<T>, id: u32, current: Option<u32>, serial: u64,
        live: &Arc<Mutex<bool>>, sent: &mut bool, deadline: Option<Instant>) -> Action<T>
    where T: Owned {
        if current != Some(id) {
            return Action::Ignore;
        }
        // Focus may cross titles while the native surface is remapping. A
        // mismatched observation must not consume another game's only handle.
        if target.as_ref().is_none_or(|scope| scope.app() != id) {
            return Action::Unverified;
        }
        let Some(scope) = target.take() else { return Action::Unverified };
        *sent = true;
        Action::Run(Request {
            serial, deadline,
            live: Arc::downgrade(live),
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
    deadline: Option<Instant>,
    live: Weak<Mutex<bool>>,
    scope: T,
}

impl<T: Owned> Request<T> {
    /// Pin the entire snapshot before sending anything. Never follow a
    /// replacement PID. Only proven exits can shrink the original set.
    pub(super) fn send(self) -> Result<bool, ()> {
        self.send_inner(|_, _| {})
    }

    fn send_inner(&self, mut signalled: impl FnMut(u32, u64)) -> Result<bool, ()> {
        if self.deadline.is_some_and(|d| Instant::now() >= d) { return Err(()); }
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
        let mut remaining = self.scope.members()?;
        if remaining != members {
            // A launcher can finish between pinning and the final read.
            // Do not strand the game behind that one-shot Stop request.
            if !remaining.is_subset(&members)
                || pinned.iter().any(|(pid, _, handle)| !remaining.contains(pid) && !handle.exited())
            {
                return Err(());
            }
            pinned.retain(|(pid, _, _)| remaining.contains(pid));
            if pinned.is_empty() {
                return Ok(false);
            }
            if self.scope.members()? != remaining {
                return Err(());
            }
        }
        for (pid, birth, _) in &pinned {
            if *birth != self.scope.birth(*pid)? {
                return Err(());
            }
        }
        let mut sent = false;
        for &(pid, birth, ref handle) in &pinned {
            match self.scope.birth(pid) {
                Ok(now) if now == birth && remaining.contains(&pid) => {}
                // A crashing game can exit just before the first signal too.
                // Skip only a dead pin with fresh evidence, never a failed
                // signal, a reused PID, a new member or a live move.
                Err(()) if handle.exited() => {
                    let now = self.scope.members()?;
                    // More than one task may have disappeared together. A
                    // single ready pidfd cannot vouch for a second live move.
                    if now.contains(&pid)
                        || !now.is_subset(&remaining)
                        || pinned.iter().any(|(other, _, pin)| {
                            *other != pid && remaining.contains(other) && !now.contains(other) && !pin.exited()
                        })
                    {
                        return Err(());
                    }
                    remaining = now;
                    continue;
                }
                _ => return Err(()),
            }
            let Some(token) = self.live.upgrade() else { return Ok(false) };
            let live = token.lock().map_err(|_| ())?;
            if !*live {
                return Ok(false);
            }
            // Only this bounded syscall shares a lock with retirement.
            if self.deadline.is_some_and(|d| Instant::now() >= d) { return Err(()); }
            self.scope.terminate(handle)?;
            signalled(pid, birth);
            sent = true;
        }
        Ok(sent)
    }
}

impl<T: ForceOwned> Request<T> {
    // Distinct entry point only for the actor's admitted ordinary review.
    // The abort route uses send(), and a failed/refused ordinary signal can
    // never mint an escalation witness. Never force here.
    pub(super) fn send_reviewed(self) -> Result<(bool, Option<ForceRequest<T>>), ()> {
        let identity = self.scope.review_identity().filter(|identity| identity.complete());
        let original = identity.and_then(|_| self.scope.force_peer().map(|peer| (peer.pid, peer.birth)));
        let mut peer_signalled = false;
        let sent = self.send_inner(|pid, birth| {
            peer_signalled |= original == Some((pid, birth));
        })?;
        let candidate = identity.filter(|_| sent && peer_signalled && self.deadline.is_none())
            .map(|identity| ForceRequest { serial: self.serial, identity, retired: AtomicBool::new(false), live: self.live, scope: self.scope })
            .filter(ForceRequest::ready);
        Ok((sent, candidate))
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
        LaterReuse,
        HelperExited,
        HelperMoved,
        AllExited,
        ChangedAgain,
        ExitDuringClose,
        ExitBeforeFirstClose,
        MoveBeforeFirstClose,
        ExitAndMoveDuringClose,
        MoveDuringClose,
        JoinDuringClose,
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
        births: usize,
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

    struct FakePin(u32, u64, bool);

    impl ExitProof for FakePin {
        fn exited(&self) -> bool {
            self.2
        }
    }

    impl Owned for Fake {
        type Process = FakePin;
        fn app(&self) -> u32 {
            11
        }
        fn members(&self) -> Result<BTreeSet<u32>, ()> {
            let mut m = self.0.borrow_mut();
            m.reads += 1;
            if matches!(m.fault, Fault::NewInode | Fault::Delegated) {
                return Err(());
            }
            if m.reads == 3 && m.fault == Fault::ChangedAgain {
                m.members.insert(99, 990);
            }
            if m.reads == 2 {
                match m.fault {
                    Fault::HelperExited | Fault::HelperMoved | Fault::ChangedAgain => {
                        m.members.remove(&42);
                    }
                    Fault::AllExited => m.members.clear(),
                    Fault::LaterReuse => {
                        m.members.insert(42, 888);
                    }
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
            let mut m = self.0.borrow_mut();
            m.births += 1;
            // Two identity checks per pin, then a full pre-send validation.
            if m.births == 7 && pid == 31 && matches!(m.fault, Fault::ExitBeforeFirstClose | Fault::MoveBeforeFirstClose) {
                m.members.remove(&31);
            }
            if pid == 42 && matches!(m.fault, Fault::ForeignUid | Fault::Moved) {
                return Err(());
            }
            m.members.get(&pid).copied().ok_or(())
        }
        fn pin(&self, pid: u32) -> Result<Self::Process, ()> {
            let mut m = self.0.borrow_mut();
            let exited = m.fault == Fault::AllExited
                || (pid == 31 && m.fault == Fault::ExitBeforeFirstClose)
                || (pid == 42 && matches!(m.fault, Fault::HelperExited | Fault::ChangedAgain | Fault::ExitDuringClose | Fault::ExitAndMoveDuringClose | Fault::JoinDuringClose));
            let handle = FakePin(pid, m.members[&pid], exited);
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
            m.sent.push((handle.0, handle.1));
            if handle.0 == 31
                && matches!(m.fault, Fault::ExitDuringClose | Fault::ExitAndMoveDuringClose | Fault::MoveDuringClose | Fault::JoinDuringClose)
            {
                m.members.remove(&42);
                if m.fault == Fault::JoinDuringClose {
                    m.members.insert(99, 990);
                } else if m.fault == Fault::ExitAndMoveDuringClose {
                    m.members.remove(&72);
                }
            }
            if m.fault == Fault::Denied { Err(()) } else { Ok(()) }
        }
    }

    struct ControlledFake {
        base: Fake,
        original: Option<ForcePeer<FakePin>>,
        forced: Rc<RefCell<Vec<(u32, u64)>>>,
        identity: Rc<std::cell::Cell<Option<ForceReviewIdentity>>>,
    }
    impl Owned for ControlledFake {
        type Process = FakePin;
        fn app(&self) -> u32 { self.base.app() }
        fn members(&self) -> Result<BTreeSet<u32>, ()> { self.base.members() }
        fn birth(&self, pid: u32) -> Result<u64, ()> { self.base.birth(pid) }
        fn pin(&self, pid: u32) -> Result<Self::Process, ()> { self.base.pin(pid) }
        fn terminate(&self, handle: &Self::Process) -> Result<(), ()> { self.base.terminate(handle) }
    }
    impl ForceOwned for ControlledFake {
        fn review_identity(&self) -> Option<ForceReviewIdentity> { self.identity.get() }
        fn force_peer(&self) -> Option<&ForcePeer<FakePin>> { self.original.as_ref() }
        fn force_one(&self, handle: &FakePin) -> Result<(), ()> {
            assert_eq!(self.base.birth(handle.0), Ok(handle.1));
            self.forced.borrow_mut().push((handle.0, handle.1));
            Ok(())
        }
    }
    fn controlled(has_original: bool, unique: bool) -> (Fake, Rc<RefCell<Vec<(u32,u64)>>>, Gate<ControlledFake>) {
        let base = Fake::new(Fault::None);
        if unique { base.0.borrow_mut().members.remove(&42); }
        let forced = Rc::new(RefCell::new(Vec::new()));
        let scope = ControlledFake {
            base: base.clone(),
            original: has_original.then_some(ForcePeer { pid: 31, birth: 480, process: FakePin(31,480,false) }),
            forced: forced.clone(),
            identity: Rc::new(std::cell::Cell::new(Some(ForceReviewIdentity {
                owner: 7, login: 3, wake: 12, window: 55, occupancy: 2,
            }))),
        };
        (base, forced, Gate::game(Some(scope)))
    }
    fn controlled_request(gate: &mut Gate<ControlledFake>) -> Request<ControlledFake> {
        let Action::Run(job) = gate.request(11, Some(11), order()) else { panic!("reviewed request") };
        job
    }
    #[test]
    fn controlled_exit_requires_separate_explicit_one_shot_after_ordinary_send() {
        let (base, forced, mut gate) = controlled(true, true);
        let (sent, candidate) = controlled_request(&mut gate).send_reviewed().unwrap();
        assert!(sent);
        assert_eq!(base.0.borrow().sent, vec![(31,480)]);
        assert!(forced.borrow().is_empty());
        let candidate = candidate.expect("original singleton");
        assert!(candidate.ready());
        assert_eq!(candidate.send(), Ok(true));
        assert_eq!(*forced.borrow(), vec![(31,480)]);
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
    }
    #[test]
    fn controlled_exit_refuses_missing_original_or_remaining_helper() {
        for (original,unique) in [(false,true),(true,false)] {
            let (_, forced, mut gate) = controlled(original, unique);
            let (sent, candidate) = controlled_request(&mut gate).send_reviewed().unwrap();
            assert!(sent && candidate.is_none());
            assert!(forced.borrow().is_empty());
        }
    }
    #[test]
    fn controlled_exit_revokes_on_scope_or_identity_change() {
        for change in 0..4 {
            let (base, forced, mut gate) = controlled(true, true);
            let (_, candidate) = controlled_request(&mut gate).send_reviewed().unwrap();
            let candidate = candidate.unwrap();
            match change {
                0 => { base.0.borrow_mut().members.insert(31,481); }
                1 => { base.0.borrow_mut().members.insert(42,540); }
                2 => { base.0.borrow_mut().members.remove(&31); }
                _ => gate.revoke(),
            }
            assert!(!candidate.ready());
            assert_ne!(candidate.send(), Ok(true));
            assert!(forced.borrow().is_empty());
        }
    }
    #[test]
    fn m24h_second_review_rechecks_original_context_even_when_pid_and_birth_still_match() {
        for change in 0..6 {
            let (_, forced, mut gate) = controlled(true, true);
            let ordinary = controlled_request(&mut gate);
            let current = ordinary.scope.identity.clone();
            let (_, candidate) = ordinary.send_reviewed().unwrap();
            let candidate = candidate.unwrap();
            assert!(candidate.ready() && forced.borrow().is_empty());
            let old = current.get().unwrap();
            current.set(match change {
                0 => Some(ForceReviewIdentity { owner: old.owner + 1, ..old }),
                1 => Some(ForceReviewIdentity { login: old.login + 1, ..old }),
                2 => Some(ForceReviewIdentity { wake: old.wake + 1, ..old }),
                3 => Some(ForceReviewIdentity { window: old.window + 1, ..old }),
                4 => Some(ForceReviewIdentity { occupancy: old.occupancy + 1, ..old }),
                _ => None, // passive disappearance: no replacement lookup
            });
            assert!(!candidate.ready());
            current.set(Some(old)); // switching back cannot re-arm an observed loss
            assert!(!candidate.ready());
            assert_ne!(candidate.send(), Ok(true));
            assert!(forced.borrow().is_empty());
            assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        }
    }

    #[test]
    fn m24h_missing_witness_and_passive_disposal_never_promote_an_ordinary_exit() {
        for witness in 0..3 {
            let (_, forced, mut gate) = controlled(true, true);
            let job = controlled_request(&mut gate);
            match witness {
                0 => job.scope.identity.set(None),
                1 => { let id = job.scope.identity.get().unwrap(); job.scope.identity.set(Some(ForceReviewIdentity { window: 0, ..id })); }
                _ => {}
            }
            let (sent, candidate) = job.send_reviewed().unwrap();
            assert!(sent);
            assert_eq!(candidate.is_some(), witness == 2);
            drop(candidate); // closing passively is never another user action
            assert!(forced.borrow().is_empty());
            assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        }
    }

    #[test]
    fn m46t_reviewed_stop_natural_exit_never_mints_a_force_offer() {
        let (base, forced, mut gate) = controlled(true, true);
        let ordinary = controlled_request(&mut gate);
        // All original pins prove exit before the first close, not a live move.
        base.0.borrow_mut().fault = Fault::AllExited;
        let (sent, offer) = ordinary.send_reviewed().unwrap();
        assert!(!sent && offer.is_none());
        assert!(base.0.borrow().sent.is_empty());
        assert!(forced.borrow().is_empty());
        assert!(matches!(
            gate.request(11, Some(11), order()),
            Action::Ignore
        ));
    }

    #[test]
    fn m46t_delayed_force_confirm_cannot_follow_a_same_title_relaunch() {
        // Exercise both an observed retirement and a late confirm with no
        // intervening readiness poll. All numeric witnesses match on relaunch.
        for observe_retirement in [false, true] {
            let (old, old_forced, mut old_gate) = controlled(true, true);
            let (sent, offer) = controlled_request(&mut old_gate).send_reviewed().unwrap();
            assert!(sent);
            let old_offer = offer.expect("reviewed ordinary stop");
            assert!(old_offer.ready());
            assert!(old_forced.borrow().is_empty());
            drop(old_gate);

            let (new, new_forced, mut new_gate) = controlled(true, true);
            if observe_retirement {
                assert!(!old_offer.ready());
            }
            assert_eq!(old_offer.send(), Ok(false));
            assert_eq!(old.0.borrow().sent, [(31, 480)]);
            assert!(old_forced.borrow().is_empty());
            assert!(new.0.borrow().sent.is_empty());
            assert!(new_forced.borrow().is_empty());

            let (sent, new_offer) = controlled_request(&mut new_gate).send_reviewed().unwrap();
            assert!(sent);
            let new_offer = new_offer.expect("independent new review");
            assert!(new_offer.ready());
            assert!(new_forced.borrow().is_empty());
            assert_eq!(new_offer.send(), Ok(true));
            assert_eq!(*new_forced.borrow(), [(31, 480)]);
        }
    }


    #[test]
    fn m49d_force_click_revalidates_after_wait_without_intermediate_poll() {
        // Model a second-review click delivered before the next actor poll.
        // Keep the original ordinary gate and PID/birth witness throughout.
        for change in ["occupancy", "login", "new-helper", "natural-exit", "none"] {
            let (base, forced, mut gate) = controlled(true, true);
            let ordinary = controlled_request(&mut gate);
            let identity = ordinary.scope.identity.clone();
            let (sent, offer) = ordinary.send_reviewed().unwrap();
            assert!(sent);
            let offer = offer.expect("successful ordinary stop offers a separate review");
            assert!(offer.ready());
            assert_eq!(base.0.borrow().sent, [(31, 480)]);
            assert!(forced.borrow().is_empty());

            // Further ordinary button traffic is ignored while the scoped
            // exit waits; it cannot redispatch or count as confirmation.
            for _ in 0..2 {
                assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
            }
            assert!(gate.current(offer.serial));
            let reviewed = identity.get().unwrap();
            match change {
                "occupancy" => identity.set(Some(ForceReviewIdentity {
                    occupancy: reviewed.occupancy + 1, ..reviewed
                })),
                "login" => identity.set(Some(ForceReviewIdentity {
                    login: reviewed.login + 1, ..reviewed
                })),
                "new-helper" => { base.0.borrow_mut().members.insert(42, 540); }
                "natural-exit" => { base.0.borrow_mut().members.remove(&31); }
                "none" => {}
                _ => unreachable!(),
            }
            assert!(gate.current(offer.serial));
            // No readiness refresh between the change and this decision.
            let outcome = offer.send();
            assert_eq!(base.0.borrow().sent, [(31, 480)]);
            if change == "none" {
                assert_eq!(outcome, Ok(true));
                assert_eq!(*forced.borrow(), [(31, 480)]);
            } else {
                assert_eq!(outcome, Err(()), "{change}");
                assert!(forced.borrow().is_empty(), "{change}");
            }
        }
    }

    #[test]
    fn ordinary_exit_has_no_force_side_effect() {
        let (_, forced, mut gate) = controlled(true, true);
        assert_eq!(controlled_request(&mut gate).send(), Ok(true));
        assert!(forced.borrow().is_empty());
    }

    fn worker(gate: &mut Gate<Fake>) -> Request<Fake> {
        let Action::Run(job) = gate.request(11, Some(11), order()) else {
            panic!("expected authorized request")
        };
        job
    }

    fn ticket(run: &Arc<std::sync::atomic::AtomicBool>) -> crate::LaunchAbortTicket {
        crate::LaunchAbortTicket {
            app: 11, owner: 23, run: Arc::downgrade(run),
            claimed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[test]
    fn w130_pending_abort_requires_original_owner_worker_turn_and_one_user_action() {
        let mut prep = Preparations::default();
        let issued = order();
        prep.begin(11, 7, issued);
        assert!(!prep.accepts_abort(11, 7, issued));
        assert!(!prep.accepts_abort(11, 8, order()));
        assert!(prep.accepts_abort(11, 7, order()));
        let run = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let other = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let t = ticket(&run);
        let now = Instant::now();
        assert!(PendingAbort::arm(&t, 24, 7, &run, now).is_none());
        assert!(PendingAbort::arm(&t, 23, 7, &other, now).is_none());
        let intent = PendingAbort::arm(&t, 23, 7, &run, now).unwrap();
        assert!(PendingAbort::arm(&t.clone(), 23, 7, &run, now).is_none());
        assert!(intent.current(11, 23, 7, Some(&run)));
        assert!(!intent.current(11, 23, 8, Some(&run)));
        assert!(!intent.current(11, 23, 7, Some(&other)));
        assert!(!intent.current(12, 23, 7, Some(&run)));
        assert!(!intent.current(11, 24, 7, Some(&run)));
        assert!(!intent.current(11, 23, 7, None));
        run.store(true, Ordering::Release);
        assert!(PendingAbort::arm(&ticket(&run), 23, 7, &run, now).is_none());
    }

    #[test]
    fn w130_deferred_abort_only_on_fresh_verified_window_and_scoped_gate() {
        let run = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let now = Instant::now();
        let begin = || PendingAbort::arm(&ticket(&run), 23, 7, &run, now).unwrap();
        let f = Fake::new(Fault::None);
        let mut gate = f.start();
        let first = now + Duration::from_secs(92);
        assert!(matches!(Gate::<Fake>::legacy().abort(begin(), Some(11), first, first), Action::Ignore));
        assert!(matches!(Gate::<Fake>::game(None).abort(begin(), Some(11), first, first), Action::Unverified));
        assert!(matches!(gate.abort(begin(), Some(12), first, first), Action::Ignore));
        assert!(matches!(gate.abort(begin(), Some(11), first, first + FIRST_FRAME_LIMIT), Action::Ignore));
        assert!(matches!(gate.abort(begin(), Some(11), now + ABORT_WAIT, now + ABORT_WAIT), Action::Ignore));
        assert!(f.0.borrow().sent.is_empty());
        let Action::Run(job) = gate.abort(begin(), Some(11), first, first) else { panic!("missing stop") };
        assert!(matches!(gate.abort(begin(), Some(11), first, first), Action::Ignore));
        assert_eq!(job.send(), Ok(true));
        assert_eq!(f.0.borrow().sent, [(31, 480), (42, 540)]);
    }

    #[test]
    fn w130_deferred_abort_drops_queued_or_retired_request_without_signalling() {
        let run = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let now = Instant::now();
        let f = Fake::new(Fault::None);
        for expired in [false, true] {
            let mut gate = f.start();
            let intent = PendingAbort::arm(&ticket(&run), 23, 7, &run, now).unwrap();
            let Action::Run(mut job) = gate.abort(intent, Some(11), now, now) else { panic!("missing stop") };
            if expired {
                job.deadline = Some(now);
                assert_eq!(job.send(), Err(()));
            } else {
                gate.revoke();
                assert_eq!(job.send(), Ok(false));
            }
            assert!(f.0.borrow().sent.is_empty());
        }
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
        // A later, correctly scoped intent can still use the original handle.
        // Fake only: no process is observed or signalled by taking a request.
        assert!(matches!(gate.request(11, Some(11), order()), Action::Run(_)));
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
            Fault::LaterReuse,
            Fault::HelperMoved,
            Fault::ChangedAgain,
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
    fn a_proven_exit_after_pinning_does_not_strand_the_remaining_game() {
        let f = Fake::new(Fault::HelperExited);
        let mut gate = f.start();
        assert_eq!(worker(&mut gate).send(), Ok(true));
        assert_eq!(f.0.borrow().sent, [(31, 480)]);
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));

        let f = Fake::new(Fault::AllExited);
        let mut gate = f.start();
        assert_eq!(worker(&mut gate).send(), Ok(false));
        assert!(f.0.borrow().sent.is_empty());
    }

    #[test]
    fn wave5_crash_before_first_close_skips_only_a_proven_exit() {
        for (fault, expected) in [(Fault::ExitBeforeFirstClose, Ok(true)), (Fault::MoveBeforeFirstClose, Err(()))] {
            let f = Fake::new(fault);
            let mut gate = f.start();
            assert_eq!(worker(&mut gate).send(), expected);
            if expected.is_ok() {
                assert_eq!(f.0.borrow().sent, [(42, 540)]);
            } else {
                assert!(f.0.borrow().sent.is_empty());
            }
            assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        }
    }

    #[test]
    fn only_proven_exits_during_close_allow_the_original_pass_to_continue() {
        for fault in [Fault::ExitDuringClose, Fault::MoveDuringClose, Fault::JoinDuringClose] {
            let f = Fake::new(fault);
            f.0.borrow_mut().members.insert(53, 640);
            let mut gate = f.start();
            let result = worker(&mut gate).send();
            if fault == Fault::ExitDuringClose {
                assert_eq!(result, Ok(true));
                assert_eq!(f.0.borrow().sent, [(31, 480), (53, 640)]);
            } else {
                assert_eq!(result, Err(()));
                assert_eq!(f.0.borrow().sent, [(31, 480)]);
            }
            assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
        }
    }

    #[test]
    fn a_proven_exit_does_not_cover_another_live_move_in_the_same_snapshot() {
        let f = Fake::new(Fault::ExitAndMoveDuringClose);
        f.0.borrow_mut().members.extend([(53, 640), (72, 820)]);
        let mut gate = f.start();
        // 31 exits 42, but 72 merely leaves the scope. The remaining 53
        // must not receive a signal before the entire loss is accounted for.
        assert_eq!(worker(&mut gate).send(), Err(()));
        assert_eq!(f.0.borrow().sent, [(31, 480)]);
        assert!(matches!(gate.request(11, Some(11), order()), Action::Ignore));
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
    fn w50_normal_exit_ready_requires_same_live_unconsumed_scoped_target() {
        let legacy = Gate::<Fake>::legacy();
        assert!(!legacy.normal_exit_ready(11, Some(11)));
        let unknown = Gate::<Fake>::game(None);
        assert!(!unknown.normal_exit_ready(11, Some(11)));
        let f = Fake::new(Fault::None);
        let mut gate = f.start();
        assert!(gate.normal_exit_ready(11, Some(11)));
        assert!(!gate.normal_exit_ready(11, None));
        assert!(!gate.normal_exit_ready(42, Some(42)));
        assert!(matches!(gate.request(11, Some(11), order()), Action::Run(_)));
        assert!(!gate.normal_exit_ready(11, Some(11)));
        let revoked = f.start();
        revoked.revoke();
        assert!(!revoked.normal_exit_ready(11, Some(11)));
        assert!(f.0.borrow().sent.is_empty());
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
