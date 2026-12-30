//! The app's side of the pipe that games with our steamclient DLL talk to
//! (see `crates/steamclient`).
//!
//! [`Server`] accepts connections on a per-run pipe name (Windows), or on a
//! loopback TCP port elsewhere: games running with Proton reach it through
//! Wine's sockets (see `launch::linux`). Every request
//! carries the token Aurora gave that launch; known tokens become a
//! [`Call`] for the online loop in `session.rs`, which answers from its own
//! state and the CM connection (helpers below: user stats, storing stats,
//! rich presence, player counts).

#[path = "../../steamclient/src/protocol.rs"]
pub mod protocol;
#[cfg(all(target_os="linux",any(target_arch="aarch64",test)))]
#[path="../../steamclient/src/native_right_wire.rs"]
mod right_wire;
#[cfg(all(target_os="linux",any(target_arch="aarch64",test)))]
#[path="ipc_native_right_transport.rs"]
mod right_transport;
#[cfg(all(target_os="linux",target_arch="aarch64"))]
#[path="ipc_native_right.rs"]
mod native_right;

use crate::text_request::{TextRequestKey, TextRequests};
use model::AppId;
use net::Connection;
use protocol::{Achievement, GameEvent, Reply, Request, Stat, Stats};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// A game's request, for the online loop to answer through `reply`.
pub struct Call {
    pub app_id: AppId,
    pub token: String,
    pub pid: u32,
    pub req: Request,
    pub reply: oneshot::Sender<Reply>,
}

/// A token owns this watch sender through its slot. Removing the slot (or
/// dropping the server) wakes every existing waiter, without polling a timer.
pub(crate) type LaunchLease = (AppId, tokio::sync::watch::Receiver<()>);

/// Only hand a still-live call to the session. In particular, an old Hello
/// already queued before forget() must not be dispatched to a new session.
pub struct LiveCalls {
    rx: mpsc::UnboundedReceiver<Call>,
    tokens: Tokens,
}

impl LiveCalls {
    pub async fn recv(&mut self) -> Option<Call> {
        while let Some(call) = self.rx.recv().await {
            if self.tokens.lock().unwrap().get(&call.token).is_some_and(|s| s.app_id == call.app_id)
                && !call.reply.is_closed()
            {
                return Some(call);
            }
            let _ = call.reply.send(retired_reply());
        }
        None
    }
}

fn retired_reply() -> Reply {
    Reply::Err { message: "unknown launch".into() }
}

pub struct Server {
    name: String,
    tokens: Tokens,
    task: Option<tokio::task::AbortHandle>,
}

/// One running launch: its game and the events waiting for its next Poll.
struct Slot {
    app_id: AppId,
    invite_lobby: crate::invite_receipt::LobbySeat,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    native_reading: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    native_read_launch: bool,
    events: std::collections::VecDeque<(u128, GameEvent)>,
    text: TextRequests<(u128, GameEvent)>,
    next_event: u128,
    lifetime: tokio::sync::watch::Sender<()>,
    // Every polling process rechecks its own mailbox; subscribing under the slot
    // lock prevents losing a targeted completion between checking and waiting.
    notify: tokio::sync::watch::Sender<()>,
}

impl Slot {
    fn new(app_id: AppId) -> Self {
        Self {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            native_reading:Default::default(),
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            native_read_launch:false,
            app_id, invite_lobby: Default::default(), events: Default::default(), text: Default::default(), next_event: 0,
            notify: tokio::sync::watch::channel(()).0,
            lifetime: tokio::sync::watch::channel(()).0,
        }
    }

    fn lease(&self) -> LaunchLease {
        (self.app_id, self.lifetime.subscribe())
    }

    fn push_launch_event(&mut self, event: GameEvent) -> bool {
        // Keyboard completions must go through the current process-bound mailbox.
        if self.events.len() >= 4096 || matches!(event,
            GameEvent::GamepadTextInputDismissed { .. } | GameEvent::FloatingGamepadTextInputDismissed { .. })
        {
            return false;
        }
        self.events.push_back((self.next_event, event));
        self.next_event += 1;
        self.notify.send_replace(());
        true
    }

    fn take_events(&mut self, launch: &str, pid: u32) -> Vec<GameEvent> {
        let targeted = self.text.take_ready(self.app_id, launch, pid);
        let mut events: Vec<_> = self.events.drain(..).collect();
        if !targeted.is_empty() {
            events.extend(targeted);
            // Preserve the pre-existing order between keyboard/overlay callbacks.
            events.sort_unstable_by_key(|(order, _)| *order);
        }
        events.into_iter().map(|(_, event)| event).collect()
    }
}

type Tokens = Arc<Mutex<HashMap<String, Slot>>>;

impl Drop for Server {
    fn drop(&mut self) {
        // Accepted pipe/TCP handlers are separate tasks from the listener.
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

/// Generate `bytes * 2` lowercase hex characters from the OS CSPRNG.
pub fn os_random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    #[cfg(windows)]
    {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn SystemFunction036(buf: *mut u8, len: u32) -> u8;
        }
        let len = u32::try_from(buf.len()).expect("os_random_hex length overflows u32");
        // SAFETY: RtlGenRandom (`SystemFunction036`) fills `len` bytes with CSPRNG entropy.
        assert!(unsafe { SystemFunction036(buf.as_mut_ptr(), len) } != 0, "OS CSPRNG unavailable");
    }
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut f = std::fs::File::open("/dev/urandom").expect("OS CSPRNG unavailable");
        f.read_exact(&mut buf).expect("OS CSPRNG unavailable");
    }
    #[cfg(not(any(windows, unix)))]
    compile_error!("os_random_hex requires Windows or Unix OS CSPRNG");
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 128-bit cryptographically random hex token from the OS CSPRNG.
fn random_hex() -> String {
    os_random_hex(16)
}

impl Server {
    /// Start listening. Must run inside the tokio runtime.
    pub fn start() -> (Server, LiveCalls) {
        let tokens: Tokens = Arc::default();
        let (tx, rx) = mpsc::unbounded_channel();
        // Also the in-game overlay's pipe, which checks the same launch tokens.
        #[cfg(windows)]
        let name = format!(r"\\.\pipe\steaminrust-{}-{}", std::process::id(), &random_hex()[..12]);
        #[cfg(windows)]
        let task = {
            let t = tokens.clone();
            let overlay = crate::ingame::accept(name.clone(), move |token| t.lock().unwrap().get(token).map(Slot::lease));
            let games = accept(name.clone(), tokens.clone(), tx);
            Some(tokio::spawn(async move { tokio::join!(games, overlay) }).abort_handle())
        };
        // Loopback only; the launch token keeps other local programs out.
        // A second port takes the in-game overlay's connections; games get
        // both as `tcp:127.0.0.1:<ipc port>/<overlay port>`.
        #[cfg(not(windows))]
        let (name, task) = {
            let bind = || {
                std::net::TcpListener::bind(("127.0.0.1", 0)).and_then(|l| {
                    l.set_nonblocking(true)?;
                    let addr = l.local_addr()?;
                    Ok((tokio::net::TcpListener::from_std(l)?, addr))
                })
            };
            match (bind(), bind()) {
                (Ok((listener, addr)), overlay) => {
                    let t = tokens.clone();
                    let (suffix, overlay) = match overlay {
                        Ok((l, a)) => (format!("/{}", a.port()), Some(crate::ingame::accept_tcp(l, move |token| t.lock().unwrap().get(token).map(Slot::lease)))),
                        Err(e) => {
                            tracing::warn!("overlay socket: {e}");
                            (String::new(), None)
                        }
                    };
                    let games = accept_tcp(listener, tokens.clone(), tx);
                    let task = tokio::spawn(async move {
                        match overlay {
                            Some(o) => {
                                tokio::join!(games, o);
                            }
                            None => games.await,
                        }
                    });
                    (format!("tcp:{addr}{suffix}"), Some(task.abort_handle()))
                }
                (Err(e), _) => {
                    tracing::warn!("steamclient socket: {e}");
                    (String::new(), None)
                }
            }
        };
        let calls = LiveCalls { rx, tokens: tokens.clone() };
        (Server { name, tokens, task }, calls)
    }

    /// A new token for a game about to start.
    pub fn register(&self, app_id: AppId) -> String {
        let token = random_hex();
        self.tokens.lock().unwrap().insert(token.clone(), Slot::new(app_id));
        token
    }

    /// Loopback TCP port listening for in-game overlay connections (Linux).
    #[cfg(not(windows))]
    pub fn overlay_port(&self) -> Option<u16> {
        self.name.split_once('/')?.1.parse().ok()
    }

    /// Queue an event for every running copy of `app_id`.
    pub fn push(&self, app_id: AppId, event: GameEvent) {
        for slot in self.tokens.lock().unwrap().values_mut().filter(|s| s.app_id == app_id) {
            slot.push_launch_event(event.clone());
        }
    }

    /// Queue an event for one launch only.
    pub fn push_to(&self, token: &str, event: GameEvent) {
        if let Some(slot) = self.tokens.lock().unwrap().get_mut(token) {
            slot.push_launch_event(event);
        }
    }

    pub(crate) fn begin_text(&self, key: TextRequestKey, floating: bool) -> bool {
        let mut slots = self.tokens.lock().unwrap();
        let Some(slot) = slots.get_mut(&key.token).filter(|slot| slot.app_id == key.app_id) else {
            return false;
        };
        slot.text.begin(key, floating)
    }

    pub(crate) fn dismiss_text(&self, key: &TextRequestKey) -> bool {
        self.tokens.lock().unwrap().get_mut(&key.token)
            .is_some_and(|slot| slot.app_id == key.app_id && slot.text.dismiss(key))
    }

    pub(crate) fn complete_text(&self, key: &TextRequestKey, floating: bool, event: GameEvent) {
        if let Some(slot) = self.tokens.lock().unwrap().get_mut(&key.token)
            && slot.app_id == key.app_id && slot.text.complete(key, floating, (slot.next_event, event))
        {
            slot.next_event += 1;
            slot.notify.send_replace(());
        }
    }

    /// Never broadcast a friend join to other copies or attached tools.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn try_join(&self, token: &str, app: AppId, event: GameEvent) -> bool {
        let Ok(mut tokens) = self.tokens.lock() else { return false };
        let Some(slot) = tokens.get_mut(token) else { return false };
        slot.app_id == app && slot.push_launch_event(event)
    }

    // Private observation only. A newly registered launch always owns a
    // separate volatile lobby seat, regardless of the same AppId/PID/lobby.
    pub(crate) fn begin_invite_lobby_change(&self, token: &str, context: crate::invite_receipt::LobbyContext)
        -> Option<crate::invite_receipt::LobbyChange> {
        let slots = self.tokens.lock().ok()?;
        let slot = slots.get(token).filter(|s| s.app_id == context.app)?;
        slot.invite_lobby.begin(context)
    }

    pub(crate) fn revoke_invite_lobby(&self, token: &str, app: AppId) {
        if let Ok(slots) = self.tokens.lock() {
            if let Some(slot) = slots.get(token).filter(|s| s.app_id == app) {
                slot.invite_lobby.revoke();
            }
        }
    }

    pub(crate) fn revoke_matching_invite_lobby(&self, token: &str,
        context: crate::invite_receipt::LobbyContext, lobby: u64) {
        if let Ok(slots) = self.tokens.lock() {
            if let Some(slot) = slots.get(token).filter(|s| s.app_id == context.app) {
                slot.invite_lobby.revoke_matching(context, lobby);
            }
        }
    }

    pub(crate) fn invite_lobby_witness(&self, token: &str, context: crate::invite_receipt::LobbyContext,
        lobby: u64) -> Option<crate::invite_receipt::LobbyWitness> {
        let slots = self.tokens.lock().ok()?;
        let slot = slots.get(token).filter(|s| s.app_id == context.app)?;
        slot.invite_lobby.witness(context, lobby)
    }

    /// Games running right now (for routing Steam's pushes).
    pub fn running_apps(&self) -> Vec<AppId> {
        let mut apps: Vec<AppId> = self.tokens.lock().unwrap().values().map(|s| s.app_id).collect();
        apps.sort_unstable();
        apps.dedup();
        apps
    }

    pub fn forget(&self, token: &str) {
        self.tokens.lock().unwrap().remove(token);
    }

    /// Value for the game's `STEAMINRUST_IPC` variable.
    pub fn env_value(&self, token: &str) -> String {
        format!("{}|{}", self.name, token)
    }
}

const MAX_CONCURRENT_IPC: usize = 64;

#[cfg(windows)]
async fn accept(name: String, tokens: Tokens, tx: mpsc::UnboundedSender<Call>) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_IPC));
    let mut first = true;
    loop {
        let server = match ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(&name) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("steamclient pipe {name}: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        first = false;
        if server.connect().await.is_err() {
            continue;
        }
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            tracing::warn!("steamclient pipe: too many concurrent connections");
            continue;
        };
        let (tokens, tx) = (tokens.clone(), tx.clone());
        tokio::spawn(async move {
            let _permit = permit;
            serve_one(server, tokens, tx).await;
        });
    }
}

#[cfg(not(windows))]
async fn accept_tcp(listener: tokio::net::TcpListener, tokens: Tokens, tx: mpsc::UnboundedSender<Call>) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_IPC));
    loop {
        match listener.accept().await {
            Ok((stream, peer)) if peer.ip().is_loopback() => {
                let _ = stream.set_nodelay(true);
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    tracing::warn!("steamclient socket: too many concurrent connections");
                    continue;
                };
                let (tokens, tx) = (tokens.clone(), tx.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    serve_one(stream, tokens, tx).await;
                });
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("steamclient socket: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

async fn serve_one<S>(pipe: S, tokens: Tokens, tx: mpsc::UnboundedSender<Call>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (r, mut w) = tokio::io::split(pipe);
    let mut line = String::new();
    let mut reader = BufReader::new(r).take(1 << 20);
    let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await;
    let reply = match (read, serde_json::from_str::<protocol::Envelope>(line.trim())) {
        (Ok(Ok(_)), Ok(env)) => {
            let lease = tokens.lock().unwrap().get(&env.token).map(Slot::lease);
            match lease {
                None => retired_reply(),
                Some((_, lifetime)) if matches!(env.req, Request::Poll) => {
                    let events = poll(&tokens, &env.token, env.pid).await;
                    if lifetime.has_changed().is_err() { retired_reply() } else { Reply::Events { events } }
                }
                Some((app_id, mut lifetime)) => {
                    let is_hello = matches!(env.req, Request::Hello);
                    let pid = env.pid;
                    let (rtx, rrx) = oneshot::channel();
                    // Workshop downloads can take long (big levels); the rest answer quickly.
                    let wait = if matches!(env.req, Request::UgcDownload { .. }) { Duration::from_secs(3600) } else { Duration::from_secs(40) };
                    let _ = tx.send(Call { app_id, token: env.token, pid, req: env.req, reply: rtx });
                    let reply = tokio::select! {
                        biased;
                        _ = lifetime.changed() => retired_reply(),
                        result = tokio::time::timeout(wait, rrx) => match result {
                            Ok(Ok(r)) if lifetime.has_changed().is_ok() => r,
                            Ok(Ok(_)) => retired_reply(),
                            _ => Reply::Err { message: "Aurora didn't answer".into() },
                        },
                    };
                    if is_hello {
                        let mode = if cfg!(windows) { "pipe" } else { "loopback-tcp" };
                        match &reply {
                            Reply::Hello(_) => {
                                tracing::info!(app_id, mode, pid, "steamclient Request::Hello attached");
                            }
                            Reply::Err { message } => {
                                tracing::warn!(app_id, mode, pid, error = %message, "steamclient Request::Hello rejected");
                            }
                            _ => {
                                tracing::info!(app_id, mode, pid, "steamclient Request::Hello answered");
                            }
                        }
                    }
                    reply
                }
            }
        }
        _ => Reply::Err { message: "bad request".into() },
    };
    if let Ok(mut out) = serde_json::to_string(&reply) {
        out.push('\n');
        let _ = w.write_all(out.as_bytes()).await;
        let _ = w.flush().await;
    }
}

/// Hand over queued events, waiting up to 20 s for the first one.
async fn poll(tokens: &Tokens, token: &str, pid: u32) -> Vec<GameEvent> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let mut wake = {
            let mut t = tokens.lock().unwrap();
            let Some(slot) = t.get_mut(token) else { return Vec::new() };
            let events = slot.take_events(token, pid);
            if !events.is_empty() {
                return events;
            }
            slot.notify.subscribe()
        };
        if !matches!(tokio::time::timeout_at(deadline, wake.changed()).await, Ok(Ok(()))) {
            return Vec::new();
        }
    }
}

// ---------------------------------------------------------- user stats

/// Steam's user-stats messages (steammessages_clientserver_userstats.proto),
/// written out here because that .proto isn't vendored.
mod msg {
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetUserStats {
        #[prost(fixed64, optional, tag = "1")]
        pub game_id: Option<u64>,
        #[prost(uint32, optional, tag = "2")]
        pub crc_stats: Option<u32>,
        #[prost(int32, optional, tag = "3")]
        pub schema_local_version: Option<i32>,
        #[prost(fixed64, optional, tag = "4")]
        pub steam_id_for_user: Option<u64>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct StatValue {
        #[prost(uint32, optional, tag = "1")]
        pub stat_id: Option<u32>,
        #[prost(uint32, optional, tag = "2")]
        pub stat_value: Option<u32>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct AchievementBlock {
        #[prost(uint32, optional, tag = "1")]
        pub achievement_id: Option<u32>,
        #[prost(fixed32, repeated, packed = "false", tag = "2")]
        pub unlock_time: Vec<u32>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetUserStatsResponse {
        #[prost(fixed64, optional, tag = "1")]
        pub game_id: Option<u64>,
        #[prost(int32, optional, tag = "2")]
        pub eresult: Option<i32>,
        #[prost(uint32, optional, tag = "3")]
        pub crc_stats: Option<u32>,
        #[prost(bytes = "vec", optional, tag = "4")]
        pub schema: Option<Vec<u8>>,
        #[prost(message, repeated, tag = "5")]
        pub stats: Vec<StatValue>,
        #[prost(message, repeated, tag = "6")]
        pub achievement_blocks: Vec<AchievementBlock>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct StoreUserStats2 {
        #[prost(fixed64, optional, tag = "1")]
        pub game_id: Option<u64>,
        #[prost(fixed64, optional, tag = "2")]
        pub settor_steam_id: Option<u64>,
        #[prost(fixed64, optional, tag = "3")]
        pub settee_steam_id: Option<u64>,
        #[prost(uint32, optional, tag = "4")]
        pub crc_stats: Option<u32>,
        #[prost(bool, optional, tag = "5")]
        pub explicit_reset: Option<bool>,
        #[prost(message, repeated, tag = "6")]
        pub stats: Vec<StatValue>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct StoreUserStatsResponse {
        #[prost(fixed64, optional, tag = "1")]
        pub game_id: Option<u64>,
        #[prost(int32, optional, tag = "2")]
        pub eresult: Option<i32>,
        #[prost(uint32, optional, tag = "3")]
        pub crc_stats: Option<u32>,
        #[prost(message, repeated, tag = "4")]
        pub stats_failed_validation: Vec<StatValue>,
        #[prost(bool, optional, tag = "5")]
        pub stats_out_of_date: Option<bool>,
    }
}

const EMSG_GET_USER_STATS: u32 = 818;
const EMSG_STORE_USER_STATS2: u32 = 5466;
// A job id identifies the request, not the protobuf schema. Several Steam
// replies start with the same field tags and can otherwise decode as success.
const EMSG_GET_USER_STATS_RESPONSE: u32 = 819;
const EMSG_STORE_USER_STATS_RESPONSE: u32 = 821;
const EMSG_LBS_SET_SCORE_RESPONSE: u32 = 5415;
const EMSG_LBS_FIND_OR_CREATE_RESPONSE: u32 = 5417;
const EMSG_LBS_GET_ENTRIES_RESPONSE: u32 = 5419;

fn scoped_stats_body<M: prost::Message + Default>(packet: &net::Packet, app: AppId, kind: u32) -> net::Result<M> {
    if packet.emsg != kind || packet.header.routing_appid.is_some_and(|id| id != 0 && id != app) {
        return Err(net::Error::EResult(net::eresult::FAIL, "unexpected stats response type or app".into()));
    }
    if let Some(code) = packet.header.eresult.filter(|&code| code != net::eresult::OK) {
        return Err(net::Error::EResult(code, "stats response header".into()));
    }
    packet.body()
}
const EMSG_RICH_PRESENCE_UPLOAD: u32 = 7501;
const EMSG_CURRENT_PLAYERS: u32 = 5592;

/// A user's stats and achievements for a game, with names from the game's
/// schema. `language` is Steam's name ("english") for display strings.
pub async fn user_stats(conn: &Connection, app_id: AppId, steam_id: u64, language: &str) -> Result<Stats, String> {
    let req = msg::GetUserStats { game_id: Some(app_id as u64), crc_stats: Some(0), schema_local_version: Some(-1), steam_id_for_user: Some(steam_id) };
    let reply = conn.request(EMSG_GET_USER_STATS, &req).await.map_err(|e| e.to_string())?;
    let r: msg::GetUserStatsResponse = scoped_stats_body(&reply, app_id, EMSG_GET_USER_STATS_RESPONSE).map_err(|e| e.to_string())?;
    if r.game_id.is_some_and(|id| id != u64::from(app_id)) {
        return Err("mismatched game in user stats response".into());
    }
    let code = r.eresult.unwrap_or(2);
    if code != net::eresult::OK {
        return Err(net::eresult::describe(code, "user stats"));
    }
    let mut values = HashMap::new();
    for row in &r.stats {
        let Some(id) = row.stat_id else { return Err("missing stat id".into()) };
        // Optional numeric payloads use the protobuf zero default.
        if values.insert(id, row.stat_value.unwrap_or(0)).is_some() { return Err("duplicate stat row".into()); }
    }
    let mut times = HashMap::new();
    for row in &r.achievement_blocks {
        let Some(id) = row.achievement_id else { return Err("missing achievement block id".into()) };
        if times.insert(id, &row.unlock_time).is_some() { return Err("duplicate achievement block".into()); }
    }
    let schema = match r.schema.as_deref() {
        Some(bytes) if !bytes.is_empty() => vdf::binary::parse(bytes).map_err(|_| "invalid user stats schema".to_owned())?,
        _ if values.is_empty() && times.is_empty() => Default::default(),
        _ => return Err("missing user stats schema".into()),
    };
    if schema.iter().next().is_some() && stats_schema_root(&schema, app_id).is_none() {
        return Err("wrong game in user stats schema".into());
    }
    let mut stats = parse_schema(&schema, app_id, language);
    stats.crc = r.crc_stats.unwrap_or(0);
    for s in &mut stats.stats {
        s.value = values.get(&s.id).copied().unwrap_or(s.default);
    }
    for a in &mut stats.achievements {
        let bits = values.get(&a.block).copied().unwrap_or(0);
        let time = times.get(&a.block).and_then(|t| t.get(a.bit as usize)).copied().unwrap_or(0);
        let bit_set = a.bit < 32 && ((bits >> a.bit) & 1 == 1);
        a.unlocked = bit_set || time != 0;
        a.unlock_time = if a.unlocked { time } else { 0 };
    }
    Ok(stats)
}

// Keep support for an unkeyed stats body or a single non-numeric wrapper.
// A numeric root, however, always identifies a game: never borrow its rows
// for another game, even when it is the only entry in the packet.
fn stats_schema_root(schema: &vdf::Obj, app: AppId) -> Option<&vdf::Obj> {
    if let Some(root) = schema.obj(&app.to_string()) { return Some(root); }
    if schema.iter().any(|(key, _)| key.parse::<u64>().is_ok()) { return None; }
    if schema.obj("stats").is_some() { return Some(schema); }
    let mut candidates = schema.iter().filter_map(|(_, v)| v.as_obj()).filter(|root| root.obj("stats").is_some());
    let root = candidates.next()?;
    candidates.next().is_none().then_some(root)
}

/// Stat and achievement definitions from the schema Steam sends with user
/// stats (binary KeyValues: `<appid> { stats { <id> { type name … bits { <bit> { name display {…} } } } } }`).
pub fn parse_schema(schema: &vdf::Obj, app_id: AppId, language: &str) -> Stats {
    let mut out = Stats::default();
    let root = stats_schema_root(schema, app_id);
    let Some(stats) = root.and_then(|r| r.obj("stats")) else { return out };
    for (key, v) in stats.iter() {
        let Some(o) = v.as_obj() else { continue };
        let Ok(id) = key.parse::<u32>() else { continue };
        let kind = match o.str("type_int").or(o.str("type")).unwrap_or("") {
            "1" | "INT" => 1,
            "2" | "FLOAT" => 2,
            "3" | "AVGRATE" => 3,
            "4" | "ACHIEVEMENTS" => 4,
            "5" | "GROUPACHIEVEMENTS" => 5,
            other => other.parse().unwrap_or(0),
        };
        match kind {
            1..=3 => {
                let num = |k: &str| o.str(k).and_then(|s| s.parse::<f64>().ok());
                let default = match kind {
                    1 => num("default").map(|d| d as i32 as u32).unwrap_or(0),
                    _ => num("default").map(|d| (d as f32).to_bits()).unwrap_or(0),
                };
                out.stats.push(Stat {
                    id,
                    name: o.str("name").unwrap_or_default().to_string(),
                    kind,
                    value: default,
                    default,
                    min: num("min"),
                    max: num("max"),
                    increment_only: o.str("incrementonly") == Some("1"),
                    avg_window: num("window").filter(|w| w.is_finite() && *w > 0.0),
                });
            }
            4 | 5 => {
                out.stats.push(Stat { id, name: String::new(), kind: 4, ..Default::default() });
                for (bit_key, bit) in o.obj("bits").map(|b| b.iter().collect::<Vec<_>>()).unwrap_or_default() {
                    let Some(b) = bit.as_obj() else { continue };
                    let Some(bit_no) = b.str("bit").unwrap_or(bit_key).parse::<u32>().ok().filter(|&bit| bit < 32) else { continue };
                    let display = b.obj("display");
                    let text = |k: &str| display.and_then(|d| d.get(k)).map(|v| localized(v, language)).unwrap_or_default();
                    out.achievements.push(Achievement {
                        name: b.str("name").unwrap_or_default().to_string(),
                        block: id,
                        bit: bit_no,
                        display_name: text("name"),
                        description: text("desc"),
                        hidden: display.and_then(|d| d.str("hidden")) == Some("1"),
                        icon: display.and_then(|d| d.str("icon")).unwrap_or_default().to_string(),
                        icon_gray: display.and_then(|d| d.str("icon_gray")).unwrap_or_default().to_string(),
                        unlocked: false,
                        unlock_time: 0,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn localized(v: &vdf::Value, language: &str) -> String {
    match v {
        vdf::Value::Str(s) => s.clone(),
        vdf::Value::Obj(o) => o.str(language).or(o.str("english")).or_else(|| o.iter().find_map(|(k, v)| (k != "token").then(|| v.as_str()).flatten())).unwrap_or_default().to_string(),
    }
}

/// Save changed stats (achievement blocks included). Returns (EResult, new CRC).
pub async fn store_stats(conn: &Connection, app_id: AppId, me: u64, stats: &[(u32, u32)], crc: u32, reset: bool) -> (i32, u32) {
    let (result, crc, _) = store_checked(conn, app_id, me, stats, crc, reset).await;
    (result, crc)
}

fn checked_store_result(app: AppId, previous: u32, r: msg::StoreUserStatsResponse) -> (i32, u32, Vec<(u32, u32)>) {
    if r.game_id.is_some_and(|id| id != u64::from(app)) {
        return (net::eresult::FAIL, previous, Vec::new());
    }
    let code = r.eresult.unwrap_or(net::eresult::FAIL);
    if code != net::eresult::OK && code != 8 {
        // A refusal/transport failure is not an authoritative state update.
        return (code, previous, Vec::new());
    }
    let rejected = !r.stats_failed_validation.is_empty() || r.stats_out_of_date == Some(true);
    let code = if code == net::eresult::OK && rejected { 8 /* InvalidParam */ } else { code };
    let reverted = r.stats_failed_validation.iter().filter_map(|s| Some((s.stat_id?, s.stat_value?))).collect();
    (code, r.crc_stats.unwrap_or(previous), reverted)
}

pub(super) async fn store_checked(conn: &Connection, app_id: AppId, me: u64, stats: &[(u32, u32)], crc: u32, reset: bool) -> (i32, u32, Vec<(u32, u32)>) {
    let req = msg::StoreUserStats2 {
        game_id: Some(app_id as u64),
        settor_steam_id: Some(me),
        settee_steam_id: Some(me),
        crc_stats: Some(crc),
        explicit_reset: Some(reset),
        stats: stats.iter().map(|&(id, v)| msg::StatValue { stat_id: Some(id), stat_value: Some(v) }).collect(),
    };
    match conn.request(EMSG_STORE_USER_STATS2, &req).await
        .and_then(|p| scoped_stats_body(&p, app_id, EMSG_STORE_USER_STATS_RESPONSE)) {
        Ok(r) => checked_store_result(app_id, crc, r),
        Err(e) => {
            tracing::warn!("storing stats for {app_id}: {e}");
            // A server refusal or an ambiguous timeout isn't permission to replay a write.
            let result = match e {
                net::Error::EResult(code, _) if code != net::eresult::OK => code,
                net::Error::Disconnected | net::Error::NoServers => 3,
                _ => net::eresult::FAIL,
            };
            (result, crc, Vec::new())
        }
    }
}

/// Send the game's rich presence (shown to friends: "In a match", …).
pub fn rich_presence(conn: &Connection, pairs: &[(String, String)]) {
    let msg = proto::CMsgClientRichPresenceUpload { rich_presence_kv: Some(rich_presence_kv(pairs)), steamid_broadcast: vec![] };
    let _ = conn.send(EMSG_RICH_PRESENCE_UPLOAD, &msg);
}

/// Binary KeyValues `"RP" { key value … }`.
fn rich_presence_kv(pairs: &[(String, String)]) -> Vec<u8> {
    let mut out = vec![0x00];
    out.extend_from_slice(b"RP\0");
    for (k, v) in pairs {
        out.push(0x01);
        out.extend_from_slice(k.replace('\0', "").as_bytes());
        out.push(0);
        out.extend_from_slice(v.replace('\0', "").as_bytes());
        out.push(0);
    }
    out.extend_from_slice(&[0x08, 0x08]);
    out
}

pub async fn current_players(conn: &Connection, app_id: AppId) -> Option<i32> {
    let reply = conn.request(EMSG_CURRENT_PLAYERS, &proto::CMsgDpGetNumberOfCurrentPlayers { appid: Some(app_id) }).await.ok()?;
    let r: proto::CMsgDpGetNumberOfCurrentPlayersResponse = reply.body().ok()?;
    (r.eresult() == net::eresult::OK).then(|| r.player_count())
}

// ---------------------------------------------------- auth tickets

const EMSG_GET_OWNERSHIP_TICKET: u32 = 857;
pub const EMSG_AUTH_LIST: u32 = 5432;
pub const EMSG_GAME_CONNECT_TOKENS: u32 = 779;
pub const EMSG_AUTH_LIST_ACK: u32 = 5575;
pub const EMSG_TICKET_AUTH_COMPLETE: u32 = 5429;
const EMSG_REQUEST_ENCRYPTED_TICKET: u32 = 5526;

/// Auth session tickets, the way Steam's client makes them: a game connect
/// token (Steam sends a stock at sign-in), a session header and the game's
/// ownership ticket. Steam learns about each ticket from `ClientAuthList`,
/// so a game server can then check it with Steam.
pub struct Auth {
    tokens: std::collections::VecDeque<Vec<u8>>,
    keep: u32,
    /// Tickets Steam should know about: ours (estate 0) and other
    /// players' we're checking as a host (estate 1).
    tickets: Vec<proto::CMsgAuthTicket>,
    seq_me: u32,
    seq_them: u32,
    acked: u32,
    ack_waiters: Vec<(u32, oneshot::Sender<()>)>,
    validations: Vec<(u32, oneshot::Sender<(u32, u64)>)>,
    ownership: HashMap<AppId, Vec<u8>>,
    public_ip: u32,
    since: std::time::Instant,
    connections: u32,
}

pub type SharedAuth = Arc<Mutex<Auth>>;

impl Auth {
    pub fn new(public_ip: u32) -> SharedAuth {
        Arc::new(Mutex::new(Auth {
            tokens: Default::default(),
            keep: 10,
            tickets: Vec::new(),
            seq_me: 0,
            seq_them: 0,
            acked: 0,
            ack_waiters: Vec::new(),
            validations: Vec::new(),
            ownership: HashMap::new(),
            public_ip,
            since: std::time::Instant::now(),
            connections: 0,
        }))
    }

    /// `ClientGameConnectTokens`: Steam's stock of tokens for new tickets.
    pub fn add_tokens(&mut self, m: &proto::CMsgClientGameConnectTokens) {
        self.keep = m.max_tokens_to_keep().max(1);
        self.tokens.extend(m.tokens.iter().cloned());
        while self.tokens.len() > self.keep as usize {
            self.tokens.pop_front();
        }
    }

    pub fn on_ack(&mut self, m: &proto::CMsgClientAuthListAck) {
        self.acked = self.acked.max(m.message_sequence());
        let acked = self.acked;
        let (done, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ack_waiters).into_iter().partition(|(seq, _)| *seq <= acked);
        self.ack_waiters = wait;
        for (_, tx) in done {
            let _ = tx.send(());
        }
    }

    pub fn on_auth_complete(&mut self, m: &proto::CMsgClientTicketAuthComplete) {
        self.seq_them = self.seq_them.max(m.ticket_sequence());
        let crc = m.ticket_crc();
        tracing::info!("Steam checked ticket {crc:08x}: state {} response {}", m.estate(), m.eauth_session_response());
        let (done, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.validations).into_iter().partition(|(c, _)| *c == crc);
        self.validations = wait;
        for (_, tx) in done {
            let _ = tx.send((m.eauth_session_response(), m.owner_steam_id()));
        }
    }

    /// The list to send Steam now (bumps the sequence number).
    fn list(&mut self) -> (u32, proto::CMsgClientAuthList) {
        self.seq_me += 1;
        let mut apps: Vec<u32> = self.tickets.iter().map(|t| t.gameid() as u32).collect();
        apps.sort_unstable();
        apps.dedup();
        let msg = proto::CMsgClientAuthList {
            tokens_left: Some(self.tokens.len() as u32),
            last_request_seq: Some(self.seq_me - 1),
            last_request_seq_from_server: Some(self.seq_them),
            tickets: self.tickets.clone(),
            app_ids: apps,
            message_sequence: Some(self.seq_me),
            filtered: None,
        };
        (self.seq_me, msg)
    }

    /// A full session ticket for `app_id` and its CRC (Steam's id for it).
    fn new_ticket(&mut self, app_id: AppId, pipe: u32, ownership: &[u8]) -> Result<(Vec<u8>, u32), String> {
        let token = self.tokens.pop_front().ok_or("Steam hasn't sent game connect tokens yet")?;
        self.connections += 1;
        let ticket = session_ticket(&token, self.public_ip, self.since.elapsed().as_millis() as u32, self.connections, ownership);
        let auth = &ticket[..8 + token.len() + 24];
        let crc = crc32(auth);
        self.tickets.push(proto::CMsgAuthTicket {
            estate: Some(0),
            eresult: None,
            steamid: Some(0),
            gameid: Some(app_id as u64),
            h_steam_pipe: Some(pipe),
            ticket_crc: Some(crc),
            ticket: Some(auth.to_vec()),
            server_secret: None,
            ticket_type: None,
        });
        Ok((ticket, crc))
    }

    /// Forget tickets (ours and others') of a game that closed. True if any.
    pub fn drop_app(&mut self, app_id: AppId) -> bool {
        let before = self.tickets.len();
        self.tickets.retain(|t| t.gameid() != app_id as u64);
        before != self.tickets.len()
    }
}

/// `[len][connect token][24][session header][len][ownership ticket]`.
fn session_ticket(token: &[u8], public_ip: u32, ms_connected: u32, connections: u32, ownership: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(64 + ownership.len());
    b.extend_from_slice(&(token.len() as u32).to_le_bytes());
    b.extend_from_slice(token);
    b.extend_from_slice(&24u32.to_le_bytes());
    for v in [1u32, 2, public_ip, 0, ms_connected, connections] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&(ownership.len() as u32).to_le_bytes());
    b.extend_from_slice(ownership);
    b
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(data);
    c.sum()
}

/// The part of a player's ticket Steam checks (without the ownership ticket).
fn auth_part(ticket: &[u8]) -> &[u8] {
    let len = ticket.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).unwrap_or(0);
    let end = 4 + len + 4 + 24;
    if (1..=64).contains(&len) && ticket.len() >= end { &ticket[..end] } else { ticket }
}

async fn ownership_ticket(conn: &Connection, auth: &SharedAuth, app_id: AppId) -> Result<Vec<u8>, String> {
    if let Some(t) = auth.lock().unwrap().ownership.get(&app_id) {
        return Ok(t.clone());
    }
    let reply = conn.request(EMSG_GET_OWNERSHIP_TICKET, &proto::CMsgClientGetAppOwnershipTicket { app_id: Some(app_id) }).await.map_err(|e| e.to_string())?;
    let r: proto::CMsgClientGetAppOwnershipTicketResponse = reply.body().map_err(|e| e.to_string())?;
    if r.eresult() as i32 != net::eresult::OK || r.ticket().is_empty() {
        return Err(net::eresult::describe(r.eresult() as i32, "ownership ticket"));
    }
    auth.lock().unwrap().ownership.insert(app_id, r.ticket().to_vec());
    Ok(r.ticket().to_vec())
}

fn send_list(conn: &Connection, auth: &SharedAuth) -> u32 {
    let (seq, list) = auth.lock().unwrap().list();
    let _ = conn.send(EMSG_AUTH_LIST, &list);
    seq
}

/// A new session ticket for the game, registered with Steam: (ticket, CRC, list number).
pub async fn auth_ticket(conn: &Connection, auth: &SharedAuth, app_id: AppId, pid: u32) -> Result<(Vec<u8>, u32, u32), String> {
    let own = ownership_ticket(conn, auth, app_id).await?;
    let (ticket, crc) = auth.lock().unwrap().new_ticket(app_id, pid, &own)?;
    let seq = send_list(conn, auth);
    tracing::info!("app {app_id}: auth ticket {crc:08x} ({} bytes)", ticket.len());
    Ok((ticket, crc, seq))
}

/// Wait until Steam acknowledged ticket list `seq`.
pub async fn wait_ack(auth: &SharedAuth, seq: u32) -> bool {
    let rx = {
        let mut a = auth.lock().unwrap();
        if a.acked >= seq {
            return true;
        }
        a.ack_waiters.retain(|(_, tx)| !tx.is_closed());
        let (tx, rx) = oneshot::channel();
        a.ack_waiters.push((seq, tx));
        rx
    };
    let ok = matches!(tokio::time::timeout(std::time::Duration::from_secs(15), rx).await, Ok(Ok(())));
    if !ok {
        auth.lock().unwrap().ack_waiters.retain(|(_, tx)| !tx.is_closed());
    }
    ok
}

pub fn cancel_ticket(conn: &Connection, auth: &SharedAuth, crc: u32) {
    let removed = {
        let mut a = auth.lock().unwrap();
        let before = a.tickets.len();
        a.tickets.retain(|t| !(t.estate() == 0 && t.ticket_crc() == crc));
        before != a.tickets.len()
    };
    if removed {
        send_list(conn, auth);
    }
}

/// Check another player's ticket with Steam: (EAuthSessionResponse, owner).
pub async fn begin_auth(conn: &Connection, auth: &SharedAuth, app_id: AppId, pid: u32, steam_id: u64, ticket: &[u8]) -> (u32, u64) {
    let part = auth_part(ticket).to_vec();
    let crc = crc32(&part);
    let rx = {
        let mut a = auth.lock().unwrap();
        a.tickets.retain(|t| !(t.estate() == 1 && t.steamid() == steam_id && t.gameid() == app_id as u64));
        a.tickets.push(proto::CMsgAuthTicket {
            estate: Some(1),
            eresult: None,
            steamid: Some(steam_id),
            gameid: Some(app_id as u64),
            h_steam_pipe: Some(pid),
            ticket_crc: Some(crc),
            ticket: Some(part),
            server_secret: None,
            ticket_type: None,
        });
        let (tx, rx) = oneshot::channel();
        a.validations.retain(|(_, tx)| !tx.is_closed());
        a.validations.push((crc, tx));
        rx
    };
    send_list(conn, auth);
    match tokio::time::timeout(std::time::Duration::from_secs(20), rx).await {
        Ok(Ok(r)) => r,
        // k_EAuthSessionResponseAuthTicketInvalid
        _ => {
            auth.lock().unwrap().validations.retain(|(_, tx)| !tx.is_closed());
            (8, 0)
        }
    }
}

pub fn end_auth(conn: &Connection, auth: &SharedAuth, app_id: AppId, steam_id: u64) {
    let removed = {
        let mut a = auth.lock().unwrap();
        let before = a.tickets.len();
        a.tickets.retain(|t| !(t.estate() == 1 && t.steamid() == steam_id && t.gameid() == app_id as u64));
        before != a.tickets.len()
    };
    if removed {
        send_list(conn, auth);
    }
}

/// A game closed: its tickets go away, like with Steam.
pub fn game_closed(conn: &Connection, auth: &SharedAuth, app_id: AppId) {
    if auth.lock().unwrap().drop_app(app_id) {
        send_list(conn, auth);
    }
}

/// An encrypted app ticket (serialized `EncryptedAppTicket`) with `data` inside.
pub async fn encrypted_ticket(conn: &Connection, app_id: AppId, data: &[u8]) -> Result<Vec<u8>, String> {
    let req = proto::CMsgClientRequestEncryptedAppTicket { app_id: Some(app_id), userdata: Some(data.to_vec()) };
    let reply = conn.request(EMSG_REQUEST_ENCRYPTED_TICKET, &req).await.map_err(|e| e.to_string())?;
    let r: proto::CMsgClientRequestEncryptedAppTicketResponse = reply.body().map_err(|e| e.to_string())?;
    if r.eresult() != net::eresult::OK {
        return Err(net::eresult::describe(r.eresult(), "encrypted app ticket"));
    }
    let t = r.encrypted_app_ticket.ok_or("no ticket in Steam's answer")?;
    Ok(prost::Message::encode_to_vec(&t))
}

// ------------------------------------------------- lobbies (matchmaking)

pub const EMSG_MMS_CREATE_LOBBY: u32 = 6601;
pub const EMSG_MMS_JOIN_LOBBY: u32 = 6603;
pub const EMSG_MMS_LEAVE_LOBBY: u32 = 6605;
pub const EMSG_MMS_GET_LOBBY_LIST: u32 = 6607;
pub const EMSG_MMS_SET_LOBBY_DATA: u32 = 6609;
pub const EMSG_MMS_GET_LOBBY_DATA: u32 = 6611;
pub const EMSG_MMS_LOBBY_DATA: u32 = 6612;
pub const EMSG_MMS_SEND_LOBBY_CHAT: u32 = 6613;
pub const EMSG_MMS_LOBBY_CHAT: u32 = 6614;
pub const EMSG_MMS_SET_LOBBY_OWNER: u32 = 6615;
pub const EMSG_MMS_LOBBY_GAME_SERVER_SET: u32 = 6618;
pub const EMSG_MMS_USER_JOINED_LOBBY: u32 = 6619;
pub const EMSG_MMS_USER_LEFT_LOBBY: u32 = 6620;
pub const EMSG_MMS_INVITE_TO_LOBBY: u32 = 6621;
pub const EMSG_P2P_CONNECTION_INFO: u32 = 5434;
const EMSG_NETWORKING_CERT_REQUEST: u32 = 5621;

use proto::webui::{
    CMsgClientMmsCreateLobby, CMsgClientMmsCreateLobbyResponse, CMsgClientMmsGetLobbyData, CMsgClientMmsGetLobbyList, CMsgClientMmsGetLobbyListFilter,
    CMsgClientMmsGetLobbyListResponse, CMsgClientMmsInviteToLobby, CMsgClientMmsJoinLobby, CMsgClientMmsJoinLobbyResponse, CMsgClientMmsLeaveLobby,
    CMsgClientMmsLobbyChatMsg, CMsgClientMmsLobbyData, CMsgClientMmsLobbyGameServerSet, CMsgClientMmsSendLobbyChatMsg, CMsgClientMmsSetLobbyData,
    CMsgClientMmsSetLobbyDataResponse, CMsgClientMmsSetLobbyOwner, CMsgClientMmsUserJoinedLobby, CMsgClientMmsUserLeftLobby, MmsKeyValuePair,
};

/// Matchmaking messages go to the game's own matchmaking service: Steam
/// routes them by the app id in the header.
async fn mms_request(conn: &Connection, app_id: AppId, emsg: u32, body: &impl prost::Message) -> net::Result<net::Packet> {
    conn.request_with(emsg, proto::CMsgProtoBufHeader { routing_appid: Some(app_id), ..Default::default() }, body).await
}

fn mms_send(conn: &Connection, app_id: AppId, emsg: u32, body: &impl prost::Message) -> net::Result<()> {
    conn.send_with(emsg, proto::CMsgProtoBufHeader { routing_appid: Some(app_id), ..Default::default() }, body)
}

/// Lobby metadata as Steam's matchmaking server stores it: binary
/// KeyValues `"" { key value … }`.
pub fn lobby_kv(pairs: &[(String, String)]) -> Vec<u8> {
    let mut out = vec![0x00, 0x00];
    for (k, v) in pairs {
        out.push(0x01);
        out.extend_from_slice(k.replace('\0', "").as_bytes());
        out.push(0);
        out.extend_from_slice(v.replace('\0', "").as_bytes());
        out.push(0);
    }
    out.extend_from_slice(&[0x08, 0x08]);
    out
}

/// Metadata from either form Steam may send (key/value list, or binary KV).
fn lobby_pairs(pairs: &[MmsKeyValuePair], kv: Option<&[u8]>) -> Vec<(String, String)> {
    if !pairs.is_empty() {
        return pairs.iter().map(|p| (p.name().to_string(), p.value().to_string())).collect();
    }
    let Some(obj) = kv.filter(|b| !b.is_empty()).and_then(|b| vdf::binary::parse(b).ok()) else { return Vec::new() };
    // Children of the (unnamed) root object.
    let root = obj.iter().find_map(|(_, v)| v.as_obj()).unwrap_or(&obj);
    root.iter().filter_map(|(k, v)| Some((k.to_string(), v.as_str()?.to_string()))).collect()
}

fn lobby_from_data(m: &CMsgClientMmsLobbyData) -> protocol::Lobby {
    protocol::Lobby {
        id: m.steam_id_lobby(),
        owner: m.steam_id_owner(),
        kind: m.lobby_type(),
        flags: m.lobby_flags(),
        max_members: m.max_members(),
        num_members: m.num_members().max(m.members.len() as i32),
        data: lobby_pairs(&m.metadata, m.metadata_kv.as_deref()),
        members: m
            .members
            .iter()
            .map(|x| protocol::LobbyMember { steam_id: x.steam_id(), name: x.persona_name().to_string(), data: lobby_pairs(&x.metadata, x.metadata_kv.as_deref()) })
            .collect(),
    }
}

pub async fn lobby_create(conn: &Connection, app_id: AppId, kind: i32, max_members: i32, name: &str) -> (i32, u64) {
    let req = CMsgClientMmsCreateLobby {
        app_id: Some(app_id),
        max_members: Some(max_members),
        lobby_type: Some(kind),
        lobby_flags: Some(0),
        persona_name_owner: Some(name.to_string()),
        metadata_kv: Some(lobby_kv(&[])),
        ..Default::default()
    };
    match mms_request(conn, app_id, EMSG_MMS_CREATE_LOBBY, &req).await.and_then(|p| p.body::<CMsgClientMmsCreateLobbyResponse>()) {
        Ok(r) => (r.eresult(), r.steam_id_lobby()),
        Err(e) => {
            tracing::warn!("create lobby: {e}");
            (3, 0)
        }
    }
}

pub async fn lobby_join(conn: &Connection, app_id: AppId, lobby: u64, name: &str) -> (i32, Option<protocol::Lobby>) {
    let req = CMsgClientMmsJoinLobby { app_id: Some(app_id), steam_id_lobby: Some(lobby), persona_name: Some(name.to_string()), ..Default::default() };
    match mms_request(conn, app_id, EMSG_MMS_JOIN_LOBBY, &req).await.and_then(|p| p.body::<CMsgClientMmsJoinLobbyResponse>()) {
        Ok(r) => {
            let response = r.chat_room_enter_response();
            let info = (response == 1).then(|| protocol::Lobby {
                id: lobby,
                owner: r.steam_id_owner(),
                kind: r.lobby_type(),
                flags: r.lobby_flags(),
                max_members: r.max_members(),
                num_members: r.members.len() as i32,
                data: lobby_pairs(&r.metadata, r.metadata_kv.as_deref()),
                members: r
                    .members
                    .iter()
                    .map(|x| protocol::LobbyMember { steam_id: x.steam_id(), name: x.persona_name().to_string(), data: lobby_pairs(&x.metadata, x.metadata_kv.as_deref()) })
                    .collect(),
            });
            (response, info)
        }
        Err(e) => {
            tracing::warn!("join lobby: {e}");
            (5, None) // k_EChatRoomEnterResponseError
        }
    }
}

pub fn lobby_leave(conn: &Connection, app_id: AppId, lobby: u64) {
    let _ = mms_send(conn, app_id, EMSG_MMS_LEAVE_LOBBY, &CMsgClientMmsLeaveLobby { app_id: Some(app_id), steam_id_lobby: Some(lobby) });
}

pub async fn lobby_list(conn: &Connection, app_id: AppId, filters: &[protocol::LobbyFilter], count: i32) -> Vec<protocol::Lobby> {
    let req = CMsgClientMmsGetLobbyList {
        app_id: Some(app_id),
        num_lobbies_requested: Some(if count > 0 { count } else { 50 }),
        filters: filters
            .iter()
            .map(|f| CMsgClientMmsGetLobbyListFilter { key: Some(f.key.clone()), value: Some(f.value.clone()), comparision: Some(f.cmp), filter_type: Some(f.kind) })
            .collect(),
        ..Default::default()
    };
    match mms_request(conn, app_id, EMSG_MMS_GET_LOBBY_LIST, &req).await.and_then(|p| p.body::<CMsgClientMmsGetLobbyListResponse>()) {
        Ok(r) => r
            .lobbies
            .iter()
            .map(|l| protocol::Lobby {
                id: l.steam_id(),
                owner: 0,
                kind: l.lobby_type(),
                flags: l.lobby_flags(),
                max_members: l.max_members(),
                num_members: l.num_members(),
                data: lobby_pairs(&l.metadata, l.metadata_kv.as_deref()),
                members: Vec::new(),
            })
            .collect(),
        Err(e) => {
            tracing::warn!("lobby list: {e}");
            Vec::new()
        }
    }
}

/// Replace the lobby's data, or (`member`) our own member data. EResult.
pub async fn lobby_set_data(conn: &Connection, app_id: AppId, me: u64, lobby: u64, member: bool, data: &[(String, String)], max_members: i32, kind: i32, flags: i32) -> i32 {
    let req = CMsgClientMmsSetLobbyData {
        app_id: Some(app_id),
        steam_id_lobby: Some(lobby),
        steam_id_member: Some(if member { me } else { 0 }),
        max_members: (!member).then_some(max_members),
        lobby_type: (!member).then_some(kind),
        lobby_flags: (!member).then_some(flags),
        metadata_kv: Some(lobby_kv(data)),
        ..Default::default()
    };
    match mms_request(conn, app_id, EMSG_MMS_SET_LOBBY_DATA, &req).await.and_then(|p| p.body::<CMsgClientMmsSetLobbyDataResponse>()) {
        Ok(r) => r.eresult(),
        Err(e) => {
            tracing::warn!("set lobby data: {e}");
            3
        }
    }
}

/// Ask for a lobby's data; it arrives as a `LobbyData` push.
pub fn lobby_refresh(conn: &Connection, app_id: AppId, lobby: u64) {
    let _ = mms_send(conn, app_id, EMSG_MMS_GET_LOBBY_DATA, &CMsgClientMmsGetLobbyData { app_id: Some(app_id), steam_id_lobby: Some(lobby) });
}

/// A lobby chat message, to everyone or (`target`) one member.
pub fn lobby_chat(conn: &Connection, app_id: AppId, lobby: u64, target: u64, data: &[u8]) {
    let _ = mms_send(conn, app_id, EMSG_MMS_SEND_LOBBY_CHAT,
        &CMsgClientMmsSendLobbyChatMsg { app_id: Some(app_id), steam_id_lobby: Some(lobby), steam_id_target: Some(target), lobby_message: Some(data.to_vec()) },
    );
}

pub fn lobby_set_owner(conn: &Connection, app_id: AppId, lobby: u64, owner: u64) {
    let _ = mms_send(conn, app_id, EMSG_MMS_SET_LOBBY_OWNER, &CMsgClientMmsSetLobbyOwner { app_id: Some(app_id), steam_id_lobby: Some(lobby), steam_id_new_owner: Some(owner) });
}

/// Successful local CM transport submission only, not remote delivery.
pub fn lobby_invite(conn: &Connection, app_id: AppId, lobby: u64, user: u64) -> net::Result<()> {
    mms_send(conn, app_id, EMSG_MMS_INVITE_TO_LOBBY, &CMsgClientMmsInviteToLobby { app_id: Some(app_id), steam_id_lobby: Some(lobby), steam_id_user_invited: Some(user) })
}

/// A P2P signalling message for another player, carried by Steam
/// (`ClientP2PConnectionInfo`, the message Steam's own P2P set-up uses).
pub fn signal(conn: &Connection, app_id: AppId, me: u64, to: u64, data: &[u8], lobby: u64) {
    let msg = proto::CMsgClientP2pConnectionInfo { steam_id_dest: Some(to), steam_id_src: Some(me), app_id: Some(app_id), candidate: Some(data.to_vec()), ..Default::default() };
    // Valve's client routes these by the game's app id in the header too.
    let _ = conn.send_with(EMSG_P2P_CONNECTION_INFO, proto::CMsgProtoBufHeader { routing_appid: Some(app_id), ..Default::default() }, &msg);
    if lobby != 0 {
        let mut chat = protocol::SIGNAL_PREFIX.to_vec();
        chat.extend_from_slice(data);
        lobby_chat(conn, app_id, lobby, to, &chat);
    }
}

/// A SteamNetworkingSockets signal (`CMsgSteamNetworkingP2PRendezvous`)
/// for another player, the way Valve's client sends it.
pub fn rendezvous(conn: &Connection, app_id: AppId, me: u64, to: u64, data: &[u8]) {
    let msg = proto::CMsgClientP2pConnectionInfo { steam_id_dest: Some(to), steam_id_src: Some(me), app_id: Some(app_id), rendezvous: Some(data.to_vec()), ..Default::default() };
    let _ = conn.send_with(EMSG_P2P_CONNECTION_INFO, proto::CMsgProtoBufHeader { routing_appid: Some(app_id), ..Default::default() }, &msg);
}

/// A Valve-signed certificate for our Ed25519 public key (raw 32 bytes),
/// scoped to the game: what SteamNetworkingSockets presents to peers and
/// relays. Steam fills in our identity and the expiry.
pub async fn networking_cert(conn: &Connection, app_id: AppId, public_key: &[u8]) -> Reply {
    let req = proto::CMsgClientNetworkingCertRequest { key_data: Some(public_key.to_vec()), app_id: Some(app_id) };
    match conn.request(EMSG_NETWORKING_CERT_REQUEST, &req).await.and_then(|p| p.body::<proto::CMsgClientNetworkingCertReply>()) {
        Ok(r) if r.cert.as_ref().is_some_and(|c| !c.is_empty()) => {
            Reply::NetworkingCert { cert: r.cert().to_vec(), ca_key_id: r.ca_key_id(), ca_signature: r.ca_signature().to_vec() }
        }
        Ok(_) => Reply::Err { message: "Steam returned no networking certificate".into() },
        Err(e) => Reply::Err { message: format!("networking certificate: {e}") },
    }
}

/// A matchmaking / signalling push from Steam, as (game, event).
pub fn game_event(p: &net::Packet) -> Option<(AppId, GameEvent)> {
    Some(match p.emsg {
        EMSG_MMS_LOBBY_DATA => {
            let m: CMsgClientMmsLobbyData = p.body().ok()?;
            (m.app_id(), GameEvent::LobbyData(lobby_from_data(&m)))
        }
        EMSG_MMS_LOBBY_CHAT => {
            let m: CMsgClientMmsLobbyChatMsg = p.body().ok()?;
            (m.app_id(), GameEvent::LobbyChat { lobby: m.steam_id_lobby(), sender: m.steam_id_sender(), data: m.lobby_message().to_vec() })
        }
        EMSG_MMS_USER_JOINED_LOBBY => {
            let m: CMsgClientMmsUserJoinedLobby = p.body().ok()?;
            (m.app_id(), GameEvent::LobbyMember { lobby: m.steam_id_lobby(), user: m.steam_id_user(), name: m.persona_name().to_string(), joined: true })
        }
        EMSG_MMS_USER_LEFT_LOBBY => {
            let m: CMsgClientMmsUserLeftLobby = p.body().ok()?;
            (m.app_id(), GameEvent::LobbyMember { lobby: m.steam_id_lobby(), user: m.steam_id_user(), name: m.persona_name().to_string(), joined: false })
        }
        EMSG_MMS_LOBBY_GAME_SERVER_SET => {
            let m: CMsgClientMmsLobbyGameServerSet = p.body().ok()?;
            let ip = m.game_server_ip.as_ref().and_then(|i| i.v4).unwrap_or(m.deprecated_game_server_ip());
            (m.app_id(), GameEvent::LobbyGameServer { lobby: m.steam_id_lobby(), ip, port: m.game_server_port() as u16, server: m.game_server_steam_id() })
        }
        EMSG_P2P_CONNECTION_INFO => {
            let m: proto::CMsgClientP2pConnectionInfo = p.body().ok()?;
            // Valve's client puts one or the other in: a SteamNetworkingSockets
            // rendezvous, or a libjingle candidate (and our own signals).
            match &m.rendezvous {
                Some(r) if !r.is_empty() => (m.app_id(), GameEvent::Rendezvous { from: m.steam_id_src(), data: r.clone() }),
                _ => (m.app_id(), GameEvent::Signal { from: m.steam_id_src(), data: m.candidate().to_vec() }),
            }
        }
        _ => return None,
    })
}

// ------------------------------------------------------- leaderboards

/// Steam's leaderboard messages (steammessages_clientserver_lbs.proto),
/// written out here because that .proto isn't vendored.
mod lbs {
    #[derive(Clone, PartialEq, prost::Message)]
    pub struct FindOrCreate {
        #[prost(uint32, optional, tag = "1")]
        pub app_id: Option<u32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_sort_method: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub leaderboard_display_type: Option<i32>,
        #[prost(bool, optional, tag = "4")]
        pub create_if_not_found: Option<bool>,
        #[prost(string, optional, tag = "5")]
        pub leaderboard_name: Option<String>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct FindOrCreateResponse {
        #[prost(int32, optional, tag = "1")]
        pub eresult: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_id: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub leaderboard_entry_count: Option<i32>,
        #[prost(int32, optional, tag = "4")]
        pub leaderboard_sort_method: Option<i32>,
        #[prost(int32, optional, tag = "5")]
        pub leaderboard_display_type: Option<i32>,
        #[prost(string, optional, tag = "6")]
        pub leaderboard_name: Option<String>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetEntries {
        #[prost(int32, optional, tag = "1")]
        pub app_id: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_id: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub range_start: Option<i32>,
        #[prost(int32, optional, tag = "4")]
        pub range_end: Option<i32>,
        #[prost(int32, optional, tag = "5")]
        pub leaderboard_data_request: Option<i32>,
        #[prost(fixed64, repeated, packed = "false", tag = "6")]
        pub steamids: Vec<u64>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct Entry {
        #[prost(fixed64, optional, tag = "1")]
        pub steam_id_user: Option<u64>,
        #[prost(int32, optional, tag = "2")]
        pub global_rank: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub score: Option<i32>,
        #[prost(bytes = "vec", optional, tag = "4")]
        pub details: Option<Vec<u8>>,
        #[prost(fixed64, optional, tag = "5")]
        pub ugc_id: Option<u64>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct GetEntriesResponse {
        #[prost(int32, optional, tag = "1")]
        pub eresult: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_entry_count: Option<i32>,
        #[prost(message, repeated, tag = "3")]
        pub entries: Vec<Entry>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct SetScore {
        #[prost(uint32, optional, tag = "1")]
        pub app_id: Option<u32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_id: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub score: Option<i32>,
        #[prost(bytes = "vec", optional, tag = "4")]
        pub details: Option<Vec<u8>>,
        #[prost(int32, optional, tag = "5")]
        pub upload_score_method: Option<i32>,
    }

    #[derive(Clone, PartialEq, prost::Message)]
    pub struct SetScoreResponse {
        #[prost(int32, optional, tag = "1")]
        pub eresult: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub leaderboard_entry_count: Option<i32>,
        #[prost(bool, optional, tag = "3")]
        pub score_changed: Option<bool>,
        #[prost(int32, optional, tag = "4")]
        pub global_rank_previous: Option<i32>,
        #[prost(int32, optional, tag = "5")]
        pub global_rank_new: Option<i32>,
    }
}

const EMSG_LBS_SET_SCORE: u32 = 5414;
const EMSG_LBS_FIND_OR_CREATE: u32 = 5416;
const EMSG_LBS_GET_ENTRIES: u32 = 5418;

pub async fn lb_find(conn: &Connection, app_id: AppId, name: &str, create: bool, sort: i32, display: i32) -> Reply {
    let req = lbs::FindOrCreate {
        app_id: Some(app_id),
        leaderboard_sort_method: Some(sort),
        leaderboard_display_type: Some(display),
        create_if_not_found: Some(create),
        leaderboard_name: Some(name.to_string()),
    };
    let reply = mms_request(conn, app_id, EMSG_LBS_FIND_OR_CREATE, &req).await
        .and_then(|p| scoped_stats_body(&p, app_id, EMSG_LBS_FIND_OR_CREATE_RESPONSE));
    leaderboard_find_reply(name, reply)
}

fn leaderboard_error(op: &str, error: net::Error) -> Reply {
    let detail = match error {
        net::Error::Disconnected | net::Error::NoServers => "disconnected".into(),
        net::Error::Timeout => "timed out".into(),
        net::Error::EResult(code, _) => format!("Steam result {code}"),
        _ => "invalid response or transport failure".into(),
    };
    Reply::Err { message: format!("leaderboard {op}: {detail}") }
}

fn leaderboard_find_reply(name: &str, reply: net::Result<lbs::FindOrCreateResponse>) -> Reply {
    match reply {
        Ok(r) if r.eresult == Some(net::eresult::OK) && r.leaderboard_id() > 0 && r.leaderboard_entry_count() >= 0
            && r.leaderboard_name.as_deref().is_none_or(|actual| actual.eq_ignore_ascii_case(name)) => Reply::LbFound {
            found: true,
            id: r.leaderboard_id(),
            count: r.leaderboard_entry_count(),
            sort: r.leaderboard_sort_method(),
            display: r.leaderboard_display_type(),
            name: r.leaderboard_name.unwrap_or_else(|| name.to_string()),
        },
        Ok(r) if r.eresult == Some(9) || (r.eresult == Some(net::eresult::OK) && r.leaderboard_id == Some(0)) =>
            Reply::LbFound { found: false, id: 0, count: 0, sort: 0, display: 0, name: name.to_string() },
        Ok(r) => Reply::Err { message: format!("leaderboard lookup: invalid or rejected reply ({:?})", r.eresult) },
        Err(e) => leaderboard_error("lookup", e),
    }
}

/// Leaderboard details travel as little-endian int32s.
fn details_bytes(d: &[i32]) -> Vec<u8> {
    d.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn details_ints(b: &[u8]) -> Vec<i32> {
    b.chunks_exact(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

pub async fn lb_entries(conn: &Connection, app_id: AppId, lb: i32, request: i32, start: i32, end: i32, users: &[u64]) -> Reply {
    let req = lbs::GetEntries {
        app_id: Some(app_id as i32),
        leaderboard_id: Some(lb),
        range_start: Some(start),
        range_end: Some(end),
        leaderboard_data_request: Some(request),
        steamids: users.to_vec(),
    };
    let reply = mms_request(conn, app_id, EMSG_LBS_GET_ENTRIES, &req)
        .await
        .and_then(|p| scoped_stats_body(&p, app_id, EMSG_LBS_GET_ENTRIES_RESPONSE));
    leaderboard_entries_reply(lb, reply)
}

fn leaderboard_entries_reply(lb: i32, reply: net::Result<lbs::GetEntriesResponse>) -> Reply {
    match reply {
        Ok(r) if r.eresult == Some(net::eresult::OK) && r.leaderboard_entry_count() >= 0
            && r.entries.iter().all(|e| e.steam_id_user() != 0 && e.global_rank() > 0
                && e.details().len() <= 64 * 4 && e.details().len() % 4 == 0) => Reply::LbEntries {
            total: r.leaderboard_entry_count(),
            entries: r
                .entries
                .iter()
                .map(|e| protocol::LbEntry {
                    steam_id: e.steam_id_user(),
                    rank: e.global_rank(),
                    score: e.score(),
                    details: details_ints(e.details()),
                    ugc: e.ugc_id.unwrap_or(u64::MAX),
                })
                .collect(),
        },
        Ok(r) => Reply::Err { message: format!("leaderboard {lb} entries: invalid or rejected reply ({:?})", r.eresult) },
        Err(e) => leaderboard_error("entries", e),
    }
}

pub async fn lb_upload(conn: &Connection, app_id: AppId, lb: i32, method: i32, score: i32, details: &[i32]) -> Reply {
    if app_id == 0 || lb <= 0 || !matches!(method, 1 | 2) || details.len() > 64 {
        return Reply::LbUploaded { ok: false, changed: false, rank_new: 0, rank_prev: 0 };
    }
    let req = lbs::SetScore { app_id: Some(app_id), leaderboard_id: Some(lb), score: Some(score), details: Some(details_bytes(details)), upload_score_method: Some(method) };
    let reply = mms_request(conn, app_id, EMSG_LBS_SET_SCORE, &req).await
        .and_then(|p| scoped_stats_body(&p, app_id, EMSG_LBS_SET_SCORE_RESPONSE));
    leaderboard_upload_reply(reply)
}

fn leaderboard_upload_reply(reply: net::Result<lbs::SetScoreResponse>) -> Reply {
    match reply {
        Ok(r) if r.eresult == Some(net::eresult::OK) && r.global_rank_previous() >= 0 && r.global_rank_new() >= 0
            && (!r.score_changed() || r.global_rank_new() > 0) => Reply::LbUploaded {
            ok: true, changed: r.score_changed(), rank_new: r.global_rank_new(), rank_prev: r.global_rank_previous(),
        },
        Ok(r) if r.eresult.is_some_and(|code| code != net::eresult::OK) =>
            Reply::LbUploaded { ok: false, changed: false, rank_new: 0, rank_prev: 0 },
        Ok(_) => Reply::Err { message: "invalid leaderboard upload receipt".into() },
        Err(e) => leaderboard_error("upload", e),
    }
}

/// Percent of players with each achievement (API name).
pub async fn global_percentages(conn: &Connection, app_id: AppId) -> Vec<(String, f32)> {
    let req = proto::CPlayerGetGameAchievementsRequest { appid: Some(app_id), language: Some("english".into()), hash_only: Some(false) };
    match conn.call::<_, proto::CPlayerGetGameAchievementsResponse>("Player.GetGameAchievements#1", &req).await {
        Ok(r) => r.achievements.iter().map(|a| (a.internal_name().to_string(), a.player_percent_unlocked().parse().unwrap_or(0.0))).collect(),
        Err(e) => {
            tracing::info!("achievement percentages for {app_id}: {e}");
            Vec::new()
        }
    }
}

fn http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(|| reqwest::Client::builder().user_agent("Valve/Steam HTTP Client 1.0").build().unwrap_or_default())
}

/// A player's avatar, decoded to RGBA. `hash`: the avatar hash Steam sends
/// with persona data. `size` 0/1/2 = 32/64/184 pixels.
pub async fn avatar(hash: &str, size: u8) -> Option<(u32, u32, Vec<u8>)> {
    let suffix = match size {
        0 => "",
        1 => "_medium",
        _ => "_full",
    };
    let url = format!("https://avatars.steamstatic.com/{hash}{suffix}.jpg");
    let bytes = http().get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    let img = image::load_from_memory(&bytes).ok()?.to_rgba8();
    Some((img.width(), img.height(), img.into_raw()))
}

/// ISteamHTTP, done by the app.
pub async fn http_request(method: i32, url: &str, headers: &[(String, String)], params: &[(String, String)], body: Option<(String, Vec<u8>)>, timeout_ms: u32) -> Reply {
    let m = match method {
        2 => reqwest::Method::HEAD,
        3 => reqwest::Method::POST,
        4 => reqwest::Method::PUT,
        5 => reqwest::Method::DELETE,
        6 => reqwest::Method::OPTIONS,
        7 => reqwest::Method::PATCH,
        _ => reqwest::Method::GET,
    };
    let get_like = matches!(m, reqwest::Method::GET | reqwest::Method::HEAD | reqwest::Method::DELETE);
    let mut req = http().request(m, url).timeout(std::time::Duration::from_millis(if timeout_ms == 0 { 60_000 } else { timeout_ms as u64 }));
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    if !params.is_empty() {
        req = if get_like || body.is_some() { req.query(params) } else { req.form(params) };
    }
    if let Some((content_type, data)) = body {
        req = req.header("Content-Type", content_type).body(data);
    }
    const MAX_HTTP_BODY: usize = 64 * 1024 * 1024;
    match req.send().await {
        Ok(mut r) => {
            if r.content_length().is_some_and(|len| len > MAX_HTTP_BODY as u64) {
                return Reply::HttpDone { status: 0, headers: Vec::new(), body: Vec::new(), timed_out: false };
            }
            let status = r.status().as_u16() as i32;
            let headers = r.headers().iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_string())).collect();
            let mut body = Vec::with_capacity(r.content_length().unwrap_or(0).min(1024 * 1024) as usize);
            loop {
                match r.chunk().await {
                    Ok(Some(chunk)) => {
                        if body.len().saturating_add(chunk.len()) > MAX_HTTP_BODY {
                            return Reply::HttpDone { status: 0, headers: Vec::new(), body: Vec::new(), timed_out: false };
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break Reply::HttpDone { status, headers, body, timed_out: false },
                    Err(e) => break Reply::HttpDone { status: 0, headers: Vec::new(), body: Vec::new(), timed_out: e.is_timeout() },
                }
            }
        }
        Err(e) => Reply::HttpDone { status: 0, headers: Vec::new(), body: Vec::new(), timed_out: e.is_timeout() },
    }
}

/// Snapshot of the exact selected installation's content records. UserConfig
/// remains a preference and is deliberately not a mounted language receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageContent {
    pub app_id: AppId,
    pub owner: Option<u64>,
    pub install_dir: std::path::PathBuf,
    pub branch: String,
    pub build: u64,
    pub mounted: Option<String>,
    pub platform: Option<String>,
    pub depots: Vec<(u32,u64)>,
}

pub(crate) fn parse_language_content(app_id: AppId, install_dir: &std::path::Path, text: &str) -> Option<LanguageContent> {
    let doc = vdf::parse(text).ok()?;
    let state = doc.obj("AppState")?;
    let folder = install_dir.file_name()?.to_str()?;
    if app_id == 0 || state.u64("appid")? != u64::from(app_id)
        || state.str("installdir")? != folder
        || !matches!(model::InstallState::from_flags(state.u64("StateFlags")?),
            model::InstallState::Installed | model::InstallState::UpdateRequired) {
        return None;
    }
    let build = state.u64("buildid")?;
    if build == 0 { return None; }
    let mounted = state.obj("MountedConfig");
    let user_branch = state.obj("UserConfig").and_then(|o| o.str("BetaKey"))
        .filter(|s| !s.is_empty()).unwrap_or("public");
    // A pending UserConfig beta can no longer masquerade as an already
    // mounted one; legacy public records are readable, non-public records
    // require their explicit mounted branch for language evidence.
    let branch = mounted.and_then(|o| o.str("BetaKey")).filter(|s| !s.is_empty()).unwrap_or("public");
    let mut records = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (id, v) in state.obj("InstalledDepots")?.iter() {
        let id = id.parse::<u32>().ok()?;
        let o = v.as_obj()?;
        let gid = o.u64("manifest")?;
        if id == 0 || gid == 0 || !seen.insert(id) { return None; }
        if o.str("dlcappid").is_none() {
            records.push((id,gid));
        }
    }
    records.sort_unstable();
    if records.is_empty() { return None; }
    Some(LanguageContent { app_id, owner: state.u64("LastOwner").filter(|&v| v != 0),
        install_dir: install_dir.to_owned(), branch: branch.to_owned(), build,
        mounted: (user_branch == branch).then(|| mounted.and_then(|o| o.str("language"))
            .and_then(crate::game_language::canonical_token)).flatten(),
        platform: mounted.and_then(|o| o.str("AuroraPlatform")).map(str::to_owned),
        depots: records })
}

pub fn manifest_language_content(app_id: AppId, install_dir: &std::path::Path) -> Option<LanguageContent> {
    let common = install_dir.parent()?;
    if common.file_name()?.to_str()? != "common" { return None; }
    let steamapps = common.parent()?;
    if steamapps.file_name()?.to_str()? != "steamapps" { return None; }
    let m = steamapps.join(format!("appmanifest_{app_id}.acf"));
    let text = std::fs::read_to_string(m).ok()?;
    parse_language_content(app_id, install_dir, &text)
}

/// Game language and branch from Steam's `appmanifest_<id>.acf` next to
/// the install (`<library>/steamapps/common/<dir>`): (language, beta, build id).
pub fn manifest_info(app_id: AppId, install_dir: &std::path::Path) -> (Option<String>, String, u32) {
    let Some(text) = read_download_manifest(app_id, install_dir) else { return (None, String::new(), 0) };
    parse_manifest_info(&text)
}

fn read_download_manifest(app_id: AppId, install_dir: &std::path::Path) -> Option<String> {
    let steamapps = install_dir.parent()?.parent()?;
    std::fs::read_to_string(steamapps.join(format!("appmanifest_{app_id}.acf"))).ok()
}

fn parse_manifest_info(text: &str) -> (Option<String>, String, u32) {
    let Ok(kv) = vdf::parse(text) else { return (None, String::new(), 0) };
    let Some(state) = kv.obj("AppState") else { return (None, String::new(), 0) };
    let user = state.obj("UserConfig");
    let language = [user, state.obj("MountedConfig")].into_iter().flatten()
        .filter_map(|config| config.str("language"))
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(String::from);
    let beta = user.and_then(|u| u.str("BetaKey")).unwrap_or_default().to_string();
    let beta = if beta == "public" { String::new() } else { beta };
    (language, beta, state.u64("buildid").unwrap_or(0) as u32)
}

/// Download planning must preserve the installed language, not a stale
/// UserConfig preference. Use one read for the mounted and legacy views so
/// a manifest replacement cannot combine the language of one generation
/// with the beta of another. Odin never treats legacy preference as mounted.
pub fn manifest_download_preferences(app_id: AppId, install_dir: &std::path::Path,
    require_mounted: bool) -> (Option<String>, String, u32) {
    let Some(text) = read_download_manifest(app_id, install_dir) else { return (None, String::new(), 0) };
    let (legacy, beta, build) = parse_manifest_info(&text);
    let mounted = install_dir.parent()
        .filter(|common| common.file_name().and_then(|n| n.to_str()) == Some("common"))
        .and_then(|common| common.parent())
        .filter(|steamapps| steamapps.file_name().and_then(|n| n.to_str()) == Some("steamapps"))
        .and_then(|_| parse_language_content(app_id, install_dir, &text))
        .and_then(|content| content.mounted);
    let language = mounted.or_else(|| (!require_mounted).then_some(legacy).flatten());
    (language, beta, build)
}

#[test]
fn w53_m29x_download_manifest_preserves_mounted_language_and_legacy_policy() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("steamapps/common/Game");
    std::fs::create_dir_all(&dir).unwrap();
    let file = tmp.path().join("steamapps/appmanifest_42.acf");
    let input = r#""AppState" { "appid" "42" "installdir" "Game" "StateFlags" "4" "buildid" "11"
        "UserConfig" { "language" "french" } "MountedConfig" { "language" "english" }
        "InstalledDepots" { "1" { "manifest" "11" } } }"#;
    for strict in [false, true] {
        std::fs::write(&file, input).unwrap();
        assert_eq!(manifest_download_preferences(42, &dir, strict).0.as_deref(), Some("english"));
        assert_eq!(manifest_info(42, &dir).0.as_deref(), Some("french"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), input);
    }
    for unverified in [
        input.replace(r#""language" "english""#, ""),
        input.replace(r#""manifest" "11""#, r#""manifest" "0""#),
        input.replace(r#""appid" "42""#, r#""appid" "43""#),
        input.replace(r#""installdir" "Game""#, r#""installdir" "Other""#),
        input.replace(r#""language" "french""#, r#""language" "french" "BetaKey" "other""#),
    ] {
        std::fs::write(&file, &unverified).unwrap();
        assert_eq!(manifest_download_preferences(42, &dir, true).0, None);
        assert_eq!(manifest_download_preferences(42, &dir, false).0.as_deref(), Some("french"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), unverified);
    }
}

#[test]
fn w32_language_content_parser_never_uses_preference_as_mounted_receipt() {
    let dir=std::path::Path::new("card/steamapps/common/Demo");
    let text=r#""AppState" { "appid" "42" "installdir" "Demo" "StateFlags" "4" "buildid" "11"
           "LastOwner" "77" "UserConfig" { "language" "french" }
           "MountedConfig" { "language" "english" "AuroraPlatform" "linux" }
           "InstalledDepots" { "1" { "manifest" "11" } "2" { "manifest" "22" "dlcappid" "99" } } }"#;
    let s=parse_language_content(42,dir,text).unwrap();
    assert_eq!(s.mounted.as_deref(),Some("english"));
    assert_eq!(s.depots,vec![(1,11)]);
    assert_eq!(s.owner,Some(77));
    assert!(parse_language_content(43,dir,text).is_none());
    assert!(parse_language_content(42,std::path::Path::new("card/steamapps/common/Wrong"),text).is_none());
    let legacy=text.replace(r#""language" "english""#,"");
    assert_eq!(parse_language_content(42,dir,&legacy).unwrap().mounted,None);
    let pending_beta=text.replace(r#""language" "french""#,r#""language" "french" "BetaKey" "other""#);
    assert_eq!(parse_language_content(42,dir,&pending_beta).unwrap().mounted,None);
    assert!(parse_language_content(42,dir,&text.replace(r#""manifest" "11""#,r#""manifest" "0""#)).is_none());
}

#[test]
fn game_language_prefers_user_then_mounted_and_never_rewrites_the_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("steamapps/common/game");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = tmp.path().join("steamapps/appmanifest_42.acf");
    for (user, expected) in [("japanese", "japanese"), ("", "german")] {
        let input = format!(r#""AppState" {{ "UserConfig" {{ "language" "{user}" }} "MountedConfig" {{ "language" "german" }} }}"#);
        std::fs::write(&manifest, &input).unwrap();
        assert_eq!(manifest_info(42, &dir).0.as_deref(), Some(expected));
        assert_eq!(std::fs::read_to_string(&manifest).unwrap(), input);
    }
}

// Only an explicitly selected Big Picture preference overrides Steam's native default.
// Never write the official client's registry/VDF or a game's mounted language.
static PREFERRED_STEAM_UI_LANGUAGE: std::sync::RwLock<Option<&'static str>> = std::sync::RwLock::new(None);

fn steam_ui_preference_key(raw: Option<&str>) -> Option<&'static str> {
    let key = raw?;
    crate::game_language::PLATFORM.iter().copied().find(|candidate| *candidate == key)
}

pub fn set_preferred_steam_ui_language(raw: Option<&str>) {
    *PREFERRED_STEAM_UI_LANGUAGE.write().unwrap_or_else(|p| p.into_inner()) = steam_ui_preference_key(raw);
}

pub fn preferred_steam_ui_language() -> Option<&'static str> {
    *PREFERRED_STEAM_UI_LANGUAGE.read().unwrap_or_else(|p| p.into_inner())
}

fn resolve_steam_ui_language(preferred: Option<&str>, native: impl FnOnce() -> Option<String>) -> Option<String> {
    steam_ui_preference_key(preferred).map(str::to_owned).or_else(native)
}

/// UI language supplied to the Steam session and its game-language fallback.
pub fn steam_ui_language() -> Option<String> {
    resolve_steam_ui_language(preferred_steam_ui_language(), || {
        crate::launch::reg_string("Software\\Valve\\Steam", "Language").filter(|l| !l.is_empty())
    })
}

#[test]
fn w181_explicit_steam_language_is_validated_and_precedes_native_default() {
    assert_eq!(resolve_steam_ui_language(Some("schinese"), || panic!("unneeded native read")).as_deref(), Some("schinese"));
    for invalid in [None, Some(""), Some("zh-CN"), Some("../invalid")] {
        assert_eq!(resolve_steam_ui_language(invalid, || Some("german".into())).as_deref(), Some("german"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Binary KeyValues writer for test schemas.
    fn kv(obj: &vdf::Obj, out: &mut Vec<u8>) {
        for (k, v) in obj.iter() {
            match v {
                vdf::Value::Obj(o) => {
                    out.push(0);
                    out.extend_from_slice(k.as_bytes());
                    out.push(0);
                    kv(o, out);
                }
                vdf::Value::Str(s) => {
                    out.push(1);
                    out.extend_from_slice(k.as_bytes());
                    out.push(0);
                    out.extend_from_slice(s.as_bytes());
                    out.push(0);
                }
            }
        }
        out.push(8);
    }

    #[test]
    fn parses_spacewar_like_schema() {
        let text = r#""480" { "gamename" "Spacewar" "version" "11" "stats" {
            "1" { "type" "1" "name" "NumGames" "default" "0" "incrementonly" "1" }
            "3" { "type" "2" "name" "FeetTraveled" "default" "0" }
            "4" { "type" "4" "id" "4" "bits" {
                "0" { "name" "ACH_WIN_ONE_GAME" "bit" "0" "display" { "name" { "english" "Winner" "russian" "Победитель" "token" "NEW_ACHIEVEMENT_0_0_NAME" } "desc" { "english" "Win one game." } "hidden" "0" "icon" "a.jpg" "icon_gray" "b.jpg" } }
                "1" { "name" "ACH_WIN_100_GAMES" "bit" "1" "display" { "name" { "english" "Champion" } "desc" { "english" "Win 100 games." } "hidden" "1" } } } } } }"#;
        let obj = vdf::parse(text).unwrap();
        let mut bin = Vec::new();
        kv(&obj, &mut bin);
        let parsed = vdf::binary::parse(&bin).unwrap();
        let wrong_game = parse_schema(&parsed, 730, "russian");
        assert!(wrong_game.stats.is_empty() && wrong_game.achievements.is_empty());
        let unkeyed = parsed.obj("480").unwrap();
        assert_eq!(parse_schema(unkeyed, 480, "english").achievements.len(), 2);
        let s = parse_schema(&parsed, 480, "russian");
        assert_eq!(s.stats.iter().filter(|s| s.kind != 4).count(), 2);
        let games = s.stats.iter().find(|s| s.name == "NumGames").unwrap();
        assert!(games.increment_only);
        assert_eq!(s.achievements.len(), 2);
        assert_eq!(s.achievements[0].display_name, "Победитель");
        assert_eq!(s.achievements[1].display_name, "Champion");
        assert!(s.achievements[1].hidden);
        assert_eq!((s.achievements[1].block, s.achievements[1].bit), (4, 1));
    }

    #[test]
    fn rich_presence_is_binary_kv() {
        let b = rich_presence_kv(&[("status".into(), "In menu".into())]);
        let parsed = vdf::binary::parse(&b).unwrap();
        assert_eq!(parsed.obj("RP").and_then(|o| o.str("status")), Some("In menu"));
    }

    #[test]
    fn session_ticket_layout() {
        let token = [7u8; 20];
        let t = session_ticket(&token, 0x0100007f, 5, 1, &[9u8; 10]);
        assert_eq!(t.len(), 4 + 20 + 4 + 24 + 4 + 10);
        assert_eq!(auth_part(&t).len(), 52, "Steam checks token + session header");
        assert_eq!(&t[24..28], &24u32.to_le_bytes());
        assert_eq!(crc32(b"123456789"), 0xCBF43926);
    }

    #[test]
    fn lobby_metadata_round_trip() {
        let pairs = vec![("name".to_string(), "Room".to_string()), ("version".to_string(), "1.4".to_string())];
        let bytes = lobby_kv(&pairs);
        assert_eq!(lobby_pairs(&[], Some(&bytes)), pairs);
        assert!(lobby_pairs(&[], Some(&lobby_kv(&[]))).is_empty());
        let listed = [MmsKeyValuePair { name: Some("a".into()), value: Some("b".into()) }];
        assert_eq!(lobby_pairs(&listed, Some(&bytes)), vec![("a".to_string(), "b".to_string())]);
    }

    #[test]
    fn protocol_round_trip() {
        let env = protocol::Envelope { token: "t".into(), pid: 1, req: Request::StoreStats { stats: vec![(4, 1)], crc: 9, reset: false } };
        let back: protocol::Envelope = serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
        assert!(matches!(back.req, Request::StoreStats { crc: 9, .. }));
    }

    #[tokio::test]
    async fn w33_retiring_launch_drops_queued_calls_and_wakes_accepted_hello() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let tokens: Tokens = Arc::default();
        let server = Server { name: String::new(), tokens: tokens.clone(), task: None };
        let (tx, rx) = mpsc::unbounded_channel();
        let mut calls = LiveCalls { rx, tokens: tokens.clone() };
        let old = server.register(480);
        let neighbor = server.register(730);
        let mut lease = tokens.lock().unwrap()[&old].lease().1;
        let (w, queued) = oneshot::channel();
        tx.send(Call { app_id: 480, token: old.clone(), pid: 11, req: Request::Hello, reply: w }).unwrap();
        server.forget(&old);
        lease.changed().await.unwrap_err();
        let next = server.register(480);
        let (w, _new_reply) = oneshot::channel();
        tx.send(Call { app_id: 480, token: next.clone(), pid: 11, req: Request::Hello, reply: w }).unwrap();
        let current = calls.recv().await.unwrap();
        assert_eq!(current.token, next);
        assert!(matches!(queued.await.unwrap(), Reply::Err { .. }));
        assert!(tokens.lock().unwrap().contains_key(&neighbor));

        // In-flight Hello on an already accepted transport must finish on
        // retirement, without needing a reply or waiting out its timeout.
        let (mut client, pipe) = tokio::io::duplex(1024);
        let handler = tokio::spawn(serve_one(pipe, tokens.clone(), tx));
        let envelope = protocol::Envelope { token: next.clone(), pid: 14, req: Request::Hello };
        let mut bytes = serde_json::to_vec(&envelope).unwrap(); bytes.push(b'\n');
        client.write_all(&bytes).await.unwrap();
        let outstanding = calls.recv().await.unwrap();
        server.forget(&next);
        let mut line = String::new();
        let mut reader = BufReader::new(client);
        tokio::time::timeout(std::time::Duration::from_secs(2), reader.read_line(&mut line)).await.unwrap().unwrap();
        assert!(matches!(serde_json::from_str::<Reply>(&line).unwrap(), Reply::Err { .. }));
        handler.await.unwrap();
        assert!(outstanding.reply.is_closed());
        // Closing the whole IPC server retires still-live independent games.
        let mut last = tokens.lock().unwrap()[&neighbor].lease().1;
        drop(server);
        last.changed().await.unwrap_err();
    }

    // Exercise the actual line framing and per-launch dispatch with synthetic CM
    // replies. No socket, credentials, inventory writes or Steam services.
    #[tokio::test]
    async fn g13_game_write_replies_round_trip_over_in_memory_ipc() {
        use protocol::{Envelope, InventoryOp, PropValue};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let tokens: Tokens = Arc::default();
        let token = "g13-isolated-fixture";
        tokens.lock().unwrap().insert(token.into(), Slot::new(730));
        let operations = vec![
            Request::StoreStats { stats: vec![(5, 8), (8, 3.5_f32.to_bits())], crc: 11, reset: false },
            Request::LbUpload { lb: 13, method: 1, score: 27, details: vec![] },
            Request::Inventory(InventoryOp::Drop { def: 5 }),
            Request::Inventory(InventoryOp::Consume { item: 3, quantity: 1 }),
            Request::Inventory(InventoryOp::Transfer { source: 3, quantity: 1, dest: u64::MAX }),
            Request::Inventory(InventoryOp::Exchange { generate: 5, destroy: vec![(3, 1)] }),
            Request::Inventory(InventoryOp::Modify(vec![(3, "label".into(), Some(PropValue::Str("fixture".into())))])),
        ];
        for requested in operations {
            let expected_req = serde_json::to_value(&requested).unwrap();
            let (mut client, server) = tokio::io::duplex(4096);
            let (tx, mut rx) = mpsc::unbounded_channel();
            let job = tokio::spawn(serve_one(server, tokens.clone(), tx));
            let mut wire = serde_json::to_vec(&Envelope { token: token.into(), pid: 17, req: requested }).unwrap();
            wire.push(b'\n');
            client.write_all(&wire).await.unwrap();
            let call = rx.recv().await.unwrap();
            assert_eq!((call.app_id, call.pid, call.token.as_str()), (730, 17, token));
            assert_eq!(serde_json::to_value(&call.req).unwrap(), expected_req);
            let reply = match call.req {
                Request::StoreStats { .. } => Reply::Stored { eresult: 8, crc: 12, synced: false, reverted: vec![(5, 6)] },
                Request::LbUpload { .. } => Reply::LbUploaded { ok: false, changed: false, rank_new: 0, rank_prev: 0 },
                Request::Inventory(_) => Reply::Inventory { eresult: 8, items: vec![], ticket: vec![] },
                _ => panic!("unexpected operation"),
            };
            let expected_reply = serde_json::to_value(&reply).unwrap();
            call.reply.send(reply).unwrap();
            let mut response = String::new();
            BufReader::new(client).read_line(&mut response).await.unwrap();
            let decoded: Reply = serde_json::from_str(&response).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), expected_reply);
            job.await.unwrap();
        }
    }

    #[test]
    fn store_validation_and_stale_schema_never_confirm_unlocks() {
        for (app, stale, invalid, expected) in [(82, false, false, 1), (82, true, false, 8), (82, false, true, 8), (83, false, false, 2)] {
            let reply = msg::StoreUserStatsResponse { game_id: Some(app), eresult: Some(1), crc_stats: Some(12),
                stats_failed_validation: if invalid { vec![msg::StatValue { stat_id: Some(5), stat_value: Some(2) }] } else { vec![] },
                stats_out_of_date: Some(stale) };
            let (code, _, reverted) = checked_store_result(82, 11, reply);
            assert_eq!(code, expected);
            assert_eq!(reverted, if invalid { vec![(5, 2)] } else { vec![] });
        }
    }

    #[test]
    fn g13_04_host_preserves_empty_pages_but_rejects_failed_leaderboard_downloads() {
        let board = 73;
        for total in [0, 2] {
            let reply = leaderboard_entries_reply(board, Ok(lbs::GetEntriesResponse {
                eresult: Some(net::eresult::OK),
                leaderboard_entry_count: Some(total),
                entries: vec![],
            }));
            assert!(matches!(reply, Reply::LbEntries { total: count, entries } if count == total && entries.is_empty()));
        }

        let reply = leaderboard_entries_reply(board, Ok(lbs::GetEntriesResponse {
            eresult: Some(net::eresult::OK),
            leaderboard_entry_count: Some(2),
            entries: vec![lbs::Entry {
                steam_id_user: Some(7),
                global_rank: Some(2),
                score: Some(687),
                details: Some(details_bytes(&[7, -4])),
                ugc_id: None,
            }],
        }));
        let Reply::LbEntries { total, entries } = reply else { panic!("expected ranked entries") };
        assert_eq!(total, 2);
        assert_eq!(entries.len(), 1);
        let row = &entries[0];
        assert_eq!((row.steam_id, row.rank, row.score, row.ugc), (7, 2, 687, u64::MAX));
        assert_eq!(row.details, vec![7, -4]);

        for failed in [
            Ok(lbs::GetEntriesResponse { eresult: Some(net::eresult::FAIL), leaderboard_entry_count: Some(0), entries: vec![] }),
            Ok(lbs::GetEntriesResponse::default()),
            Err(net::Error::Disconnected),
            Err(net::Error::Truncated),
        ] {
            assert!(matches!(leaderboard_entries_reply(board, failed), Reply::Err { .. }));
        }
    }

    #[test]
    fn stats_response_checks_schema_and_routing_before_decoding() {
        use prost::Message;
        let mut packet = net::Packet {
            emsg: EMSG_LBS_SET_SCORE_RESPONSE,
            header: proto::CMsgProtoBufHeader { routing_appid: Some(480), ..Default::default() },
            body: lbs::SetScoreResponse { eresult: Some(1), ..Default::default() }.encode_to_vec(),
        };
        // The same bytes decode under both schemas; job correlation alone is insufficient.
        assert!(packet.body::<lbs::FindOrCreateResponse>().is_ok());
        assert!(scoped_stats_body::<lbs::FindOrCreateResponse>(&packet, 480, EMSG_LBS_FIND_OR_CREATE_RESPONSE).is_err());
        assert!(scoped_stats_body::<lbs::SetScoreResponse>(&packet, 730, EMSG_LBS_SET_SCORE_RESPONSE).is_err());
        assert!(scoped_stats_body::<lbs::SetScoreResponse>(&packet, 480, EMSG_LBS_SET_SCORE_RESPONSE).is_ok());
        packet.header.eresult = Some(2);
        assert!(scoped_stats_body::<lbs::SetScoreResponse>(&packet, 480, EMSG_LBS_SET_SCORE_RESPONSE).is_err());
        for (game, code) in [(480, 2), (730, 1)] {
            let response = msg::StoreUserStatsResponse { game_id: Some(game), eresult: Some(code), crc_stats: Some(999),
                stats_failed_validation: vec![msg::StatValue { stat_id: Some(1), stat_value: Some(99) }], ..Default::default() };
            assert_eq!(checked_store_result(480, 7, response), (2, 7, vec![]));
        }
    }

    #[test]
    fn leaderboards_keep_not_found_rejection_and_transport_distinct() {
        for (id, absent) in [(None, false), (Some(0), true), (Some(-1), false)] {
            let reply = leaderboard_find_reply("wins", Ok(lbs::FindOrCreateResponse {
                eresult: Some(1), leaderboard_id: id, ..Default::default()
            }));
            assert_eq!(matches!(reply, Reply::LbFound { found: false, .. }), absent);
        }
        assert!(matches!(leaderboard_entries_reply(1, Err(net::Error::Disconnected)), Reply::Err { message } if message.contains("disconnected")));
        let wrong_name = lbs::FindOrCreateResponse { eresult: Some(1), leaderboard_id: Some(3), leaderboard_name: Some("losses".into()), ..Default::default() };
        assert!(matches!(leaderboard_find_reply("wins", Ok(wrong_name)), Reply::Err { .. }));
        let row = lbs::Entry { steam_id_user: Some(1), global_rank: Some(1), score: Some(0), details: Some(vec![42]), ..Default::default() };
        assert!(matches!(leaderboard_entries_reply(1, Ok(lbs::GetEntriesResponse { eresult: Some(1), entries: vec![row], ..Default::default() })), Reply::Err { .. }));
        assert!(matches!(leaderboard_upload_reply(Ok(lbs::SetScoreResponse { eresult: Some(15), ..Default::default() })), Reply::LbUploaded { ok: false, .. }));
        assert!(matches!(leaderboard_upload_reply(Err(net::Error::Disconnected)), Reply::Err { message } if message.contains("disconnected")));
        assert!(matches!(leaderboard_upload_reply(Ok(lbs::SetScoreResponse { eresult: Some(1), score_changed: Some(true), ..Default::default() })), Reply::Err { .. }));
        assert!(matches!(leaderboard_upload_reply(Ok(lbs::SetScoreResponse { eresult: Some(1), score_changed: Some(false), ..Default::default() })), Reply::LbUploaded { ok: true, changed: false, .. }));
    }

    #[test]
    fn achievement_notification_round_trip() {
        let env = protocol::Envelope {
            token: "t".into(),
            pid: 1,
            req: Request::AchievementsUnlocked {
                unlocks: vec![protocol::AchievementToast { title: "First win".into(), icon: "first_win.jpg".into() }],
            },
        };
        let back: protocol::Envelope = serde_json::from_str(&serde_json::to_string(&env).unwrap()).unwrap();
        assert!(matches!(back.req, Request::AchievementsUnlocked { unlocks } if unlocks[0].title == "First win"));
    }

    #[test]
    fn push_to_caps_queue_at_4096() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = rt.enter();
        let (server, _rx) = Server::start();
        let token = server.register(480);
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        for _ in 0..5000 {
            server.push_to(&token, GameEvent::Signal { from: 1, data: Vec::new() });
        }
        let queued = server.tokens.lock().unwrap().get(&token).unwrap().events.len();
        assert_eq!(queued, 4096, "push_to must cap queued events at 4096");

        let rt2 = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt2.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 512];
                let _ = s.read(&mut req_buf).await;
                // Stream > 64 MiB chunked without Content-Length so streaming cap is exercised too!
                let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = s.write_all(hdr.as_bytes()).await;
                let chunk_payload = vec![b'x'; 64 * 1024];
                let chunk_hdr = format!("{:x}\r\n", chunk_payload.len());
                // 1025 * 64 KiB = 64 MiB + 64 KiB
                for _ in 0..1025 {
                    if s.write_all(chunk_hdr.as_bytes()).await.is_err() {
                        return;
                    }
                    if s.write_all(&chunk_payload).await.is_err() {
                        return;
                    }
                    if s.write_all(b"\r\n").await.is_err() {
                        return;
                    }
                }
                let _ = s.write_all(b"0\r\n\r\n").await;
            });
            let reply = http_request(1, &format!("http://{addr}/big"), &[], &[], None, 5_000).await;
            let _ = srv.await;
            match reply {
                Reply::HttpDone { status, body, .. } => {
                    assert_eq!(status, 0, "oversized >64MiB HTTP response must fail closed");
                    assert!(body.is_empty());
                }
                other => panic!("unexpected reply: {other:?}"),
            }
        });
    }

    #[test]
    fn g11_scoped_keyboard_mailbox_preserves_launch_wide_overlay_events() {
        let slots = HashMap::from([
            (String::from("fixture-a"), Slot::new(1)),
            (String::from("fixture-b"), Slot::new(1)),
            (String::from("fixture-c"), Slot::new(2)),
        ]);
        let server = Server { name: String::new(), tokens: Arc::new(Mutex::new(slots)), task: None };
        let source = TextRequestKey { app_id: 1, token: "fixture-a".into(), pid: 10, request_id: 1 };
        assert!(server.begin_text(source.clone(), true));
        server.complete_text(&source, true, GameEvent::FloatingGamepadTextInputDismissed { request_id: 1 });
        server.push(1, GameEvent::GameOverlayActivated { active: true, user_initiated: true, app_id: 1 });

        let mut slots = server.tokens.lock().unwrap();
        assert_eq!(slots["fixture-a"].events.len(), 1);
        assert_eq!(slots["fixture-b"].events.len(), 1);
        assert!(slots["fixture-c"].events.is_empty());
        assert!(slots.get_mut("fixture-b").unwrap().text.take_ready(1, "fixture-b", 10).is_empty());
        let slot = slots.get_mut("fixture-a").unwrap();
        assert!(slot.text.take_ready(1, "fixture-a", 11).is_empty());
        assert!(matches!(slot.take_events("fixture-a", 10).as_slice(), [
            GameEvent::FloatingGamepadTextInputDismissed { request_id: 1 },
            GameEvent::GameOverlayActivated { active: true, .. },
        ]));
        assert!(slot.take_events("fixture-a", 10).is_empty());
    }
}
