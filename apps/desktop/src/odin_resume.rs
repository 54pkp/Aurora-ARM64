//! Read-only sleep notifications for the dedicated Odin session.
//! No delay inhibitor: always invalidate held input again on wake.
mod input;
pub(crate) mod recovery;
mod state;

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

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::{Monitor, start};
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[allow(unused_imports)]
pub(crate) use live::start_test;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod live {
    use super::{Action, Input, InputStamp, Transition, TransitionTracker, state::State};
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

    /// Keep this handle with the GUI. Dropping it cancels setup, idle reads or
    /// delayed retries. The dedicated bus socket owns both match rules.
    pub(crate) struct Monitor {
        task: JoinHandle<()>,
        pending: watch::Receiver<InputStamp>,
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
        let task = handle.spawn(async move {
            let mut state = State::default();
            let mut retry = Duration::from_secs(1);
            let mut warned = false;
            let mut emit = |action| {
                tx.send_modify(|stamp| stamp.invalidate(action));
                notify(action);
            };
            loop {
                if let Ok(Ok(mut session)) = timeout(SETUP_LIMIT, Session::open(&endpoint)).await {
                    let since = Instant::now();
                    // A full sleep/wake pair may have been queued during setup.
                    if let Some(action) = state.snapshot(session.saw_prepare || session.preparing) {
                        emit(action);
                    }
                    if let Some(action) = state.signal(session.preparing) {
                        emit(action);
                    }
                    while let Ok(preparing) = session.next().await {
                        if let Some(action) = state.signal(preparing) {
                            emit(action);
                        }
                    }
                    if since.elapsed() >= MAX_RETRY {
                        retry = Duration::from_secs(1);
                        warned = false;
                    }
                }
                if let Some(action) = state.disconnected() {
                    emit(action);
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
            tracker: TransitionTracker::default(),
        }
    }

    struct Session {
        stream: MessageStream,
        owner: OwnedUniqueName,
        preparing: bool,
        saw_prepare: bool,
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
            let mut session = Self {
                stream,
                owner,
                preparing,
                saw_prepare: false,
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
}
