//! System power actions (lock, sleep, restart, shut down) through logind.
//!
//! The UI only reads [`PowerStatus`] snapshots and submits explicit requests.
//! A dedicated worker thread owns the bus and executes one request at a time.
//! Every action is re-checked before it is sent, no action is retried
//! automatically, and a sleep/disconnect generation drops queued work and
//! late results. Real D-Bus calls exist only on Linux; tests inject a [`Bus`]
//! double, so no real session, bus or power operation is touched.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// The actions offered, in menu order. Lock is per session; the rest are
/// system-wide logind operations.
pub(crate) const ACTIONS: [PowerAction; 4] =
    [PowerAction::Lock, PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PowerAction {
    Lock,
    Sleep,
    Restart,
    ShutDown,
}

impl PowerAction {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Lock => 0,
            Self::Sleep => 1,
            Self::Restart => 2,
            Self::ShutDown => 3,
        }
    }
}

/// Why an action cannot be offered. These are user-visible causes, not bus
/// error names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Blocked {
    /// `Can*` answered `na`, or the operation/method does not exist.
    Unsupported,
    /// This session has no screen-lock support (`CanLock` false/missing).
    LockUnsupported,
    /// `Can*` answered `no`; the policy does not allow this user.
    NotPermitted,
    /// `Can*` reported an inhibitor, or the system refused due to one.
    Inhibited,
    /// `GetSessionByPID` found no login session for Aurora.
    NoSession,
    /// logind is absent, untrusted, or the bus/socket is unreachable.
    LoginUnavailable,
    /// A request to the system did not finish within its budget.
    Timeout,
    /// The reply did not match any known capability value.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    /// Supported and allowed without an interactive prompt.
    Ready,
    /// Supported, but polkit may ask for authorization. Still offered; the
    /// call passes `interactive=true` and the system keeps the final say.
    Challenge,
    Blocked(Blocked),
}

impl Availability {
    pub(crate) fn is_available(self) -> bool {
        matches!(self, Self::Ready | Self::Challenge)
    }
}

/// A request that was attempted and did not complete. `Blocked` covers a
/// preflight capability change; the rest come from the system reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Blocked(Blocked),
    /// The system required interactive authorization, but it could not be
    /// obtained (for example, no polkit agent in this session).
    AuthorizationRequired,
    /// A polkit prompt was dismissed.
    AuthorizationCancelled,
    /// `AccessDenied` / `NotAuthorized` / `AuthFailed`; policy or inhibitor.
    NotAuthorized,
    /// Any other refusal; no automatic retry.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The system accepted the request. This is not a claim that the device
    /// has already suspended or powered off.
    Accepted(PowerAction),
    Failed(PowerAction, Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub actions: [Availability; 4],
}

/// Read-only state rendered by the power menu. A confirmation is only valid
/// while `confirm_availability` returns `Ready`/`Challenge` for its action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PowerStatus {
    /// True only where the logind implementation is compiled in (or a test
    /// bus is injected). Other platforms keep the existing power menu.
    pub supported: bool,
    pub loading: bool,
    pub capabilities: Option<Capabilities>,
    pub in_flight: Option<PowerAction>,
    pub outcome: Option<Outcome>,
}

impl PowerStatus {
    fn enabled(&self) -> bool {
        self.supported && !self.loading && self.in_flight.is_none()
    }

    /// Current capability for showing an action row or its reason. Stale
    /// values stay hidden while a fresh query is in flight.
    pub(crate) fn availability(&self, action: PowerAction) -> Option<Availability> {
        (!self.loading && self.supported)
            .then(|| self.capabilities.as_ref().map(|caps| caps.actions[action.index()]))
            .flatten()
    }

    /// Capability a confirmation may be bound to. `None` while loading or
    /// busy, so an old confirmation is revoked rather than trusted.
    pub(crate) fn confirm_availability(&self, action: PowerAction) -> Option<Availability> {
        self.enabled().then(|| self.availability(action)).flatten()
    }
}

/// A synchronous bus double point. The production implementation is
/// [`live::LiveBus`]; tests supply a fake that records every call.
pub(crate) trait Bus {
    fn availability(&mut self, action: PowerAction) -> Availability;
    fn perform(&mut self, action: PowerAction) -> Result<(), Failure>;
}

/// Translate the `Can*` string returned by logind. Older logind only uses
/// `na`/`yes`/`no`/`challenge`; newer versions add inhibitor states.
pub(crate) fn capability_from_str(value: &str) -> Availability {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "yes" => Availability::Ready,
        "challenge" => Availability::Challenge,
        "na" => Availability::Blocked(Blocked::Unsupported),
        "no" => Availability::Blocked(Blocked::NotPermitted),
        "inhibited" | "inhibitor-blocked" | "challenge-inhibitor-blocked" => {
            Availability::Blocked(Blocked::Inhibited)
        }
        other if other.contains("inhibit") => Availability::Blocked(Blocked::Inhibited),
        _ => Availability::Blocked(Blocked::Unknown),
    }
}

/// Map a D-Bus error name (and its human detail) to a user-visible cause.
/// Shared by the live adapter and unit tests; never treats a refusal as
/// success, and never suggests bypassing polkit or inhibitors.
pub(crate) fn classify_error_name(name: &str, detail: Option<&str>) -> Failure {
    let name = name.trim().to_ascii_lowercase();
    let detail = detail.unwrap_or_default().to_ascii_lowercase();
    if name.contains("interactiveauthorizationrequired")
        || detail.contains("interactive authentication required")
        || detail.contains("interactive authorization required")
    {
        return Failure::AuthorizationRequired;
    }
    if name.contains("cancelled") || name.contains("canceled") || detail.contains("cancel") {
        return Failure::AuthorizationCancelled;
    }
    // A block inhibitor must not be mistaken for an ordinary policy denial.
    if name.contains("inhibit") || detail.contains("inhibit") {
        return Failure::Blocked(Blocked::Inhibited);
    }
    if name.contains("nosuchsession") {
        return Failure::Blocked(Blocked::NoSession);
    }
    if name.contains("notsupported")
        || name.contains("unknownmethod")
        || name.contains("unknowninterface")
        || name.contains("unknownproperty")
        || detail.contains("unknown property")
    {
        return Failure::Blocked(Blocked::Unsupported);
    }
    if name.contains("accessdenied") || name.contains("authfailed") || name.contains("notauthorized") {
        return Failure::NotAuthorized;
    }
    if name.contains("timeout") || name.contains("timedout") {
        return Failure::Blocked(Blocked::Timeout);
    }
    if name.contains("serviceunknown")
        || name.contains("namehasnoowner")
        || name.contains("spawn")
        || name.contains("disconnected")
        || name.contains("noreply")
    {
        return Failure::Blocked(Blocked::LoginUnavailable);
    }
    Failure::Failed
}

fn availability_from_failure(action: PowerAction, failure: Failure) -> Availability {
    match failure {
        // A missing screen-lock property/method means this session cannot
        // lock, not that the whole device lacks the action.
        Failure::Blocked(Blocked::Unsupported) if action == PowerAction::Lock => {
            Availability::Blocked(Blocked::LockUnsupported)
        }
        Failure::Blocked(blocked) => Availability::Blocked(blocked),
        Failure::AuthorizationRequired | Failure::AuthorizationCancelled | Failure::NotAuthorized => {
            Availability::Blocked(Blocked::NotPermitted)
        }
        Failure::Failed => Availability::Blocked(Blocked::Unknown),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    Probe { generation: u64 },
    Perform { action: PowerAction },
}

enum JobResult {
    /// The sleep/disconnect generation changed before the request could run
    /// (or before its result could be published). Nothing is reported.
    Dropped,
    Probe {
        generation: u64,
        actions: [Availability; 4],
    },
    Perform {
        action: PowerAction,
        result: Result<(), Failure>,
        /// A fresh snapshot after a refusal, so the UI shows the new cause.
        refreshed: Option<[Availability; 4]>,
    },
}

#[derive(Default)]
struct Gate {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    resume: Option<(crate::odin_resume::Input, crate::odin_resume::InputStamp)>,
    /// Test double for the sleep generation. Production uses the existing
    /// Odin resume monitor instead of a second listener.
    #[cfg(test)]
    paused: bool,
}

impl Gate {
    /// Start accepting work for the generation that is current now. Called
    /// only for a user-initiated probe, which cannot come from a stale frame.
    fn refresh(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((input, stamp)) = &mut self.resume {
            *stamp = input.stamp();
        }
    }

    fn allowed(&self) -> bool {
        #[cfg(test)]
        if self.paused {
            return false;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some((input, stamp)) = &self.resume {
            return input.accepts(*stamp);
        }
        true
    }
}

struct State {
    shutdown: bool,
    /// Set when the worker could not be started or the runtime/bus client
    /// could not be created, so a later probe cannot wait forever.
    unavailable: bool,
    queued: VecDeque<Job>,
    published: PowerStatus,
    /// Incremented per probe request. Only the newest generation may publish.
    probe_seq: u64,
    probe_done: u64,
    gate: Gate,
}

impl Default for State {
    fn default() -> Self {
        Self {
            shutdown: false,
            unavailable: false,
            queued: VecDeque::new(),
            published: PowerStatus::default(),
            probe_seq: 0,
            probe_done: 0,
            gate: Gate::default(),
        }
    }
}

impl State {
    fn loading(&self) -> bool {
        self.probe_done < self.probe_seq
    }

    /// Cancel work that belongs to a generation invalidated by sleep. A
    /// request that already reached the bus is not repeated; its result is
    /// simply not shown.
    fn drop_stale(&mut self) {
        self.queued.clear();
        self.published.in_flight = None;
        self.published.loading = false;
        // Cancel pending probes without rewinding completed snapshots.
        self.probe_seq = self.probe_done;
    }
}

type Shared = Arc<(Mutex<State>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Owns the worker thread and the latest published state. Methods take
/// `&self`: the UI reads a snapshot each frame, and while `loading` or
/// `in_flight` is set it asks egui to repaint so the result appears without
/// any background UI access.
pub(crate) struct PowerMonitor {
    shared: Shared,
    started: AtomicBool,
    /// Set only by the test constructor; permits a fake bus on non-Linux hosts.
    injected: bool,
}

impl Default for PowerMonitor {
    fn default() -> Self {
        Self { shared: Shared::default(), started: AtomicBool::new(false), injected: false }
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        let mut state = lock(&self.shared);
        state.shutdown = true;
        state.queued.clear();
        self.shared.1.notify_all();
    }
}

impl PowerMonitor {
    fn enabled(&self) -> bool {
        self.injected || cfg!(target_os = "linux")
    }

    fn ensure_started(&self) -> bool {
        if self.started.load(Ordering::Acquire) {
            return true;
        }
        if self.injected {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            if self.started.swap(true, Ordering::AcqRel) {
                return true;
            }
            let shared = Arc::clone(&self.shared);
            let spawned = std::thread::Builder::new()
                .name("bp-system-power".into())
                .spawn(move || match live::LiveBus::new() {
                    Some(bus) => run(shared, bus),
                    None => mark_unavailable(shared),
                });
            if spawned.is_err() {
                self.started.store(false, Ordering::Release);
                mark_unavailable(Arc::clone(&self.shared));
                return false;
            }
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// A read-only snapshot for the menu. No bus work happens here.
    pub(crate) fn snapshot(&self) -> PowerStatus {
        let state = lock(&self.shared);
        let mut status = state.published.clone();
        status.supported = self.enabled();
        status.loading = state.loading();
        status
    }

    /// Ask the worker for a fresh capability snapshot. User-initiated (when
    /// the system power page opens); no automatic polling or execution.
    pub(crate) fn probe(&self) {
        if !self.enabled() || !self.ensure_started() {
            return;
        }
        let mut state = lock(&self.shared);
        if state.shutdown {
            return;
        }
        if state.unavailable {
            // The worker could not create its runtime or bus client. Do not
            // leave the menu spinning on a request no thread will process.
            state.published.loading = false;
            state.published.capabilities =
                Some(Capabilities { actions: [Availability::Blocked(Blocked::LoginUnavailable); 4] });
            state.probe_seq = state.probe_done;
            return;
        }
        state.gate.refresh();
        state.probe_seq = state.probe_seq.wrapping_add(1);
        let generation = state.probe_seq;
        state.published.loading = true;
        state.published.outcome = None;
        // A newer probe replaces any older one that has not started yet.
        state.queued.retain(|job| !matches!(job, Job::Probe { .. }));
        state.queued.push_back(Job::Probe { generation });
        self.shared.1.notify_one();
    }

    /// Queue one confirmed action. Returns `false` when the action is not
    /// currently available, the snapshot is loading, or another action is in
    /// flight, so the caller cannot bypass the capability query or confirm.
    pub(crate) fn perform(&self, action: PowerAction) -> bool {
        if !self.enabled() || !self.ensure_started() {
            return false;
        }
        let mut state = lock(&self.shared);
        if state.shutdown || state.unavailable || state.published.in_flight.is_some() || state.loading() {
            return false;
        }
        if !state.gate.allowed() {
            return false;
        }
        let Some(capabilities) = state.published.capabilities else {
            return false;
        };
        if !capabilities.actions[action.index()].is_available() {
            return false;
        }
        state.published.in_flight = Some(action);
        state.published.outcome = None;
        state.queued.push_back(Job::Perform { action });
        self.shared.1.notify_one();
        true
    }

    pub(crate) fn clear_outcome(&self) {
        lock(&self.shared).published.outcome = None;
    }

    /// Bind the existing Odin sleep monitor. A prepare/lost notification
    /// invalidates queued and in-flight results; the next user probe refreshes
    /// the generation after wake.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn bind_resume(&self, input: crate::odin_resume::Input) {
        let mut state = lock(&self.shared);
        state.gate.resume = Some((input.clone(), input.stamp()));
    }

    #[cfg(test)]
    fn with_bus(bus: impl Bus + Send + 'static) -> Self {
        let monitor = Self {
            shared: Shared::default(),
            started: AtomicBool::new(true),
            injected: true,
        };
        let shared = Arc::clone(&monitor.shared);
        std::thread::Builder::new()
            .name("bp-system-power-test".into())
            .spawn(move || run(shared, bus))
            .expect("spawn test power worker");
        monitor
    }

    #[cfg(test)]
    fn set_paused(&self, paused: bool) {
        lock(&self.shared).gate.paused = paused;
    }
}

fn mark_unavailable(shared: Shared) {
    let mut state = lock(&shared);
    state.unavailable = true;
    state.queued.clear();
    state.published.in_flight = None;
    state.published.loading = false;
    state.published.capabilities =
        Some(Capabilities { actions: [Availability::Blocked(Blocked::LoginUnavailable); 4] });
    state.probe_seq = state.probe_done;
}

fn run(shared: Shared, mut bus: impl Bus) {
    loop {
        let job = {
            let mut state = lock(&shared);
            loop {
                if state.shutdown {
                    return;
                }
                if state.queued.is_empty() {
                    state = shared.1.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                if !state.gate.allowed() {
                    state.drop_stale();
                    state = shared.1.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
                    continue;
                }
                let Some(job) = state.queued.pop_front() else {
                    continue;
                };
                break job;
            }
        };
        let gate = Arc::clone(&shared);
        let allowed = move || {
            let state = gate.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.gate.allowed()
        };
        let result = execute(&mut bus, job, &allowed);
        let mut state = lock(&shared);
        if state.shutdown {
            return;
        }
        if !state.gate.allowed() {
            state.drop_stale();
            continue;
        }
        apply(&mut state, job, result);
    }
}

fn query(bus: &mut impl Bus) -> [Availability; 4] {
    let mut actions = [Availability::Blocked(Blocked::LoginUnavailable); 4];
    for (index, action) in ACTIONS.iter().enumerate() {
        actions[index] = bus.availability(*action);
    }
    actions
}

/// Execute one job. `allowed` is checked immediately before the bus write, so
/// a sleep notification that arrived while waiting cannot turn into a queued
/// action after wake. It is also checked around the probe.
fn execute(bus: &mut impl Bus, job: Job, allowed: &dyn Fn() -> bool) -> JobResult {
    match job {
        Job::Probe { generation } => {
            if !allowed() {
                return JobResult::Dropped;
            }
            let actions = query(bus);
            if !allowed() {
                return JobResult::Dropped;
            }
            JobResult::Probe { generation, actions }
        }
        Job::Perform { action } => {
            // Re-check immediately before sending. The earlier snapshot came
            // from a user confirmation that may now be stale.
            let availability = bus.availability(action);
            if !availability.is_available() {
                let blocked = match availability {
                    Availability::Blocked(blocked) => blocked,
                    _ => Blocked::Unknown,
                };
                let refreshed = Some(query(bus));
                return JobResult::Perform { action, result: Err(Failure::Blocked(blocked)), refreshed };
            }
            if !allowed() {
                return JobResult::Dropped;
            }
            match bus.perform(action) {
                Ok(()) => JobResult::Perform { action, result: Ok(()), refreshed: None },
                // A refusal is final for this attempt; the caller must confirm
                // again. Refresh causes so the UI stops offering an action the
                // system no longer permits.
                Err(failure) => {
                    let refreshed = Some(query(bus));
                    JobResult::Perform { action, result: Err(failure), refreshed }
                }
            }
        }
    }
}

fn apply(state: &mut State, job: Job, result: JobResult) {
    let _ = job;
    match result {
        JobResult::Dropped => {}
        JobResult::Probe { generation, actions } => {
            if generation == state.probe_seq {
                state.probe_done = generation;
                state.published.capabilities = Some(Capabilities { actions });
            }
            // If a newer probe is queued, keep `loading` true until it lands.
            state.published.loading = state.loading();
        }
        JobResult::Perform { action, result, refreshed } => {
            if let Some(actions) = refreshed {
                state.published.capabilities = Some(Capabilities { actions });
            }
            if state.published.in_flight == Some(action) {
                state.published.in_flight = None;
            }
            state.published.outcome = Some(match result {
                Ok(()) => Outcome::Accepted(action),
                Err(failure) => Outcome::Failed(action, failure),
            });
            state.published.loading = state.loading();
        }
    }
}

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use std::time::Duration;
    use tokio::runtime::Runtime;
    use zbus::{
        Connection, Proxy,
        connection::Builder as ConnectionBuilder,
        names::OwnedUniqueName,
        proxy::{Builder as ProxyBuilder, CacheProperties, MethodFlags},
        zvariant::{OwnedObjectPath, OwnedValue},
    };

    const BUS: &str = "org.freedesktop.DBus";
    const BUS_PATH: &str = "/org/freedesktop/DBus";
    const LOGIN: &str = "org.freedesktop.login1";
    const LOGIN_PATH: &str = "/org/freedesktop/login1";
    const MANAGER: &str = "org.freedesktop.login1.Manager";
    const SESSION: &str = "org.freedesktop.login1.Session";
    const PROPS: &str = "org.freedesktop.DBus.Properties";
    const SOCKET: &str = "unix:path=/run/dbus/system_bus_socket";
    const CONNECT_LIMIT: Duration = Duration::from_secs(4);
    const PROBE_LIMIT: Duration = Duration::from_secs(4);
    // Long enough for a polkit prompt, bounded so one stuck request cannot
    // block the worker forever.
    const ACTION_LIMIT: Duration = Duration::from_secs(60);

    /// The real logind client. It connects only to the fixed system bus
    /// socket with EXTERNAL auth, resolves and verifies logind's unique owner
    /// (UID 0, valid PID), and then addresses only that unique name. A missing
    /// logind is never auto-started by a query. The connection is dropped on
    /// transport failures and re-established for the next request.
    pub(super) struct LiveBus {
        runtime: Runtime,
        link: Option<(Connection, OwnedUniqueName)>,
    }

    impl LiveBus {
        pub(super) fn new() -> Option<Self> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            Some(Self { runtime, link: None })
        }

        fn connection(&mut self) -> Result<(Connection, OwnedUniqueName), Failure> {
            if let Some(link) = &self.link {
                return Ok(link.clone());
            }
            let link = self.runtime.block_on(open()).map_err(|failure| {
                self.link = None;
                failure
            })?;
            self.link = Some(link.clone());
            Ok(link)
        }
    }

    impl Bus for LiveBus {
        fn availability(&mut self, action: PowerAction) -> Availability {
            let result = (|| {
                let (connection, owner) = self.connection()?;
                self.runtime.block_on(within(PROBE_LIMIT, query_action(&connection, owner.as_str(), action)))
            })();
            match result {
                Ok(availability) => availability,
                Err(failure) => {
                    if matches!(failure, Failure::Blocked(Blocked::LoginUnavailable | Blocked::Timeout)) {
                        self.link = None;
                    }
                    availability_from_failure(action, failure)
                }
            }
        }

        fn perform(&mut self, action: PowerAction) -> Result<(), Failure> {
            let result = (|| {
                let (connection, owner) = self.connection()?;
                self.runtime.block_on(within(ACTION_LIMIT, perform_action(&connection, owner.as_str(), action)))
            })();
            if matches!(result, Err(Failure::Blocked(Blocked::LoginUnavailable | Blocked::Timeout))) {
                self.link = None;
            }
            result
        }
    }

    async fn within<T>(limit: Duration, future: impl std::future::Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
        match tokio::time::timeout(limit, future).await {
            Ok(result) => result,
            Err(_) => Err(Failure::Blocked(Blocked::Timeout)),
        }
    }

    fn classify(error: zbus::Error) -> Failure {
        match error {
            zbus::Error::MethodError(name, detail, _) => classify_error_name(name.as_str(), detail.as_deref()),
            zbus::Error::InputOutput(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                Failure::Blocked(Blocked::Timeout)
            }
            zbus::Error::InputOutput(_)
            | zbus::Error::Handshake(_)
            | zbus::Error::Address(_)
            | zbus::Error::InvalidReply
            | zbus::Error::MissingField
            | zbus::Error::MissingParameter(_) => Failure::Blocked(Blocked::LoginUnavailable),
            zbus::Error::Unsupported | zbus::Error::InterfaceNotFound => {
                Failure::Blocked(Blocked::Unsupported)
            }
            _ => Failure::Failed,
        }
    }

    fn verify_sender(reply: &zbus::Message, owner: &str) -> Result<(), Failure> {
        if reply.header().sender().map(|sender| sender.as_str()) == Some(owner) {
            Ok(())
        } else {
            Err(Failure::Blocked(Blocked::LoginUnavailable))
        }
    }

    async fn bus_call(connection: &Connection, method: &str, argument: &str) -> Result<zbus::Message, Failure> {
        let reply = connection
            .call_method(Some(BUS), BUS_PATH, Some(BUS), method, &argument)
            .await
            .map_err(classify)?;
        if reply.header().sender().map(|sender| sender.as_str()) != Some(BUS) {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        Ok(reply)
    }

    async fn open() -> Result<(Connection, OwnedUniqueName), Failure> {
        let builder = ConnectionBuilder::address(SOCKET)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?
            .auth_mechanism(zbus::AuthMechanism::External);
        let connection = within(CONNECT_LIMIT, async {
            builder.build().await.map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;

        let owner: OwnedUniqueName = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetNameOwner", LOGIN).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if !owner.as_str().starts_with(':') {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        let uid: u32 = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetConnectionUnixUser", owner.as_str()).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if uid != 0 {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        let pid: u32 = within(CONNECT_LIMIT, async {
            let reply = bus_call(&connection, "GetConnectionUnixProcessID", owner.as_str()).await?;
            reply.body().deserialize().map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))
        })
        .await?;
        if pid == 0 || pid > i32::MAX as u32 {
            return Err(Failure::Blocked(Blocked::LoginUnavailable));
        }
        Ok((connection, owner))
    }

    async fn query_action(connection: &Connection, owner: &str, action: PowerAction) -> Result<Availability, Failure> {
        match action {
            PowerAction::Lock => lock_availability(connection, owner, std::process::id()).await,
            PowerAction::Sleep => can(connection, owner, "CanSuspend").await.map(|value| capability_from_str(&value)),
            PowerAction::Restart => can(connection, owner, "CanReboot").await.map(|value| capability_from_str(&value)),
            PowerAction::ShutDown => can(connection, owner, "CanPowerOff").await.map(|value| capability_from_str(&value)),
        }
    }

    async fn perform_action(connection: &Connection, owner: &str, action: PowerAction) -> Result<(), Failure> {
        match action {
            PowerAction::Lock => lock_session(connection, owner, std::process::id()).await,
            PowerAction::Sleep => interactive_power(connection, owner, "Suspend").await,
            PowerAction::Restart => interactive_power(connection, owner, "Reboot").await,
            PowerAction::ShutDown => interactive_power(connection, owner, "PowerOff").await,
        }
    }

    async fn can(connection: &Connection, owner: &str, method: &str) -> Result<String, Failure> {
        let reply = connection
            .call_method(Some(owner), LOGIN_PATH, Some(MANAGER), method, &())
            .await
            .map_err(classify)?;
        verify_sender(&reply, owner)?;
        reply.body().deserialize().map_err(|_| Failure::Failed)
    }

    async fn get_session(connection: &Connection, owner: &str, pid: u32) -> Result<OwnedObjectPath, Failure> {
        let reply = connection
            .call_method(Some(owner), LOGIN_PATH, Some(MANAGER), "GetSessionByPID", &(pid,))
            .await
            .map_err(classify)?;
        verify_sender(&reply, owner)?;
        reply.body().deserialize().map_err(|_| Failure::Failed)
    }

    async fn lock_availability(connection: &Connection, owner: &str, pid: u32) -> Result<Availability, Failure> {
        let session = get_session(connection, owner, pid).await?;
        let reply = connection
            .call_method(Some(owner), session.as_str(), Some(PROPS), "Get", &(SESSION, "CanLock"))
            .await
            .map_err(classify)?;
        verify_sender(&reply, owner)?;
        let value: OwnedValue = reply.body().deserialize().map_err(|_| Failure::Failed)?;
        let can_lock = bool::try_from(value).map_err(|_| Failure::Failed)?;
        Ok(if can_lock {
            Availability::Ready
        } else {
            Availability::Blocked(Blocked::LockUnsupported)
        })
    }

    async fn lock_session(connection: &Connection, owner: &str, pid: u32) -> Result<(), Failure> {
        let session = get_session(connection, owner, pid).await?;
        let reply = connection
            .call_method(Some(owner), session.as_str(), Some(SESSION), "Lock", &())
            .await
            .map_err(classify)?;
        verify_sender(&reply, owner)
    }

    async fn interactive_power(connection: &Connection, owner: &str, method: &str) -> Result<(), Failure> {
        let proxy: Proxy<'_> = ProxyBuilder::new(connection)
            .destination(owner)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?
            .path(LOGIN_PATH)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?
            .interface(MANAGER)
            .map_err(|_| Failure::Blocked(Blocked::LoginUnavailable))?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(classify)?;
        // `interactive=true` plus AllowInteractiveAuth lets polkit ask through
        // its normal agent. No inhibitor-ignore flags and no bypass.
        proxy
            .call_with_flags::<_, _, ()>(method, MethodFlags::AllowInteractiveAuth.into(), &(true,))
            .await
            .map_err(classify)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    struct FakeInner {
        actions: [Availability; 4],
        result: Result<(), Failure>,
        availability_calls: usize,
        perform_calls: usize,
        started: Option<Sender<()>>,
        release: Option<Receiver<()>>,
    }

    impl Default for FakeInner {
        fn default() -> Self {
            Self {
                actions: [Availability::Blocked(Blocked::LoginUnavailable); 4],
                result: Ok(()),
                availability_calls: 0,
                perform_calls: 0,
                started: None,
                release: None,
            }
        }
    }

    #[derive(Clone, Default)]
    struct Fake {
        inner: Arc<Mutex<FakeInner>>,
    }

    impl Fake {
        fn ready() -> Self {
            Self::with([Availability::Ready; 4])
        }

        fn with(actions: [Availability; 4]) -> Self {
            let fake = Self::default();
            fake.inner.lock().unwrap().actions = actions;
            fake
        }

        fn inside<R>(&self, f: impl FnOnce(&mut FakeInner) -> R) -> R {
            f(&mut self.inner.lock().unwrap())
        }

        fn block_perform(&self) -> (Receiver<()>, Sender<()>) {
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            self.inside(|inner| {
                inner.started = Some(started_tx);
                inner.release = Some(release_rx);
            });
            (started_rx, release_tx)
        }
    }

    impl Bus for Fake {
        fn availability(&mut self, action: PowerAction) -> Availability {
            let mut inner = self.inner.lock().unwrap();
            inner.availability_calls += 1;
            inner.actions[action.index()]
        }

        fn perform(&mut self, _action: PowerAction) -> Result<(), Failure> {
            let (started, release, result) = {
                let mut inner = self.inner.lock().unwrap();
                inner.perform_calls += 1;
                (inner.started.take(), inner.release.take(), inner.result)
            };
            if let Some(started) = started {
                let _ = started.send(());
            }
            if let Some(release) = release {
                let _ = release.recv();
            }
            result
        }
    }

    fn wait_for(monitor: &PowerMonitor, what: &str, mut ready: impl FnMut(&PowerStatus) -> bool) -> PowerStatus {
        let start = Instant::now();
        loop {
            let status = monitor.snapshot();
            if ready(&status) {
                return status;
            }
            assert!(start.elapsed() < Duration::from_secs(3), "timed out waiting for {what}: {status:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn loaded(monitor: &PowerMonitor) -> PowerStatus {
        wait_for(monitor, "capabilities", |status| !status.loading && status.capabilities.is_some())
    }

    #[test]
    fn capability_strings_cover_logind_states() {
        assert_eq!(capability_from_str("yes"), Availability::Ready);
        assert_eq!(capability_from_str("challenge"), Availability::Challenge);
        assert_eq!(capability_from_str("no"), Availability::Blocked(Blocked::NotPermitted));
        assert_eq!(capability_from_str("na"), Availability::Blocked(Blocked::Unsupported));
        for inhibited in ["inhibited", "inhibitor-blocked", "challenge-inhibitor-blocked"] {
            assert_eq!(capability_from_str(inhibited), Availability::Blocked(Blocked::Inhibited), "{inhibited}");
        }
        // Unknown replies are never treated as permission.
        for unknown in ["", "maybe", "yes!"] {
            assert_eq!(capability_from_str(unknown), Availability::Blocked(Blocked::Unknown), "{unknown:?}");
        }
    }

    #[test]
    fn authorization_and_transport_errors_keep_their_cause() {
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.InteractiveAuthorizationRequired", None),
            Failure::AuthorizationRequired
        );
        assert_eq!(
            classify_error_name("org.freedesktop.PolicyKit1.Error.Cancelled", None),
            Failure::AuthorizationCancelled
        );
        assert_eq!(
            classify_error_name("org.freedesktop.PolicyKit1.Error.NotAuthorized", None),
            Failure::NotAuthorized
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.AccessDenied", Some("Operation not permitted")),
            Failure::NotAuthorized
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.AccessDenied", Some("Operation inhibited by a game")),
            Failure::Blocked(Blocked::Inhibited)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.login1.NoSuchSession", None),
            Failure::Blocked(Blocked::NoSession)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.ServiceUnknown", None),
            Failure::Blocked(Blocked::LoginUnavailable)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.UnknownProperty", None),
            Failure::Blocked(Blocked::Unsupported)
        );
        // Older logind may describe a missing CanLock property in the detail.
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.Failed", Some("Unknown property CanLock")),
            Failure::Blocked(Blocked::Unsupported)
        );
        assert_eq!(
            classify_error_name("org.freedesktop.DBus.Error.NoReply", None),
            Failure::Blocked(Blocked::LoginUnavailable)
        );
        assert_eq!(classify_error_name("org.example.Other", Some("boom")), Failure::Failed);
    }

    #[test]
    fn capability_query_failures_are_never_reported_as_ready() {
        assert_eq!(
            availability_from_failure(PowerAction::Lock, Failure::Blocked(Blocked::Unsupported)),
            Availability::Blocked(Blocked::LockUnsupported)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Sleep, Failure::Blocked(Blocked::Unsupported)),
            Availability::Blocked(Blocked::Unsupported)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Restart, Failure::AuthorizationRequired),
            Availability::Blocked(Blocked::NotPermitted)
        );
        assert_eq!(
            availability_from_failure(PowerAction::ShutDown, Failure::Failed),
            Availability::Blocked(Blocked::Unknown)
        );
        assert_eq!(
            availability_from_failure(PowerAction::Sleep, Failure::Blocked(Blocked::Timeout)),
            Availability::Blocked(Blocked::Timeout)
        );
    }

    #[test]
    fn confirmation_requires_a_loaded_idle_snapshot() {
        let mut status = PowerStatus::default();
        assert_eq!(status.confirm_availability(PowerAction::Lock), None);
        status.supported = true;
        status.capabilities = Some(Capabilities {
            actions: [
                Availability::Ready,
                Availability::Challenge,
                Availability::Blocked(Blocked::NotPermitted),
                Availability::Ready,
            ],
        });
        assert_eq!(status.confirm_availability(PowerAction::Lock), Some(Availability::Ready));
        assert_eq!(
            status.confirm_availability(PowerAction::Restart),
            Some(Availability::Blocked(Blocked::NotPermitted))
        );
        status.loading = true;
        assert_eq!(status.confirm_availability(PowerAction::Lock), None);
        status.loading = false;
        status.in_flight = Some(PowerAction::Sleep);
        assert_eq!(status.confirm_availability(PowerAction::Lock), None);
    }

    #[test]
    fn probe_publishes_capabilities_and_only_available_actions_run() {
        let fake = Fake::with([
            Availability::Ready,
            Availability::Challenge,
            Availability::Blocked(Blocked::NotPermitted),
            Availability::Blocked(Blocked::Inhibited),
        ]);
        let monitor = PowerMonitor::with_bus(fake.clone());
        assert!(monitor.snapshot().supported);
        monitor.probe();
        let status = loaded(&monitor);
        let actions = status.capabilities.unwrap().actions;
        assert_eq!(actions[0], Availability::Ready);
        assert_eq!(actions[1], Availability::Challenge);
        assert!(!status.loading && status.in_flight.is_none() && status.outcome.is_none());

        assert!(monitor.perform(PowerAction::Sleep));
        let status = wait_for(&monitor, "sleep accepted", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Accepted(PowerAction::Sleep)));
        assert!(status.in_flight.is_none());
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        // Unavailable actions cannot be submitted, even directly.
        assert!(!monitor.perform(PowerAction::Restart));
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
    }

    #[test]
    fn perform_requires_a_loaded_available_snapshot() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        // No probe yet: nothing is offered.
        assert!(!monitor.perform(PowerAction::Restart));
        monitor.probe();
        let status = loaded(&monitor);
        assert_eq!(status.capabilities.unwrap().actions[0], Availability::Ready);
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn authorization_denial_names_the_cause_and_is_not_retried() {
        for failure in [
            Failure::AuthorizationRequired,
            Failure::AuthorizationCancelled,
            Failure::NotAuthorized,
            Failure::Failed,
        ] {
            let fake = Fake::ready();
            fake.inside(|inner| inner.result = Err(failure));
            let monitor = PowerMonitor::with_bus(fake.clone());
            monitor.probe();
            loaded(&monitor);
            assert!(monitor.perform(PowerAction::Restart));
            let status = wait_for(&monitor, "refusal", |status| status.outcome.is_some());
            assert_eq!(status.outcome, Some(Outcome::Failed(PowerAction::Restart, failure)));
            assert!(status.in_flight.is_none());
            // No automatic retry, even after the worker is idle again.
            std::thread::sleep(Duration::from_millis(30));
            assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
            assert!(status.capabilities.is_some());
        }
    }

    #[test]
    fn stale_confirmation_is_blocked_by_preflight_and_refreshes_causes() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        // The user still sees Restart as available, but the system now says no.
        fake.inside(|inner| inner.actions[PowerAction::Restart.index()] = Availability::Blocked(Blocked::NotPermitted));
        assert!(monitor.perform(PowerAction::Restart));
        let status = wait_for(&monitor, "preflight refusal", |status| status.outcome.is_some());
        assert_eq!(
            status.outcome,
            Some(Outcome::Failed(PowerAction::Restart, Failure::Blocked(Blocked::NotPermitted)))
        );
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
        let actions = status.capabilities.unwrap().actions;
        assert_eq!(actions[PowerAction::Restart.index()], Availability::Blocked(Blocked::NotPermitted));
    }

    #[test]
    fn worker_startup_failure_is_reported_without_a_hanging_probe() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        mark_unavailable(Arc::clone(&monitor.shared));
        monitor.probe();
        let status = monitor.snapshot();
        assert!(!status.loading);
        assert_eq!(
            status.capabilities.unwrap().actions,
            [Availability::Blocked(Blocked::LoginUnavailable); 4]
        );
        assert!(!monitor.perform(PowerAction::Restart));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);
    }

    #[test]
    fn sleep_before_queued_probe_skips_the_bus_until_a_fresh_probe() {
        let fake = Fake::ready();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.set_paused(true);
        monitor.probe();
        let status = wait_for(&monitor, "paused probe dropped", |status| !status.loading);
        assert!(status.capabilities.is_none());
        assert_eq!(fake.inside(|inner| inner.availability_calls), 0);
        assert_eq!(fake.inside(|inner| inner.perform_calls), 0);

        monitor.set_paused(false);
        monitor.probe();
        let status = loaded(&monitor);
        assert_eq!(status.capabilities.unwrap().actions[0], Availability::Ready);
        assert!(fake.inside(|inner| inner.availability_calls) > 0);
    }

    #[test]
    fn sleep_during_action_drops_the_result_without_a_retry() {
        let fake = Fake::ready();
        let (started, release) = fake.block_perform();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::ShutDown));
        started.recv_timeout(Duration::from_secs(2)).expect("worker reached perform");
        monitor.set_paused(true);
        release.send(()).unwrap();
        let status = wait_for(&monitor, "stale result dropped", |status| status.in_flight.is_none());
        assert_eq!(status.outcome, None);
        assert!(status.capabilities.is_some());
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);

        monitor.set_paused(false);
        monitor.probe();
        loaded(&monitor);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1, "no automatic retry after wake");
    }

    #[test]
    fn duplicate_requests_are_rejected_while_one_is_in_flight() {
        let fake = Fake::ready();
        let (started, release) = fake.block_perform();
        let monitor = PowerMonitor::with_bus(fake.clone());
        monitor.probe();
        loaded(&monitor);
        assert!(monitor.perform(PowerAction::Restart));
        started.recv_timeout(Duration::from_secs(2)).expect("worker reached perform");
        assert!(!monitor.perform(PowerAction::Restart));
        assert!(!monitor.perform(PowerAction::ShutDown));
        assert_eq!(fake.inside(|inner| inner.perform_calls), 1);
        release.send(()).unwrap();
        let status = wait_for(&monitor, "accepted", |status| status.outcome.is_some());
        assert_eq!(status.outcome, Some(Outcome::Accepted(PowerAction::Restart)));
    }
}
