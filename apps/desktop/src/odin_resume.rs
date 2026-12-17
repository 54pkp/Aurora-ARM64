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
                self.pending_resume_at = Some(now + self.window);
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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::{Monitor, start};
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::start_test;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod live {
    use super::{Action, Input, InputStamp, Transition, TransitionTracker, WakeDebouncer, state::State};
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
        let mut boot = Timespec { tv_sec: 0, tv_nsec: 0 };
        let mut mono = Timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: both Timespec pointers are valid stack allocations on aarch64-linux.
        let rc_boot = unsafe { clock_gettime(CLOCK_BOOTTIME, &raw mut boot) };
        let rc_mono = unsafe { clock_gettime(CLOCK_MONOTONIC, &raw mut mono) };
        if rc_boot != 0 || rc_mono != 0 {
            return None;
        }
        let boot_ms = boot
            .tv_sec
            .saturating_mul(1000)
            .saturating_add(boot.tv_nsec / 1_000_000);
        let mono_ms = mono
            .tv_sec
            .saturating_mul(1000)
            .saturating_add(mono.tv_nsec / 1_000_000);
        Some(boot_ms.saturating_sub(mono_ms))
    }

    /// Keep this handle with the GUI. Dropping it cancels setup, idle reads or
    /// delayed retries. The dedicated bus socket owns both match rules.
    pub(crate) struct Monitor {
        task: JoinHandle<()>,
        pending: watch::Receiver<InputStamp>,
        quiesce_tx: watch::Sender<u64>,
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

        #[allow(dead_code)]
        pub(crate) fn take_action(&mut self) -> Option<Action> {
            self.take_transition().map(|t| t.action)
        }

        /// Share with readers before queuing any input. Consuming an action in
        /// the GUI does not make a stale input stamp valid again.
        pub(crate) fn input(&self) -> Input {
            Input(self.pending.clone())
        }

        pub(crate) fn preparing(&self) -> bool {
            self.pending.borrow().action.is_some_and(Action::preparing)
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

        /// For owners that must await completion before replacing a monitor.
        #[allow(dead_code)] // Retained for callers and tests awaiting monitor teardown before replacement.
        pub(crate) async fn shutdown(mut self) {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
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
        #[allow(dead_code)]
        Private {
            address: String,
            expected_uid: u32,
        },
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn start_test(
        handle: &Handle,
        address: &str,
        expected_uid: u32,
        notify: impl FnMut(Action) + Send + 'static,
    ) -> Monitor {
        assert!(
            address
                .strip_prefix("tcp:host=127.0.0.1,port=")
                .and_then(|s| s.strip_suffix(",family=ipv4"))
                .and_then(|s| s.parse::<std::num::NonZeroU16>().ok())
                .is_some()
        );
        spawn(
            handle,
            Endpoint::Private {
                address: address.into(),
                expected_uid,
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
        let check_clock_jump = matches!(endpoint, Endpoint::System);
        let task = handle.spawn(async move {
            let mut state = State::default();
            let mut debouncer = WakeDebouncer::default();
            let mut retry = Duration::from_secs(1);
            let mut warned = false;
            let mut last_clock_offset = if check_clock_jump {
                clock_suspend_offset_ms()
            } else {
                None
            };
            let mut emit = |action| {
                tx.send_modify(|stamp| stamp.invalidate(action));
                notify(action);
            };
            loop {
                if let Ok(Ok(mut session)) = timeout(SETUP_LIMIT, Session::open(&endpoint)).await {
                    let since = Instant::now();
                    // A full sleep/wake pair may have been queued during setup.
                    if let Some(action) = state.snapshot(session.saw_prepare || session.preparing) {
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
                    }
                    enum LoopTick {
                        Signal(Result<bool>),
                        Debounce,
                        ClockCheck,
                    }
                    loop {
                        let tick = match debouncer.remaining(std::time::Instant::now()) {
                            Some(wait) => tokio::select! {
                                biased;
                                res = session.next() => LoopTick::Signal(res),
                                _ = sleep(wait) => LoopTick::Debounce,
                            },
                            None if check_clock_jump => tokio::select! {
                                biased;
                                res = session.next() => LoopTick::Signal(res),
                                _ = sleep(CLOCK_JUMP_POLL_INTERVAL) => LoopTick::ClockCheck,
                            },
                            None => LoopTick::Signal(session.next().await),
                        };
                        match tick {
                            LoopTick::Signal(Ok(preparing)) => {
                                if !preparing {
                                    // Immediately re-acquire the delay inhibitor fd on wake
                                    // before debounce completes so back-to-back sleeps stay guarded.
                                    session.reacquire_inhibitor().await;
                                    if check_clock_jump {
                                        last_clock_offset = clock_suspend_offset_ms();
                                    }
                                }
                                if let Some(action) = state.signal(preparing) {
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
                                } else if preparing {
                                    // Bounced sleep while already in sleep state: release inhibitor immediately.
                                    session.release_inhibitor();
                                }
                            }
                            LoopTick::Signal(Err(_)) => break,
                            LoopTick::Debounce => {
                                if let Some(settled) = debouncer.poll_settled(std::time::Instant::now()) {
                                    session.reacquire_inhibitor().await;
                                    emit(settled);
                                }
                            }
                            LoopTick::ClockCheck => {
                                let current_offset = clock_suspend_offset_ms();
                                if !debouncer.sleeping_emitted
                                    && super::detect_suspend_clock_jump(last_clock_offset, current_offset)
                                {
                                    eprintln!("aurora-resume: monotonic/boottime clock jump detected; synthesizing wake recovery");
                                    last_clock_offset = current_offset;
                                    session.reacquire_inhibitor().await;
                                    emit(Action::Resume);
                                } else if current_offset.is_some() {
                                    last_clock_offset = current_offset;
                                }
                            }
                        }
                    }
                    if since.elapsed() >= MAX_RETRY {
                        retry = Duration::from_secs(1);
                        warned = false;
                    }
                }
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
            pending,
            quiesce_tx,
            tracker: TransitionTracker::default(),
        }
    }

    const INHIBIT_LIMIT: Duration = Duration::from_millis(500);

    struct Session {
        conn: Connection,
        stream: MessageStream,
        owner: OwnedUniqueName,
        preparing: bool,
        saw_prepare: bool,
        use_inhibitor: bool,
        inhibitor: Option<zbus::zvariant::OwnedFd>,
    }

    async fn acquire_delay_inhibitor(
        conn: &Connection,
        owner: &str,
    ) -> Option<zbus::zvariant::OwnedFd> {
        let reply = timeout(
            INHIBIT_LIMIT,
            conn.call_method(
                Some(owner),
                LOGIN_PATH,
                Some(MANAGER),
                "Inhibit",
                &(
                    "sleep",
                    "Aurora",
                    "Release controller intercept and quiesce input",
                    "delay",
                ),
            ),
        )
        .await
        .ok()?
        .ok()?;
        if reply.header().sender().map(|s| s.as_str()) != Some(owner) {
            return None;
        }
        reply.body().deserialize::<zbus::zvariant::OwnedFd>().ok()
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
            let (builder, expected_uid) = match endpoint {
                Endpoint::System => (
                    Builder::address("unix:path=/run/dbus/system_bus_socket")?
                        .auth_mechanism(zbus::AuthMechanism::External),
                    0,
                ),
                #[cfg(test)]
                Endpoint::Private {
                    address,
                    expected_uid,
                } => (
                    Builder::address(address.as_str())?
                        .auth_mechanism(zbus::AuthMechanism::Anonymous),
                    *expected_uid,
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
            let use_inhibitor = matches!(endpoint, Endpoint::System);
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
                inhibitor,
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
    use super::{Action, InputStamp, Transition, TransitionTracker};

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
    fn rapid_suspend_resume_bounces_coalesce_and_rebind_pads_cleanly() {
        use super::{
            Duration, Instant, WAKE_DEBOUNCE, WakeDebouncer,
            recovery::{
                CurrentState, GameReconciliation, PadDeviceSnapshot, PadRebindStep, PadTransport,
                PreSleepSnapshot, ReconnectTick, Recovery,
            },
            state::State,
        };

        let mut state = State::default();
        assert_eq!(state.snapshot(false), None);
        let mut debouncer = WakeDebouncer::new(WAKE_DEBOUNCE);
        let mut recovery = Recovery::default();

        let playing = CurrentState {
            playing_app: Some(730),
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
        recovery.on_prepare_for_sleep(PreSleepSnapshot::capture(Some(730), false, None, true, true, true, false));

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
}
