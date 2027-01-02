//! Sleep notifications and `logind` delay inhibitor for the dedicated Odin session.
//! Holds a `"sleep"` `"delay"` inhibitor so pre-sleep neutral pad flush and
//! InputPlumber `InterceptMode == 0` confirmation complete cleanly before freeze.
mod input;
pub(crate) mod recovery;
mod state;

use std::time::{Duration, Instant};

/// Debounce window for coalescing rapid back-to-back `PrepareForSleep(true/false)`
/// transitions before firing post-wake audio/network/controller recovery.
#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
pub(crate) const WAKE_DEBOUNCE: Duration = Duration::from_millis(350);

/// Coalesces rapid back-to-back `PrepareForSleep(true/false)` cycles so that
/// input remains invalidated during bounces while post-wake recovery runs once
/// per settled wake.
#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
#[derive(Debug)]
struct WakeDebouncer {
    window: Duration,
    sleeping_emitted: bool,
    pending_resume_at: Option<Instant>,
    coalesced_bounces: usize,
}

// A debounced GUI edge need not correspond to a suppressed logind fd edge.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelayEdge { None, Rearm, DropAlreadyQuiesced }

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
impl Default for WakeDebouncer {
    fn default() -> Self {
        Self::new(WAKE_DEBOUNCE)
    }
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
impl WakeDebouncer {
    fn new(window: Duration) -> Self {
        Self {
            window,
            sleeping_emitted: false,
            pending_resume_at: None,
            coalesced_bounces: 0,
        }
    }

    fn on_action(&mut self, action: Action, now: Instant) -> Option<Action> {
        match action {
            Action::PrepareForSleep => {
                if self.pending_resume_at.take().is_some() {
                    self.coalesced_bounces += 1;
                    if self.sleeping_emitted {
                        return None;
                    }
                    self.sleeping_emitted = true;
                    return Some(Action::PrepareForSleep);
                }
                if self.sleeping_emitted {
                    return None;
                }
                self.sleeping_emitted = true;
                self.coalesced_bounces = 0;
                Some(Action::PrepareForSleep)
            }
            Action::Resume => {
                // Duplicate resume notifications must not push the recovery deadline out.
                self.pending_resume_at.get_or_insert(now + self.window);
                None
            }
            Action::MonitorLost | Action::Reconnected => {
                self.pending_resume_at = None;
                self.sleeping_emitted = false;
                self.coalesced_bounces = 0;
                Some(action)
            }
        }
    }

    /// A clock-only wake uses the same settle deadline as a logind resume.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn observe_clock_offset(
        &mut self,
        offsets: &mut ClockOffsets,
        current: Option<i64>,
        now: Instant,
    ) -> bool {
        let resumed = offsets.observe(current);
        if resumed {
            // A missed false signal after an explicit prepare must also settle.
            // Only poll_settled clears sleeping_emitted and permits acquisition.
            let _ = self.on_action(Action::Resume, now);
        }
        resumed
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn logind_signal(&mut self, preparing: bool, edge: Option<Action>, now: Instant) -> (Option<Action>, DelayEdge) {
        let immediate = edge.and_then(|a| self.on_action(a, now));
        let delay = if edge == Some(Action::Resume) {
            // A duplicate false notification is not another wake acquisition.
            DelayEdge::Rearm
        } else if preparing && immediate.is_none() {
            // The prior prepare already quiesced the GUI. A true/false/true
            // bounce still owns a freshly reacquired fd; do not hold up sleep.
            DelayEdge::DropAlreadyQuiesced
        } else {
            DelayEdge::None
        };
        (immediate, delay)
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.pending_resume_at
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn poll_settled(&mut self, now: Instant) -> Option<Action> {
        let deadline = self.pending_resume_at?;
        if now >= deadline {
            self.pending_resume_at = None;
            self.sleeping_emitted = false;
            Some(Action::Resume)
        } else {
            None
        }
    }

    #[cfg(test)]
    fn coalesced_bounces(&self) -> usize {
        self.coalesced_bounces
    }
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(unused_imports))]
pub(crate) use input::{Input, InputStamp};
pub(crate) use state::Action;

/// One edge observed by the GUI from [`Monitor::take_transition`].
#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Transition {
    pub action: Action,
    /// `true` when `PrepareForSleep(true)` and `PrepareForSleep(false)` both
    /// arrived before the GUI thread polled, so recovery must fall back to the
    /// last awake snapshot rather than assuming no sleep happened.
    pub overtook_prepare: bool,
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
#[derive(Default, Debug)]
struct TransitionTracker {
    last_sleep_seq: u64,
}

#[cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]
impl TransitionTracker {
    fn observe(&mut self, changed: bool, stamp: InputStamp) -> Option<Transition> {
        let action = changed.then_some(stamp.action).flatten()?;
        let seq = stamp.sleep_seq();
        let overtook_prepare = action == Action::Resume && seq != self.last_sleep_seq;
        self.last_sleep_seq = seq;
        Some(Transition {
            action,
            overtook_prepare,
        })
    }
}

/// Minimum `CLOCK_BOOTTIME - CLOCK_MONOTONIC` jump (ms) treated as an unannounced
/// suspend/resume cycle when `PrepareForSleep` was not emitted (e.g. `fake-suspend`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const CLOCK_JUMP_THRESHOLD_MS: i64 = 1_500;

/// Returns `true` when `CLOCK_BOOTTIME - CLOCK_MONOTONIC` jumped forward by at least
/// `CLOCK_JUMP_THRESHOLD_MS`, indicating the kernel suspended without a `PrepareForSleep` edge.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn detect_suspend_clock_jump(prev_offset_ms: Option<i64>, current_offset_ms: Option<i64>) -> bool {
    match (prev_offset_ms, current_offset_ms) {
        (Some(prev), Some(curr)) => curr.saturating_sub(prev) >= CLOCK_JUMP_THRESHOLD_MS,
        _ => false,
    }
}

// The kernel reads should be nearly adjacent. A 5 ms bracket bounds the
// midpoint error well below the 1.5 s suspend threshold without retrying a
// sample that crossed an awake scheduling gap.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const MAX_CLOCK_SAMPLE_SPAN_NS: i128 = 5_000_000;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const CLOCK_NS_PER_MS: i128 = 1_000_000;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeClock {
    Monotonic,
    Boottime,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn bracketed_clock_offset_ms(mut read_ns: impl FnMut(WakeClock) -> Option<i128>) -> Option<i64> {
    let before = read_ns(WakeClock::Monotonic)?;
    let boot = read_ns(WakeClock::Boottime)?;
    let after = read_ns(WakeClock::Monotonic)?;
    let span = after.checked_sub(before)?;
    if !(0..=MAX_CLOCK_SAMPLE_SPAN_NS).contains(&span) {
        return None;
    }
    let mono_midpoint = before.checked_add(span / 2)?;
    i64::try_from(boot.checked_sub(mono_midpoint)? / CLOCK_NS_PER_MS).ok()
}

/// Only qualified samples replace the fallback baseline.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
struct ClockOffsets {
    last_ms: Option<i64>,
    rebase_after_reported_wake: bool,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ClockOffsets {
    fn remember_valid(&mut self, sample: Option<i64>) {
        if let Some(offset) = sample {
            self.last_ms = Some(offset);
            self.rebase_after_reported_wake = false;
        }
    }

    fn after_reported_wake(&mut self, sample: Option<i64>) {
        // A logind resume/reconnect already covers this gap. On an invalid
        // bracket keep the old baseline, but seed from the next valid sample
        // without replaying the independently reported wake.
        self.rebase_after_reported_wake = true;
        self.remember_valid(sample);
    }

    fn observe(&mut self, sample: Option<i64>) -> bool {
        let resumed = !self.rebase_after_reported_wake
            && detect_suspend_clock_jump(self.last_ms, sample);
        self.remember_valid(sample);
        resumed
    }
}

/// A receipt is derived from an acquired logind FD, never from the requested policy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum KeepAliveReceipt {
    #[default]
    Inactive,
    RequestedScope,
    IdleOnlyFallback,
    Unavailable,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl KeepAliveReceipt {
    fn from_logind(active: bool, requested: crate::bigpicture::system::display_ergonomics::KeepAliveWhat,
        acquired: Option<crate::bigpicture::system::display_ergonomics::KeepAliveWhat>) -> Self {
        use crate::bigpicture::system::display_ergonomics::KeepAliveWhat::*;
        match (active, requested, acquired) {
            (false, _, _) => Self::Inactive,
            (true, _, None) => Self::Unavailable,
            (true, IdleAndSleep, Some(Idle)) => Self::IdleOnlyFallback,
            (true, _, Some(_)) => Self::RequestedScope,
        }
    }
}

/// Dynamic keep-alive inhibitor request sent from the GUI policy engine to
/// [`Monitor::set_keepalive`].
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeepAliveRequest {
    /// Actual download work only. A queued entry, paused transfer, or explicit sleep is false.
    pub active_download: bool,
    pub active: bool,
    pub what: crate::bigpicture::system::display_ergonomics::KeepAliveWhat,
    pub reason: String,
}

/// Reconcile current policy even when a previous tick already marked it seen.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
async fn reconcile_keepalive<F: std::future::Future<Output = KeepAliveReceipt>>(
    debouncer: &WakeDebouncer,
    request: &mut tokio::sync::watch::Receiver<KeepAliveRequest>,
    receipt: &tokio::sync::watch::Sender<KeepAliveReceipt>,
    apply: impl FnOnce(KeepAliveRequest) -> F,
) {
    let req = request.borrow_and_update().clone(); // no watch guard across await
    if req.active && debouncer.sleeping_emitted {
        return; // remember demand, but never acquire or report success during sleep
    }
    receipt.send_replace(apply(req).await);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::{Monitor, start};
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::{start_test, start_test_with_inhibitor};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod live {
    use super::{
        Action, ClockOffsets, DelayEdge, Input, InputStamp, KeepAliveReceipt, KeepAliveRequest,
        Transition, TransitionTracker, WakeClock, WakeDebouncer, bracketed_clock_offset_ms,
        state::State,
    };
    use crate::bigpicture::system::display_ergonomics::KeepAliveWhat;
    use futures_util::StreamExt;
    use std::{env, time::Duration};
    use tokio::{
        runtime::Handle,
        sync::watch,
        task::JoinHandle,
        time::{Instant, sleep, timeout},
    };
    use zbus::{
        Connection, Message, MessageStream, connection::Builder, message::Type,
        names::OwnedUniqueName,
    };

    const BUS: &str = "org.freedesktop.DBus";
    const BUS_PATH: &str = "/org/freedesktop/DBus";
    const LOGIN: &str = "org.freedesktop.login1";
    const LOGIN_PATH: &str = "/org/freedesktop/login1";
    const MANAGER: &str = "org.freedesktop.login1.Manager";
    const OWNER_MATCH: &str = "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.login1'";
    const SETUP_LIMIT: Duration = Duration::from_secs(4);
    const MAX_RETRY: Duration = Duration::from_secs(30);
    const PRE_SLEEP_QUIESCE_LIMIT: Duration = Duration::from_millis(450);
    const CLOCK_JUMP_POLL_INTERVAL: Duration = Duration::from_secs(2);

    fn clock_suspend_offset_ms() -> Option<i64> {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        const CLOCK_MONOTONIC: i32 = 1;
        const CLOCK_BOOTTIME: i32 = 7;
        unsafe extern "C" {
            fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        }
        bracketed_clock_offset_ms(|clock| {
            let clock_id = match clock {
                WakeClock::Monotonic => CLOCK_MONOTONIC,
                WakeClock::Boottime => CLOCK_BOOTTIME,
            };
            let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: ts is a valid stack Timespec on aarch64-linux.
            let rc = unsafe { clock_gettime(clock_id, &raw mut ts) };
            if rc != 0 || ts.tv_sec < 0 || !(0..1_000_000_000).contains(&ts.tv_nsec) {
                return None;
            }
            Some(i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec))
        })
    }

    /// Keep this handle with the GUI. Dropping it cancels setup, idle reads or
    /// delayed retries. The dedicated bus socket owns both match rules.
    pub(crate) struct Monitor {
        task: JoinHandle<()>,
        download_task: Option<JoinHandle<()>>,
        pending: watch::Receiver<InputStamp>,
        quiesce_tx: watch::Sender<u64>,
        keepalive_tx: watch::Sender<KeepAliveRequest>,
        keepalive_receipt: watch::Receiver<KeepAliveReceipt>,
        tracker: TransitionTracker,
    }

    impl Monitor {
        /// A stalled GUI only needs the latest action. Every action clears input,
        /// including a wake that overtook the corresponding prepare notification.
        pub(crate) fn take_transition(&mut self) -> Option<Transition> {
            let (changed, stamp) = {
                let current = self.pending.borrow_and_update();
                (current.has_changed(), *current)
            };
            self.tracker.observe(changed, stamp)
        }

        #[cfg(test)]
        pub(crate) fn take_action(&mut self) -> Option<Action> {
            self.take_transition().map(|t| t.action)
        }

        /// Share with readers before queuing any input. Consuming an action in
        /// the GUI does not make a stale input stamp valid again.
        pub(crate) fn input(&self) -> Input {
            Input(self.pending.clone())
        }

        pub(crate) fn preparing(&self) -> bool {
            self.pending.borrow().blocks_input()
        }

        /// True only for the positively observed clock-only wait, not for
        /// normal sleep preparation, a disconnected monitor, or settled wake.
        pub(crate) fn clock_settling(&self) -> bool {
            self.pending.borrow().clock_settling()
        }

        pub(crate) fn has_pending(&self) -> bool {
            self.pending.has_changed().unwrap_or(false)
        }

        /// Signal that pre-sleep neutral pad flush and InputPlumber `PAUSE`
        /// confirmation have finished so the `logind` sleep delay inhibitor fd
        /// can be released immediately.
        pub(crate) fn complete_pre_sleep_quiesce(&self) {
            self.quiesce_tx.send_modify(|seq| *seq = seq.wrapping_add(1));
        }

        /// Update the dynamically managed keep-alive block inhibitor (`idle:sleep`
        /// or `idle`, plus best-effort `org.freedesktop.PowerManagement.Inhibit`
        /// for Plasma/KWin sessions).
        pub(crate) fn set_keepalive(&self, request: KeepAliveRequest) {
            self.keepalive_tx.send_if_modified(|current| {
                if *current == request {
                    false
                } else {
                    *current = request;
                    true
                }
            });
        }

        /// Last sampled result of the system-bus request, local to this monitor.
        pub(crate) fn keepalive_receipt(&self) -> KeepAliveReceipt {
            *self.keepalive_receipt.borrow()
        }

        /// Return a cheap thread-safe handle that releases Aurora's keep-alive
        /// inhibitor immediately before an explicit user-initiated Sleep action.
        pub(crate) fn keepalive_release_handle(&self) -> watch::Sender<KeepAliveRequest> {
            self.keepalive_tx.clone()
        }

        /// For owners that must await completion before replacing a monitor.
        #[cfg(test)]
        pub(crate) async fn shutdown(mut self) {
            if let Some(task) = self.download_task.take() {
                task.abort();
                let _ = task.await;
            }
            self.task.abort();
            let _ = (&mut self.task).await;
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            if let Some(task) = &self.download_task { task.abort(); }
            self.task.abort();
        }
    }

    /// Start once after native viewport verification. The callback runs on the
    /// runtime, once per edge. Invalidate input there and wake the GUI without
    /// blocking, even if a game obscures the root window.
    pub(crate) fn start(
        handle: &Handle,
        notify: impl FnMut(Action) + Send + 'static,
    ) -> Option<Monitor> {
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty())
            || env::var_os("AURORA_WAYLAND_PROBE").is_some()
            || env::var_os("AURORA_ISOLATED_PROBE").is_some()
            || env::var_os("AURORA_MENU_PROBE").is_some()
            || env::args_os().any(|arg| arg == "--demo")
        {
            return None;
        }

        Some(spawn(handle, Endpoint::System, notify))
    }

    enum Endpoint {
        System,
        #[cfg(test)]
        Private {
            address: String,
            expected_uid: u32,
            use_inhibitor: bool,
        },
    }

    #[cfg(test)]
    pub(crate) fn start_test(
        handle: &Handle,
        address: &str,
        expected_uid: u32,
        notify: impl FnMut(Action) + Send + 'static,
    ) -> Monitor {
        start_test_inner(handle, address, expected_uid, false, notify)
    }

    #[cfg(test)]
    pub(crate) fn start_test_with_inhibitor(
        handle: &Handle,
        address: &str,
        expected_uid: u32,
        notify: impl FnMut(Action) + Send + 'static,
    ) -> Monitor {
        start_test_inner(handle, address, expected_uid, true, notify)
    }

    #[cfg(test)]
    fn start_test_inner(
        handle: &Handle,
        address: &str,
        expected_uid: u32,
        use_inhibitor: bool,
        notify: impl FnMut(Action) + Send + 'static,
    ) -> Monitor {
        let valid_tcp = address
            .strip_prefix("tcp:host=127.0.0.1,port=")
            .and_then(|s| s.strip_suffix(",family=ipv4"))
            .and_then(|s| s.parse::<std::num::NonZeroU16>().ok())
            .is_some();
        let valid_unix = use_inhibitor
            && address
                .strip_prefix("unix:path=")
                .is_some_and(|p| !p.is_empty() && !p.contains(','));
        assert!(valid_tcp || valid_unix, "unexpected private test bus address: {address}");
        spawn(
            handle,
            Endpoint::Private {
                address: address.into(),
                expected_uid,
                use_inhibitor,
            },
            notify,
        )
    }

    fn spawn(
        handle: &Handle,
        endpoint: Endpoint,
        mut notify: impl FnMut(Action) + Send + 'static,
    ) -> Monitor {
        let (tx, pending) = watch::channel(InputStamp::default());
        let (quiesce_tx, mut quiesce_rx) = watch::channel(0u64);
        let (keepalive_tx, mut keepalive_rx) = watch::channel(KeepAliveRequest::default());
        let (receipt_tx, keepalive_receipt) = watch::channel(KeepAliveReceipt::Unavailable);
        let check_clock_jump = matches!(endpoint, Endpoint::System);
        // Separate task: slow logind/KDE requests must not delay releasing an Armada FD.
        // Private bus tests must never access the actual session bus.
        let download_task = check_clock_jump.then(|| handle.spawn(download_lease_loop(
            keepalive_rx.clone(), pending.clone(), crate::bigpicture::system::armada_power::acquire_download_mode,
            Duration::from_secs(15),
        )));
        let task = handle.spawn(async move {
            let mut state = State::default();
            let mut debouncer = WakeDebouncer::default();
            let mut retry = Duration::from_secs(1);
            let mut warned = false;
            let mut clock_offsets = ClockOffsets::default();
            if check_clock_jump {
                clock_offsets.remember_valid(clock_suspend_offset_ms());
            }
            let mut emit = |action| {
                tx.send_modify(|stamp| stamp.invalidate(action));
                notify(action);
            };
            loop {
                if let Ok(Ok(mut session)) = timeout(SETUP_LIMIT, Session::open(&endpoint)).await {
                    let since = Instant::now();
                    // A full sleep/wake pair may have been queued during setup.
                    if let Some(action) = state.snapshot(session.saw_prepare || session.preparing) {
                        // Reconnected already schedules a recovery after the observation gap.
                        // Consume its clock offset so the next poll cannot replay the same gap.
                        if action == Action::Reconnected && check_clock_jump {
                            clock_offsets.after_reported_wake(clock_suspend_offset_ms());
                        }
                        if let Some(immediate) = debouncer.on_action(action, std::time::Instant::now()) {
                            if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                let _ = quiesce_rx.borrow_and_update();
                            }
                            emit(immediate);
                            if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                let _ = timeout(PRE_SLEEP_QUIESCE_LIMIT, quiesce_rx.changed()).await;
                                session.release_inhibitor();
                            }
                        }
                    }
                    if let Some(action) = state.signal(session.preparing) {
                        if let Some(immediate) = debouncer.on_action(action, std::time::Instant::now()) {
                            if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                let _ = quiesce_rx.borrow_and_update();
                            }
                            emit(immediate);
                            if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                let _ = timeout(PRE_SLEEP_QUIESCE_LIMIT, quiesce_rx.changed()).await;
                                session.release_inhibitor();
                            }
                        }
                    }
                    if !session.preparing {
                        session.reacquire_inhibitor().await;
                        super::reconcile_keepalive(&debouncer, &mut keepalive_rx, &receipt_tx,
                            |req| session.apply_keepalive_request(req)).await;
                    } else if check_clock_jump {
                        clock_offsets.remember_valid(clock_suspend_offset_ms());
                    }
                    enum LoopTick {
                        Signal(Result<bool>),
                        Debounce,
                        ClockCheck,
                        KeepAliveChanged,
                    }
                    loop {
                        let tick = match debouncer.remaining(std::time::Instant::now()) {
                            Some(wait) => tokio::select! {
                                biased;
                                res = session.next() => LoopTick::Signal(res),
                                Ok(()) = keepalive_rx.changed() => LoopTick::KeepAliveChanged,
                                _ = sleep(wait) => LoopTick::Debounce,
                            },
                            None if check_clock_jump => tokio::select! {
                                biased;
                                res = session.next() => LoopTick::Signal(res),
                                Ok(()) = keepalive_rx.changed() => LoopTick::KeepAliveChanged,
                                _ = sleep(CLOCK_JUMP_POLL_INTERVAL) => LoopTick::ClockCheck,
                            },
                            None => tokio::select! {
                                biased;
                                res = session.next() => LoopTick::Signal(res),
                                Ok(()) = keepalive_rx.changed() => LoopTick::KeepAliveChanged,
                            },
                        };
                        match tick {
                            LoopTick::KeepAliveChanged => {
                                super::reconcile_keepalive(&debouncer, &mut keepalive_rx, &receipt_tx,
                                    |req| session.apply_keepalive_request(req)).await;
                            }
                            LoopTick::Signal(Ok(preparing)) => {
                                let edge = state.signal(preparing);
                                if edge == Some(Action::PrepareForSleep) && check_clock_jump {
                                    // Do not attribute an older clock-only sleep to this prepare.
                                    clock_offsets.remember_valid(clock_suspend_offset_ms());
                                }
                                let (immediate, delay) = debouncer.logind_signal(
                                    preparing, edge, std::time::Instant::now(),
                                );
                                match delay {
                                    DelayEdge::Rearm => {
                                        session.reacquire_inhibitor().await;
                                        if check_clock_jump {
                                            clock_offsets.after_reported_wake(clock_suspend_offset_ms());
                                        }
                                    }
                                    DelayEdge::DropAlreadyQuiesced => session.release_inhibitor(),
                                    DelayEdge::None => {}
                                }
                                if let Some(immediate) = immediate {
                                    if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                        let _ = quiesce_rx.borrow_and_update();
                                    }
                                    emit(immediate);
                                    if immediate == Action::PrepareForSleep && session.inhibitor.is_some() {
                                        let _ = timeout(PRE_SLEEP_QUIESCE_LIMIT, quiesce_rx.changed()).await;
                                        session.release_inhibitor();
                                    }
                                }
                            }
                            LoopTick::Signal(Err(_)) => break,
                            LoopTick::Debounce => {
                                if let Some(settled) = debouncer.poll_settled(std::time::Instant::now()) {
                                    // The next cycle's delay fd is independent of restoring this one.
                                    emit(settled);
                                    session.reacquire_inhibitor().await;
                                    // Both logind false and clock-only wakes reach this edge.
                                    // The GUI need not change policy a second time.
                                    super::reconcile_keepalive(&debouncer, &mut keepalive_rx, &receipt_tx,
                                        |req| session.apply_keepalive_request(req)).await;
                                }
                            }
                            LoopTick::ClockCheck => {
                                if debouncer.observe_clock_offset(
                                    &mut clock_offsets, clock_suspend_offset_ms(), std::time::Instant::now(),
                                ) {
                                    // Close the input gate now, not at the later GUI
                                    // recovery edge. A clock-only observation has no
                                    // prepare action to retire queued A/Back/repeats.
                                    // Existing raw input hook and pad readers use
                                    // this same watch stamp. No fake prepare/resume,
                                    // extra wake notification or output operation.
                                    tx.send_if_modified(InputStamp::begin_clock_settle);
                                    // Close a missing false edge so the next true edge is not lost.
                                    let _ = state.signal(false);
                                }
                            }
                        }
                    }
                    if since.elapsed() >= MAX_RETRY {
                        retry = Duration::from_secs(1);
                        warned = false;
                    }
                }
                receipt_tx.send_replace(KeepAliveReceipt::Unavailable);
                if let Some(action) = state.disconnected() {
                    if let Some(immediate) = debouncer.on_action(action, std::time::Instant::now()) {
                        emit(immediate);
                    }
                }
                if !warned {
                    eprintln!("aurora-resume: logind sleep notifications unavailable, retrying");
                    warned = true;
                }
                sleep(retry).await;
                retry = (retry * 2).min(MAX_RETRY);
            }
        });
        Monitor {
            task,
            download_task,
            pending,
            quiesce_tx,
            keepalive_tx,
            keepalive_receipt,
            tracker: TransitionTracker::default(),
        }
    }

    async fn download_lease_loop<T, F, Fut>(
        mut request: watch::Receiver<KeepAliveRequest>, mut power: watch::Receiver<InputStamp>,
        mut acquire: F, retry: Duration,
    ) where F: FnMut() -> Fut, Fut: std::future::Future<Output = Option<T>> {
        let mut held: Option<T> = None;
        let mut next_try = Instant::now();
        loop {
            let active = request.borrow_and_update().active_download;
            let sleeping = matches!(power.borrow_and_update().action, Some(Action::PrepareForSleep | Action::MonitorLost));
            if !active || sleeping {
                drop(held.take());
                next_try = Instant::now();
            } else if held.is_none() {
                // Either falling edge cancels even an in-flight or delayed acquisition.
                tokio::select! {
                    biased;
                    change = request.changed() => { if change.is_err() { return; } },
                    change = power.changed() => { if change.is_err() { return; } },
                    fd = async {
                        tokio::time::sleep_until(next_try).await;
                        acquire().await
                    } => {
                        held = fd;
                        next_try = Instant::now() + retry;
                    }
                }
                continue;
            }
            tokio::select! {
                change = request.changed() => if change.is_err() { return; },
                change = power.changed() => if change.is_err() { return; },
            }
        }
    }

    #[cfg(test)]
    #[tokio::test]
    async fn download_lease_edges_own_exactly_one_mock_handle() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering::SeqCst}};
        struct MockFd(Arc<AtomicUsize>);
        impl Drop for MockFd { fn drop(&mut self) { self.0.fetch_add(1, SeqCst); } }
        async fn until(c: &AtomicUsize, n: usize) {
            timeout(Duration::from_secs(2), async { while c.load(SeqCst) != n { tokio::task::yield_now().await; } }).await.unwrap();
        }
        let (tx, rx) = watch::channel(KeepAliveRequest::default());
        let (ptx, prx) = watch::channel(InputStamp::default());
        let starts = Arc::new(AtomicUsize::new(0));
        let ends = Arc::new(AtomicUsize::new(0));
        let (a, b) = (starts.clone(), ends.clone());
        let worker = tokio::spawn(download_lease_loop(rx, prx, move || {
            a.fetch_add(1, SeqCst); std::future::ready(Some(MockFd(b.clone())))
        }, Duration::from_millis(1)));
        tx.send_modify(|r| r.active_download = true); until(&starts, 1).await;
        tx.send_modify(|r| r.active = true); // unrelated logind update: keep current FD.
        tx.send_modify(|r| r.active_download = false); until(&ends, 1).await;
        tx.send_modify(|r| r.active_download = true); until(&starts, 2).await;
        ptx.send_modify(|s| s.invalidate(Action::PrepareForSleep)); until(&ends, 2).await;
        ptx.send_modify(|s| s.invalidate(Action::Resume)); until(&starts, 3).await;
        drop(tx);
        worker.await.unwrap();
        assert_eq!(ends.load(SeqCst), 3);
    }

    #[cfg(test)]
    #[tokio::test]
    async fn stopping_during_acquisition_cancels_and_never_installs_a_late_lease() {
        use std::sync::{Arc,atomic::{AtomicUsize,Ordering::SeqCst}};
        struct InFlight(Arc<AtomicUsize>);
        impl Drop for InFlight { fn drop(&mut self) { self.0.fetch_add(1,SeqCst); } }
        let (tx,rx)=watch::channel(KeepAliveRequest::default());
        let (_ptx,prx)=watch::channel(InputStamp::default());
        let (began,mut started)=tokio::sync::mpsc::unbounded_channel();
        let ended=Arc::new(AtomicUsize::new(0));
        let counter=ended.clone();
        let worker=tokio::spawn(download_lease_loop(rx,prx,move || {
            let signal=began.clone(); let cancelled=InFlight(counter.clone());
            async move {
                let _guard=cancelled; let _=signal.send(());
                std::future::pending::<Option<()>>().await
            }
        },Duration::from_secs(1)));
        tx.send_modify(|r|r.active_download=true);
        timeout(Duration::from_secs(2),started.recv()).await.unwrap().unwrap();
        tx.send_modify(|r|r.active_download=false);
        timeout(Duration::from_secs(2),async {while ended.load(SeqCst)==0 {tokio::task::yield_now().await;}}).await.unwrap();
        drop(tx); worker.await.unwrap();
        assert_eq!(ended.load(SeqCst),1);
    }

    const INHIBIT_LIMIT: Duration = Duration::from_millis(500);
    const KDE_INHIBIT_SERVICE: &str = "org.freedesktop.PowerManagement.Inhibit";
    const KDE_INHIBIT_PATH: &str = "/org/freedesktop/PowerManagement/Inhibit";

    struct Session {
        conn: Connection,
        stream: MessageStream,
        owner: OwnedUniqueName,
        preparing: bool,
        saw_prepare: bool,
        use_inhibitor: bool,
        allow_session_power_inhibit: bool,
        inhibitor: Option<zbus::zvariant::OwnedFd>,
        keepalive_inhibitor: Option<(zbus::zvariant::OwnedFd, KeepAliveWhat)>,
        keepalive_applied: Option<KeepAliveRequest>,
        kde_inhibit: Option<(Connection, u32)>,
    }

    fn is_polkit_access_denied(err: &zbus::Error) -> bool {
        if let zbus::Error::MethodError(name, detail, _) = err {
            let n = name.as_str().to_ascii_lowercase();
            let d = detail.as_deref().unwrap_or_default().to_ascii_lowercase();
            return n.contains("accessdenied")
                || n.contains("authfailed")
                || n.contains("notauthorized")
                || n.contains("interactiveauthorizationrequired")
                || d.contains("not authorized")
                || d.contains("access denied");
        }
        false
    }

    async fn call_logind_inhibit(
        conn: &Connection,
        owner: &str,
        what: &str,
        why: &str,
        mode: &str,
    ) -> std::result::Result<zbus::zvariant::OwnedFd, Option<zbus::Error>> {
        let reply = match timeout(
            INHIBIT_LIMIT,
            conn.call_method(
                Some(owner),
                LOGIN_PATH,
                Some(MANAGER),
                "Inhibit",
                &(what, "Aurora", why, mode),
            ),
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(err)) => return Err(Some(err)),
            Err(_) => return Err(None),
        };
        if reply.header().sender().map(|s| s.as_str()) != Some(owner) {
            return Err(None);
        }
        reply
            .body()
            .deserialize::<zbus::zvariant::OwnedFd>()
            .map_err(|e| Some(e.into()))
    }

    async fn acquire_delay_inhibitor(
        conn: &Connection,
        owner: &str,
    ) -> Option<zbus::zvariant::OwnedFd> {
        call_logind_inhibit(
            conn,
            owner,
            "sleep",
            "Release controller intercept and quiesce input",
            "delay",
        )
        .await
        .ok()
    }

    async fn acquire_keepalive_inhibitor(
        conn: &Connection,
        owner: &str,
        what: KeepAliveWhat,
        why: &str,
    ) -> Option<(zbus::zvariant::OwnedFd, KeepAliveWhat)> {
        let why = if why.trim().is_empty() {
            "Aurora power keep-alive"
        } else {
            why
        };
        match call_logind_inhibit(conn, owner, what.as_logind_what(), why, "block").await {
            Ok(fd) => Some((fd, what)),
            Err(Some(err))
                if what == KeepAliveWhat::IdleAndSleep && is_polkit_access_denied(&err) =>
            {
                // Odin 3 Polkit allows `inhibit-block-idle` unconditionally even outside
                // an active seat; gracefully fall back from `idle:sleep` to `idle`.
                tracing::warn!(
                    "aurora-resume: logind Inhibit(idle:sleep, block) denied by Polkit; falling back to idle"
                );
                call_logind_inhibit(conn, owner, KeepAliveWhat::Idle.as_logind_what(), why, "block")
                    .await
                    .ok().map(|fd| (fd, KeepAliveWhat::Idle))
            }
            Err(_) => None,
        }
    }

    async fn acquire_kde_session_inhibit(why: &str) -> Option<(Connection, u32)> {
        let addr = env::var("DBUS_SESSION_BUS_ADDRESS").ok()?;
        if addr.trim().is_empty() {
            return None;
        }
        let builder = Builder::address(addr.as_str())
            .ok()?
            .auth_mechanism(zbus::AuthMechanism::External);
        let conn = timeout(INHIBIT_LIMIT, builder.build()).await.ok()?.ok()?;
        let reply = timeout(
            INHIBIT_LIMIT,
            conn.call_method(
                Some(KDE_INHIBIT_SERVICE),
                KDE_INHIBIT_PATH,
                Some(KDE_INHIBIT_SERVICE),
                "Inhibit",
                &("Aurora", why),
            ),
        )
        .await
        .ok()?
        .ok()?;
        let cookie = reply.body().deserialize::<u32>().ok()?;
        Some((conn, cookie))
    }

    async fn release_kde_session_inhibit(handle: (Connection, u32)) {
        let (conn, cookie) = handle;
        let _ = timeout(
            INHIBIT_LIMIT,
            conn.call_method(
                Some(KDE_INHIBIT_SERVICE),
                KDE_INHIBIT_PATH,
                Some(KDE_INHIBIT_SERVICE),
                "UnInhibit",
                &(cookie,),
            ),
        )
        .await;
    }

    type Result<T> = zbus::Result<T>;

    fn unavailable() -> zbus::Error {
        zbus::Error::Failure("unverified or disconnected sleep event source".into())
    }

    /// All bus methods used here take one string. Verify replies as well as signals.
    async fn bus_call(conn: &Connection, method: &str, arg: &str) -> Result<Message> {
        let reply = conn
            .call_method(Some(BUS), BUS_PATH, Some(BUS), method, &arg)
            .await?;
        if reply.header().sender().map(|s| s.as_str()) != Some(BUS) {
            return Err(unavailable());
        }
        Ok(reply)
    }

    impl Session {
        async fn open(endpoint: &Endpoint) -> Result<Self> {
            // Do not trust an inherited DBUS_SYSTEM_BUS_ADDRESS or auto-activate
            // a missing service. Only ever query the already verified unique name.
            let (builder, expected_uid, use_inhibitor, allow_session_power_inhibit) = match endpoint {
                Endpoint::System => (
                    Builder::address("unix:path=/run/dbus/system_bus_socket")?
                        .auth_mechanism(zbus::AuthMechanism::External),
                    0,
                    true,
                    true,
                ),
                #[cfg(test)]
                Endpoint::Private {
                    address,
                    expected_uid,
                    use_inhibitor,
                } => (
                    Builder::address(address.as_str())?
                        .auth_mechanism(zbus::AuthMechanism::Anonymous),
                    *expected_uid,
                    *use_inhibitor,
                    false,
                ),
            };
            let conn = builder.build().await?;
            // One FIFO for both match rules and the snapshot reply. Independent
            // streams could accept an old owner's queued wake after name loss.
            let stream = MessageStream::from(&conn);
            bus_call(&conn, "AddMatch", OWNER_MATCH).await?;
            let owner: OwnedUniqueName = bus_call(&conn, "GetNameOwner", LOGIN)
                .await?
                .body()
                .deserialize()?;
            if !owner.as_str().starts_with(':') {
                return Err(unavailable());
            }
            let uid: u32 = bus_call(&conn, "GetConnectionUnixUser", &owner)
                .await?
                .body()
                .deserialize()?;
            if uid != expected_uid {
                return Err(unavailable());
            }
            let pid: u32 = bus_call(&conn, "GetConnectionUnixProcessID", &owner)
                .await?
                .body()
                .deserialize()?;
            if pid == 0 || pid > i32::MAX as u32 {
                return Err(unavailable());
            }
            let rule = format!(
                "type='signal',sender='{owner}',path='{LOGIN_PATH}',interface='{MANAGER}',member='PrepareForSleep'"
            );
            let subscribed = bus_call(&conn, "AddMatch", &rule).await?;
            let reply = conn
                .call_method(
                    Some(owner.as_str()),
                    LOGIN_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &(MANAGER, "PreparingForSleep"),
                )
                .await?;
            if reply.header().sender().map(|s| s.as_str()) != Some(owner.as_str()) {
                return Err(unavailable());
            }
            let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
            let preparing = bool::try_from(value).map_err(|_| unavailable())?;
            let inhibitor = if use_inhibitor && !preparing {
                acquire_delay_inhibitor(&conn, owner.as_str()).await
            } else {
                None
            };
            let mut session = Self {
                conn,
                stream,
                owner,
                preparing,
                saw_prepare: false,
                use_inhibitor,
                allow_session_power_inhibit,
                inhibitor,
                keepalive_inhibitor: None,
                keepalive_applied: None,
                kde_inhibit: None,
            };
            loop {
                let msg = session.read().await?;
                if msg.recv_position() == reply.recv_position() {
                    return Ok(session);
                }
                // Discard stale states at the snapshot boundary, but retain a
                // prepare edge so an already completed cycle still clears input.
                if session.decode(&msg)? == Some(true)
                    && msg.recv_position() > subscribed.recv_position()
                {
                    session.saw_prepare = true;
                }
            }
        }

        fn release_inhibitor(&mut self) {
            self.inhibitor = None;
        }

        async fn reacquire_inhibitor(&mut self) {
            if self.use_inhibitor && self.inhibitor.is_none() {
                self.inhibitor = acquire_delay_inhibitor(&self.conn, self.owner.as_str()).await;
            }
        }

        async fn release_keepalive(&mut self) {
            self.keepalive_inhibitor = None;
            self.keepalive_applied = None;
            if let Some(kde) = self.kde_inhibit.take() {
                release_kde_session_inhibit(kde).await;
            }
        }

        async fn apply_keepalive_request(&mut self, req: KeepAliveRequest) -> KeepAliveReceipt {
            self.sync_keepalive(&req).await;
            KeepAliveReceipt::from_logind(req.active, req.what,
                self.keepalive_inhibitor.as_ref().map(|(_, scope)| *scope))
        }

        async fn sync_keepalive(&mut self, req: &KeepAliveRequest) {
            if !self.use_inhibitor {
                return;
            }
            if !req.active {
                if self.keepalive_inhibitor.is_some()
                    || self.kde_inhibit.is_some()
                    || self.keepalive_applied.is_some()
                {
                    self.release_keepalive().await;
                }
                return;
            }
            if self.keepalive_inhibitor.is_some() && self.keepalive_applied.as_ref().is_some_and(|old| {
                old.active == req.active && old.what == req.what && old.reason == req.reason
            }) {
                return;
            }
            let new_fd =
                acquire_keepalive_inhibitor(&self.conn, self.owner.as_str(), req.what, &req.reason)
                    .await;
            // Drop old handle only after acquiring replacement so there is no unguarded gap.
            self.keepalive_inhibitor = new_fd;
            if self.allow_session_power_inhibit {
                let prev_kde = self.kde_inhibit.take();
                let why = if req.reason.trim().is_empty() {
                    "Aurora power keep-alive"
                } else {
                    req.reason.as_str()
                };
                self.kde_inhibit = acquire_kde_session_inhibit(why).await;
                if let Some(prev) = prev_kde {
                    release_kde_session_inhibit(prev).await;
                }
            }
            self.keepalive_applied = Some(req.clone());
        }

        async fn read(&mut self) -> Result<Message> {
            tokio::task::consume_budget().await;
            self.stream.next().await.ok_or_else(unavailable)?
        }

        async fn next(&mut self) -> Result<bool> {
            loop {
                let msg = self.read().await?;
                if let Some(preparing) = self.decode(&msg)? {
                    return Ok(preparing);
                }
            }
        }

        fn decode(&self, msg: &Message) -> Result<Option<bool>> {
            let h = msg.header();
            if h.message_type() != Type::Signal || h.destination().is_some() {
                return Ok(None);
            }
            let sender = h.sender().map(|s| s.as_str());
            let path = h.path().map(|p| p.as_str());
            let interface = h.interface().map(|i| i.as_str());
            let member = h.member().map(|m| m.as_str());
            if sender == Some(BUS)
                && path == Some(BUS_PATH)
                && interface == Some(BUS)
                && member == Some("NameOwnerChanged")
            {
                let body = msg.body();
                let (name, _, _): (&str, &str, &str) = body.deserialize()?;
                if name == LOGIN {
                    return Err(unavailable());
                }
            }
            if sender == Some(self.owner.as_str())
                && path == Some(LOGIN_PATH)
                && interface == Some(MANAGER)
                && member == Some("PrepareForSleep")
                && h.signature() == &zbus::zvariant::Signature::Bool
                && msg.body().len() == 4
            {
                return Ok(msg.body().deserialize::<bool>().ok());
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod transition_tests {
    use super::{Action, ClockOffsets, InputStamp, Transition, TransitionTracker};

    #[test]
    fn tracker_detects_normal_and_overtaken_prepare_to_resume_cycles() {
        let mut tracker = TransitionTracker::default();
        let mut stamp = InputStamp::default();

        // Unchanged initial stamp produces no transition.
        assert_eq!(tracker.observe(false, stamp), None);

        // Normal PrepareForSleep(true) -> PrepareForSleep(false) pair observed separately.
        stamp.invalidate(Action::PrepareForSleep);
        assert_eq!(
            tracker.observe(true, stamp),
            Some(Transition {
                action: Action::PrepareForSleep,
                overtook_prepare: false,
            })
        );
        stamp.invalidate(Action::Resume);
        assert_eq!(
            tracker.observe(true, stamp),
            Some(Transition {
                action: Action::Resume,
                overtook_prepare: false,
            })
        );

        // Overtaken cycle: both PrepareForSleep(true) and PrepareForSleep(false)
        // arrive before the GUI thread polls.
        stamp.invalidate(Action::PrepareForSleep);
        stamp.invalidate(Action::Resume);
        assert_eq!(
            tracker.observe(true, stamp),
            Some(Transition {
                action: Action::Resume,
                overtook_prepare: true,
            })
        );
        // Polling again without a new edge returns None.
        assert_eq!(tracker.observe(false, stamp), None);
    }

    #[test]
    fn w53_resume_chrome_clock_wake_rejects_late_output_and_admits_first_rotated_key() {
        use super::{
            DelayEdge, Duration, Input, Instant, WAKE_DEBOUNCE, WakeDebouncer, state::State,
        };
        use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect};
        use tokio::sync::watch;

        let t = Instant::now();
        let mut state = State::default();
        assert_eq!(state.snapshot(false), None);
        let mut debounce = WakeDebouncer::default();
        let mut clock = ClockOffsets::default();
        clock.remember_valid(Some(10));
        let (tx, mut gui) = watch::channel(InputStamp::default());
        let input = Input(gui.clone());
        let publish = |action| tx.send_modify(|stamp| stamp.invalidate(action));
        let mut tracker = TransitionTracker::default();
        let mut take = || {
            let stamp = gui.borrow_and_update();
            tracker.observe(stamp.has_changed(), *stamp)
        };

        let ctx = egui::Context::default();
        ctx.data_mut(|data| data.insert_temp(egui::Id::NULL, input.clone()));
        Input::install_output_gate(&ctx);
        let key = |repeat| Event::Key {
            key: Key::Enter,
            physical_key: Some(Key::Enter),
            pressed: true,
            repeat,
            modifiers: Modifiers::NONE,
        };
        let frame = |portrait, events| {
            let size = if portrait {
                egui::vec2(360.0, 640.0)
            } else {
                egui::vec2(640.0, 360.0)
            };
            let mut raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                focused: true,
                events,
                ..Default::default()
            };
            Input::filter_wake_touches(&ctx, &mut raw, Input::output_blocked(&ctx));
            let retained = raw.events.clone();
            let mut pressed = false;
            let mut output = ctx.run_ui(raw, |ui| {
                ui.label("Resume chrome");
                pressed |= ui.input(|i| i.key_pressed(Key::Enter));
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            (pressed, retained)
        };
        let (pressed, _) = frame(false, vec![key(false)]);
        assert!(pressed, "awake baseline did not receive Enter");

        // First use the ordinary logind edges; the display from this wake
        // will finish late, after the subsequent clock-only observation.
        let (prepare, fd) = debounce.logind_signal(true, state.signal(true), t);
        assert_eq!(fd, DelayEdge::None);
        publish(prepare.unwrap());
        assert_eq!(take().unwrap().action, Action::PrepareForSleep);
        let wake = t + Duration::from_millis(1);
        assert_eq!(
            debounce.logind_signal(false, state.signal(false), wake),
            (None, DelayEdge::Rearm)
        );
        let first_due = wake + WAKE_DEBOUNCE;
        publish(debounce.poll_settled(first_due).unwrap());
        assert_eq!(take().unwrap().action, Action::Resume);
        assert_eq!(take(), None);
        let previous = input.stamp();
        Input::output_cleanup(&ctx, previous);

        // Same live path as LoopTick::ClockCheck, now with a synthetic
        // positive jump. It blocks immediately, but must not emit a wake
        // until settled or take the late ordinary false as another resume.
        let clock_at = first_due + Duration::from_millis(1);
        assert!(debounce.observe_clock_offset(&mut clock, Some(2010), clock_at));
        assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
        let _ = state.signal(false);
        assert_eq!(take(), None);
        let due = clock_at + WAKE_DEBOUNCE;
        let last_false = due - Duration::from_millis(1);
        assert_eq!(
            debounce.logind_signal(false, state.signal(false), last_false),
            (None, DelayEdge::None)
        );
        let (pressed, retained) = frame(true, vec![Event::WindowFocused(true), key(true)]);
        assert!(!pressed);
        assert_eq!(retained, vec![Event::WindowFocused(true)]);
        assert_eq!(debounce.poll_settled(last_false), None);
        let current_action = debounce.poll_settled(due);
        assert_eq!(current_action, Some(Action::Resume));
        publish(current_action.unwrap());
        assert_eq!(
            take(),
            Some(Transition {
                action: Action::Resume,
                overtook_prepare: false
            })
        );
        assert_eq!(take(), None);
        let current = input.stamp();
        assert_ne!(current, previous);

        Input::output_cleanup(&ctx, current);
        Input::output_witness(&ctx, current, false, true);
        Input::output_witness(&ctx, previous, true, false);
        assert!(
            Input::output_blocked(&ctx),
            "old output cannot unlock rotated chrome"
        );
        assert!(!Input::queued_native_edge_current(&ctx, Some(previous)));
        Input::output_witness(&ctx, current, true, false);
        assert!(Input::queued_native_edge_current(&ctx, Some(current)));
        // An old held-key repeat and a real new down reach the same first
        // open portrait frame. Keep only the fresh input, with no idle frame.
        let (pressed, retained) = frame(true, vec![key(true), key(false)]);
        assert!(pressed, "first fresh key was swallowed");
        assert_eq!(retained, vec![key(false)]);
        assert_eq!(
            debounce.logind_signal(false, state.signal(false), due),
            (None, DelayEdge::None)
        );
        assert_eq!(debounce.poll_settled(due + WAKE_DEBOUNCE), None);
        assert_eq!(take(), None);
        assert_eq!(input.stamp(), current);
    }

    #[test]
    fn w52_clock_settle_is_input_only_until_real_debounced_resume() {
        use super::{Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer};
        let t = Instant::now();
        let (tx, rx) = tokio::sync::watch::channel(InputStamp::default());
        let input = super::Input(rx);
        let mut tracker = TransitionTracker::default();
        let mut debounce = WakeDebouncer::default();
        let mut offset = ClockOffsets::default();
        offset.remember_valid(Some(10));
        let before = input.stamp();
        assert!(debounce.observe_clock_offset(&mut offset, Some(2010), t));
        assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
        let settling = input.stamp();
        assert!(!input.accepts(before));
        assert!(!input.accepts(settling));
        assert_eq!(tracker.observe(true, settling), None);
        assert_eq!(debounce.poll_settled(t + WAKE_DEBOUNCE - Duration::from_millis(1)), None);
        let action = debounce.poll_settled(t + WAKE_DEBOUNCE).unwrap();
        tx.send_modify(|s| s.invalidate(action));
        let resumed = input.stamp();
        assert!(input.accepts(resumed));
        assert!(!input.accepts(settling));
        assert_eq!(tracker.observe(true, resumed), Some(Transition {
            action: Action::Resume, overtook_prepare: false,
        }));
        assert_eq!(debounce.poll_settled(t + WAKE_DEBOUNCE * 2), None);
        // A second observed jump loses its timer on a genuine monitor gap;
        // fresh local Back remains available, never the old A/Back enqueue.
        assert!(debounce.observe_clock_offset(&mut offset, Some(4010), t + WAKE_DEBOUNCE * 2));
        assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
        assert!(!input.accepts(resumed));
        let lost = debounce.on_action(Action::MonitorLost, t + WAKE_DEBOUNCE * 2).unwrap();
        tx.send_modify(|s| s.invalidate(lost));
        assert_eq!(tracker.observe(true, input.stamp()).unwrap().action, Action::MonitorLost);
        assert!(input.accepts(input.stamp()));
        assert_eq!(debounce.poll_settled(t + WAKE_DEBOUNCE * 3), None);
    }

    #[test]
    fn w52_delayed_clock_bracket_preserves_input_and_real_wake_settles_once() {
        use super::{Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer};
        let t = Instant::now();
        let (tx, rx) = tokio::sync::watch::channel(InputStamp::default());
        let input = super::Input(rx);
        let before = input.stamp();
        let mut debouncer = WakeDebouncer::default();
        let mut offsets = ClockOffsets::default();
        let mut tracker = TransitionTracker::default();
        let poll = |debouncer: &mut WakeDebouncer, offsets: &mut ClockOffsets, sample, at| {
            let woke = debouncer.observe_clock_offset(offsets, sample, at);
            if woke {
                assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
            }
            woke
        };

        assert!(!poll(&mut debouncer, &mut offsets, clock_bracket_ms(1000, 6000, 1000), t));
        assert_eq!(offsets.last_ms, Some(5000));
        // The old BOOTTIME-then-MONOTONIC order measured 7000-3600=3400
        // despite no sleep. The recovered 5000 would then clear input.
        let delayed = clock_bracket_ms(2000, 7000, 3600);
        assert_eq!(delayed, None);
        assert!(!poll(&mut debouncer, &mut offsets, delayed, t));
        assert_eq!(offsets.last_ms, Some(5000));
        assert!(!poll(&mut debouncer, &mut offsets, clock_bracket_ms(4000, 9000, 4000), t));
        assert!(input.accepts(before));
        assert_eq!(debouncer.poll_settled(t + WAKE_DEBOUNCE), None);

        let wake = t + Duration::from_secs(1);
        let jumped = clock_bracket_ms(4100, 10600, 4100);
        assert_eq!(jumped, Some(6500));
        assert!(poll(&mut debouncer, &mut offsets, jumped, wake));
        assert!(!input.accepts(before));
        assert_eq!(tracker.observe(true, input.stamp()), None);
        assert_eq!(debouncer.poll_settled(wake + WAKE_DEBOUNCE - Duration::from_millis(1)), None);
        let settled = debouncer.poll_settled(wake + WAKE_DEBOUNCE).unwrap();
        tx.send_modify(|s| s.invalidate(settled));
        assert_eq!(tracker.observe(true, input.stamp()), Some(Transition {
            action: Action::Resume, overtook_prepare: false,
        }));
        assert!(input.accepts(input.stamp()));
        assert!(!poll(&mut debouncer, &mut offsets, jumped, wake + WAKE_DEBOUNCE));
        assert_eq!(debouncer.poll_settled(wake + WAKE_DEBOUNCE * 2), None);
    }

    fn clock_bracket_ms(before: i128, boot: i128, after: i128) -> Option<i64> {
        use super::{CLOCK_NS_PER_MS, WakeClock, bracketed_clock_offset_ms};
        let mut reads = [
            (WakeClock::Monotonic, before),
            (WakeClock::Boottime, boot),
            (WakeClock::Monotonic, after),
        ].into_iter();
        let offset = bracketed_clock_offset_ms(|clock| {
            let (expected, reading) = reads.next().unwrap();
            assert_eq!(clock, expected);
            Some(reading * CLOCK_NS_PER_MS)
        });
        assert!(reads.next().is_none());
        offset
    }

    #[test]
    fn clock_only_and_signalled_sleep_share_one_settled_resume() {
        use super::{Action, Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer};
        let t = Instant::now();
        let mut d = WakeDebouncer::default();
        let mut offset = ClockOffsets::default();
        offset.remember_valid(Some(10));
        d.observe_clock_offset(&mut offset, None, t);
        d.observe_clock_offset(&mut offset, Some(2000), t);
        assert_eq!(d.poll_settled(t), None);
        assert_eq!(d.on_action(Action::PrepareForSleep, t + Duration::from_millis(5)), Some(Action::PrepareForSleep));
        assert_eq!(d.poll_settled(t + WAKE_DEBOUNCE), None);
        d.observe_clock_offset(&mut offset, Some(5000), t + WAKE_DEBOUNCE);
        assert_eq!(d.on_action(Action::Resume, t + WAKE_DEBOUNCE), None);
        assert_eq!(d.poll_settled(t + WAKE_DEBOUNCE * 2), Some(Action::Resume));
        d.observe_clock_offset(&mut offset, Some(5000), t + WAKE_DEBOUNCE * 2);
        assert_eq!(d.poll_settled(t + WAKE_DEBOUNCE * 3), None);
        d.observe_clock_offset(&mut offset, Some(8000), t + WAKE_DEBOUNCE * 3);
        assert_eq!(d.poll_settled(t + WAKE_DEBOUNCE * 4), Some(Action::Resume));
    }

    #[test]
    fn duplicate_resume_has_one_deadline_across_home_game_and_download() {
        use super::{Action, Duration, Instant, WakeDebouncer, WAKE_DEBOUNCE};
        use super::recovery::{CurrentState, DownloadResumeTick, GameReconciliation, Recovery};
        let t = Instant::now();
        for (playing, downloading) in [(None, false), (Some(42), false), (None, true)] {
            let awake = CurrentState { playing_app: playing, playing_revision: 1, shortcut_running: false, shortcut_profile: None,
                bigpicture_active: true, launcher_hidden: playing.is_some(), is_online: true,
                is_reconnecting: false, wants_offline: false, demo: false };
            let mut monitor = WakeDebouncer::default();
            let mut recovery = Recovery::default();
            let ticket = (7, 3);
            let snapshot = awake.as_snapshot();
            assert_eq!(monitor.on_action(Action::PrepareForSleep, t), Some(Action::PrepareForSleep));
            assert_eq!(recovery.on_prepare_for_sleep(snapshot).snapshot, snapshot);
            let candidate = downloading.then_some((ticket, false));
            assert_eq!(recovery.sleep_downloads.capture(candidate), downloading.then_some(ticket.0));
            assert_eq!(monitor.on_action(Action::Resume, t), None);
            assert_eq!(monitor.on_action(Action::Resume, t + Duration::from_millis(349)), None);
            let due = t + WAKE_DEBOUNCE;
            assert_eq!(monitor.poll_settled(due), Some(Action::Resume));
            let wake = recovery.on_wake(due, awake, false);
            assert_eq!(wake.snapshot, snapshot);
            assert_eq!(wake.reconciliation, match playing {
                Some(id) => GameReconciliation::GameSurvived { app_id: Some(id) },
                None => GameReconciliation::BigPictureActive,
            });
            let held = downloading.then_some((ticket, true));
            assert_eq!(recovery.sleep_downloads.tick(due, awake, held),
                downloading.then_some(DownloadResumeTick::Resume(ticket.0)));
            assert_eq!(recovery.sleep_downloads.tick(due, awake, held), None);
            assert_eq!(monitor.poll_settled(due + WAKE_DEBOUNCE), None);
        }
    }

    #[test]
    fn s07_11_double_suspend_during_download_preserves_pause_origin_and_inhibitor() {
        use super::{Action, DelayEdge, Duration, Instant, WakeDebouncer, WAKE_DEBOUNCE};
        use super::recovery::{CurrentState, DownloadResumeTick, Recovery};
        use super::state::State;
        let now = Instant::now();
        let offline = CurrentState { playing_app: None, playing_revision: 0, shortcut_running: false, shortcut_profile: None,
            bigpicture_active: true, launcher_hidden: false, is_online: false, is_reconnecting: true,
            wants_offline: false, demo: false };
        let ticket = (17, 9);
        for manually_paused in [false, true] {
            let mut monitor = WakeDebouncer::default();
            let mut state = State::default();
            let mut recovery = Recovery::default();
            let mut fd = true;
            let (mut acquire, mut release, mut prepare) = (0, 0, 0);
            assert_eq!(state.snapshot(false), None);
            for (i, asleep) in [true, false, false, true, true, false].into_iter().enumerate() {
                let at = now + Duration::from_millis(i as u64);
                let (gui, effect) = monitor.logind_signal(asleep, state.signal(asleep), at);
                match effect {
                    DelayEdge::Rearm if !fd => { fd = true; acquire += 1; }
                    DelayEdge::DropAlreadyQuiesced if fd => { fd = false; release += 1; }
                    _ => {}
                }
                if gui == Some(Action::PrepareForSleep) {
                    prepare += 1;
                    assert_eq!(recovery.sleep_downloads.capture(Some((ticket, manually_paused))),
                        (!manually_paused).then_some(ticket.0));
                    assert!(fd);
                    fd = false; release += 1;
                }
                assert!(monitor.poll_settled(at).is_none());
            }
            assert!(fd);
            assert_eq!((prepare, release, acquire), (1, 2, 2));
            let settled = now + WAKE_DEBOUNCE + Duration::from_millis(6);
            assert_eq!(monitor.poll_settled(settled), Some(Action::Resume));
            assert_eq!(monitor.poll_settled(settled), None);
            // Only the live Steam link lets the original worker consume a
            // wake; the monitor itself never unpauses on a timer or raw edge.
            recovery.on_wake(settled, offline, false);
            let held = Some((ticket, true));
            let first = recovery.sleep_downloads.tick(settled, offline, held);
            assert_eq!(matches!(first, Some(DownloadResumeTick::Wait(_))), !manually_paused);
            let online = CurrentState { is_online: true, is_reconnecting: false, ..offline };
            assert_eq!(recovery.sleep_downloads.tick(settled, online, held),
                (!manually_paused).then_some(DownloadResumeTick::Resume(ticket.0)));
            assert_eq!(recovery.sleep_downloads.tick(settled, online, held), None);
        }
    }

    #[test]
    fn rapid_suspend_resume_bounces_coalesce_and_rebind_pads_cleanly() {
        use super::{
            Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer,
            recovery::{
                CurrentState, GameReconciliation, PadDeviceSnapshot, PadRebindStep, PadTransport,
                ReconnectTick, Recovery,
            },
            state::State,
        };

        let mut state = State::default();
        assert_eq!(state.snapshot(false), None);
        let mut debouncer = WakeDebouncer::new(WAKE_DEBOUNCE);
        let mut recovery = Recovery::default();

        let playing = CurrentState {
            playing_app: Some(730),
            playing_revision: 1,
            shortcut_running: false,
            shortcut_profile: None,
            bigpicture_active: true,
            launcher_hidden: true,
            is_online: true,
            is_reconnecting: false,
            wants_offline: false,
            demo: false,
        };
        let built_in_pad = PadDeviceSnapshot {
            device_id: "odin-pad-0".into(),
            transport: PadTransport::BuiltIn,
            connected: true,
        };
        recovery.observe_awake(playing.as_snapshot());
        recovery.observe_connected_pads(&[built_in_pad.clone()]);

        let t0 = Instant::now();
        let mut sleep_emissions = 0usize;
        let mut wake_emissions = 0usize;

        // First PrepareForSleep(true) emits immediately so held input is cleared.
        let s1 = state.signal(true).unwrap();
        assert_eq!(debouncer.on_action(s1, t0), Some(Action::PrepareForSleep));
        sleep_emissions += 1;
        recovery.on_prepare_for_sleep(playing.as_snapshot());

        // Three rapid back-to-back PrepareForSleep(false) -> PrepareForSleep(true) bounces inside WAKE_DEBOUNCE.
        let mut now = t0;
        for _ in 0..3 {
            now += Duration::from_millis(60);
            let w = state.signal(false).unwrap();
            assert_eq!(debouncer.on_action(w, now), None, "wake must wait for debounce window");
            assert_eq!(debouncer.poll_settled(now), None);

            now += Duration::from_millis(60);
            let s = state.signal(true).unwrap();
            assert_eq!(debouncer.on_action(s, now), None, "bounced sleep coalesces into active sleep");
        }
        assert_eq!(debouncer.coalesced_bounces(), 3);

        // Final PrepareForSleep(false) arrives and settles cleanly after WAKE_DEBOUNCE.
        now += Duration::from_millis(60);
        let final_w = state.signal(false).unwrap();
        assert_eq!(debouncer.on_action(final_w, now), None);
        assert!(debouncer.remaining(now).is_some());
        assert_eq!(debouncer.poll_settled(now + WAKE_DEBOUNCE - Duration::from_millis(1)), None);

        let settled_at = now + WAKE_DEBOUNCE;
        assert_eq!(debouncer.poll_settled(settled_at), Some(Action::Resume));
        wake_emissions += 1;
        assert_eq!(debouncer.poll_settled(settled_at + Duration::from_secs(1)), None);
        assert_eq!(sleep_emissions, 1);
        assert_eq!(wake_emissions, 1);

        // Run recovery ONCE for the settled wake: network and controller checks run once.
        let wake_state = CurrentState { is_online: false, is_reconnecting: false, ..playing };
        let effects = recovery.on_wake(settled_at, wake_state, false);
        assert_eq!(effects.reconciliation, GameReconciliation::GameSurvived { app_id: Some(730) });

        let pad_step = recovery.tick_pad_rebind(settled_at, true, false, || vec![built_in_pad.clone()]);
        assert!(matches!(pad_step, Some(PadRebindStep::Settled { .. })));
        assert_eq!(recovery.tick_pad_rebind(settled_at + Duration::from_secs(1), true, false, || unreachable!()), None);

        let net_step = recovery.tick_reconnect(settled_at, || true, true, false, false);
        assert_eq!(net_step, Some(ReconnectTick::Resolved));
        assert_eq!(recovery.tick_reconnect(settled_at + Duration::from_secs(1), || true, true, false, false), None);
    }

    #[test]
    fn monitor_loss_cancels_pending_debounced_wake() {
        use super::{Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer};

        let t0 = Instant::now();
        let mut debouncer = WakeDebouncer::new(WAKE_DEBOUNCE);
        assert_eq!(debouncer.on_action(Action::PrepareForSleep, t0), Some(Action::PrepareForSleep));
        assert_eq!(debouncer.on_action(Action::Resume, t0 + Duration::from_millis(50)), None);
        assert!(debouncer.remaining(t0 + Duration::from_millis(50)).is_some());

        // Bus disconnect cancels the pending debounced wake immediately.
        assert_eq!(
            debouncer.on_action(Action::MonitorLost, t0 + Duration::from_millis(100)),
            Some(Action::MonitorLost)
        );
        assert_eq!(debouncer.remaining(t0 + Duration::from_millis(100)), None);
        assert_eq!(debouncer.poll_settled(t0 + Duration::from_secs(5)), None);
    }

    #[test]
    fn clock_jump_fallback_detects_unannounced_suspend_only_above_threshold() {
        use super::{CLOCK_JUMP_THRESHOLD_MS, detect_suspend_clock_jump};
        assert!(!detect_suspend_clock_jump(None, Some(5_000)));
        assert!(!detect_suspend_clock_jump(Some(1_000), None));
        assert!(!detect_suspend_clock_jump(Some(1_000), Some(1_000)));
        assert!(!detect_suspend_clock_jump(
            Some(1_000),
            Some(1_000 + CLOCK_JUMP_THRESHOLD_MS - 1)
        ));
        assert!(detect_suspend_clock_jump(
            Some(1_000),
            Some(1_000 + CLOCK_JUMP_THRESHOLD_MS)
        ));
        assert!(detect_suspend_clock_jump(Some(1_000), Some(15_000)));
        assert!(!detect_suspend_clock_jump(Some(5_000), Some(4_000)));
    }

    #[test]
    fn w52_clock_bracket_rejects_excessive_reversed_and_failed_samples() {
        use super::{MAX_CLOCK_SAMPLE_SPAN_NS, bracketed_clock_offset_ms};
        assert_eq!(clock_bracket_ms(1000, 6002, 1004), Some(5000));
        assert_eq!(clock_bracket_ms(1000, 6002, 1005), Some(4999));
        assert_eq!(clock_bracket_ms(1000, 6002, 1006), None);
        assert_eq!(clock_bracket_ms(1001, 6000, 1000), None);
        let mut samples = [0, 1, MAX_CLOCK_SAMPLE_SPAN_NS + 1].into_iter();
        assert_eq!(bracketed_clock_offset_ms(|_| samples.next()), None);
        for failure in 0..3 {
            let mut visits = 0;
            assert_eq!(bracketed_clock_offset_ms(|_| {
                let success = visits != failure;
                visits += 1;
                success.then_some(0)
            }), None);
            assert_eq!(visits, failure + 1);
        }
    }

    #[test]
    fn w52_bad_post_logind_bracket_waits_for_a_valid_rebase_without_replaying() {
        let mut offsets = ClockOffsets::default();
        offsets.remember_valid(Some(5000));
        offsets.remember_valid(None); // also the prepare path
        assert_eq!(offsets.last_ms, Some(5000));
        offsets.after_reported_wake(None);
        assert!(!offsets.observe(None));
        assert_eq!(offsets.last_ms, Some(5000));
        assert!(!offsets.observe(Some(8000))); // the already-reported resume
        assert_eq!(offsets.last_ms, Some(8000));
        assert!(offsets.observe(Some(9500))); // an independent clock jump
        assert!(!offsets.observe(Some(9500)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[should_panic(expected = "unexpected private test bus address")]
    fn start_test_with_inhibitor_rejects_malformed_bus_address() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let _ = super::start_test_with_inhibitor(rt.handle(), "unix:path=/tmp/a,guid=bad", 501, |_| {});
    }
}

#[cfg(test)]
mod keepalive_receipt_tests {
    use super::KeepAliveReceipt as R;
    use crate::bigpicture::system::display_ergonomics::KeepAliveWhat::*;
    #[test]
    fn effective_logind_scope_is_not_the_requested_scope_after_polkit_fallback() {
        assert_eq!(R::from_logind(true, IdleAndSleep, Some(Idle)), R::IdleOnlyFallback);
        assert_eq!(R::from_logind(true, Idle, Some(Idle)), R::RequestedScope);
        assert_eq!(R::from_logind(true, IdleAndSleep, Some(IdleAndSleep)), R::RequestedScope);
        assert_eq!(R::from_logind(true, IdleAndSleep, None), R::Unavailable);
        assert_eq!(R::from_logind(false, Idle, None), R::Inactive);
    }
}

#[cfg(test)]
mod settled_keepalive_tests {
    use super::*;
    use tokio::sync::watch;

    fn run_cycle(clock_only: bool) {
        use crate::bigpicture::system::display_ergonomics::KeepAliveWhat;
        // Real watch semantics; only the logind FD acquisition is a fixture.
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (policy, mut req) = watch::channel(KeepAliveRequest { active: true, ..Default::default() });
        let (receipt, obs) = watch::channel(KeepAliveReceipt::RequestedScope);
        let mut live_fd = true;
        let mut acquisitions = 0;
        let mut apply = |request: KeepAliveRequest| {
            if request.active && !live_fd { acquisitions += 1; }
            live_fd = request.active;
            std::future::ready(KeepAliveReceipt::from_logind(request.active, request.what,
                live_fd.then_some(KeepAliveWhat::Idle)))
        };
        let t = Instant::now();
        let mut d = WakeDebouncer::default();
        let mut st = state::State::default();
        st.snapshot(false);
        policy.send_modify(|r| r.active = false); // explicit Sleep release
        rt.block_on(reconcile_keepalive(&d, &mut req, &receipt, &mut apply));
        assert_eq!(*obs.borrow(), KeepAliveReceipt::Inactive);
        assert_eq!(d.logind_signal(true, st.signal(true), t).0, Some(Action::PrepareForSleep));
        let wake = t + Duration::from_millis(20);
        if clock_only {
            let mut sample = ClockOffsets::default();
            sample.remember_valid(Some(10));
            assert!(d.observe_clock_offset(&mut sample, Some(2010), wake));
            assert_eq!(st.signal(false), Some(Action::Resume));
        } else {
            assert_eq!(d.logind_signal(false, st.signal(false), wake), (None, DelayEdge::Rearm));
        }
        assert!(d.sleeping_emitted);
        let mut late = policy.borrow().clone();
        late.active = true;
        assert!(policy.send_if_modified(|r| { if *r == late { false } else { *r = late.clone(); true } }));
        rt.block_on(reconcile_keepalive(&d, &mut req, &receipt, |_| panic_apply()));
        assert!(!req.has_changed().unwrap()); // consumed; no new GUI event will arrive
        assert_eq!(*obs.borrow(), KeepAliveReceipt::Inactive);
        assert_eq!(d.poll_settled(wake + WAKE_DEBOUNCE - Duration::from_millis(1)), None);
        assert_eq!(d.poll_settled(wake + WAKE_DEBOUNCE), Some(Action::Resume));
        rt.block_on(reconcile_keepalive(&d, &mut req, &receipt, &mut apply));
        assert!(live_fd);
        assert_eq!(acquisitions, 1);
        assert_eq!(*obs.borrow(), KeepAliveReceipt::IdleOnlyFallback); // acquired, not requested scope
        assert_eq!(d.poll_settled(wake + WAKE_DEBOUNCE), None);
        assert_eq!(st.signal(true), Some(Action::PrepareForSleep));
    }

    async fn panic_apply() -> KeepAliveReceipt { panic!("acquired an inhibitor during sleep") }

    #[test]
    fn signalled_resume_replays_consumed_policy_without_second_set() { run_cycle(false); }

    #[test]
    fn clock_resume_after_explicit_prepare_replays_policy_without_false_signal() { run_cycle(true); }
}
