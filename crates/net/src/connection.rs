//! A live CM connection. Cheap to clone; all clones share one socket.

use crate::{Error, ErrorClass, Packet, Result, emsg};
use futures_util::{SinkExt, StreamExt};
use prost::Message;
use proto::{CMsgProtoBufHeader, NO_JOB};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage, client::IntoClientRequest};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const PROXY_TUNNEL_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PROXY_HEADER_BYTES: usize = 8192;

/// Structured failure cause during an HTTP `CONNECT` proxy handshake.
/// Embedded inside [`std::io::Error`] so callers can inspect exact proxy
/// status codes and retryability without leaking credentials or endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyTunnelError {
    /// Proxy closed TCP before finishing the `\r\n\r\n` CONNECT response (half-packet).
    TruncatedResponse,
    /// Proxy stalled during the CONNECT handshake past the deadline.
    TimedOut,
    /// Proxy returned a transient gateway/overload HTTP status (408/425/429/500/502/503/504).
    GatewayStatus(u16),
    /// Proxy returned HTTP 407 Proxy Authentication Required.
    AuthRequired,
    /// Proxy refused the tunnel with a terminal HTTP status (e.g. 400/403).
    RefusedStatus(u16),
    /// Proxy response header exceeded the 8 KiB safety bound.
    OversizedHeader,
    /// Proxy response did not begin with a valid `HTTP/1.x <3-digit>` status line.
    MalformedStatusLine,
    /// Proxy target endpoint or credentials contained illegal control characters.
    InvalidProxyConfig,
}

impl ProxyTunnelError {
    pub const fn classify(self) -> ErrorClass {
        match self {
            Self::TruncatedResponse => ErrorClass::ProxyDrop,
            Self::TimedOut => ErrorClass::Timeout,
            Self::GatewayStatus(_) => ErrorClass::ProxyGateway,
            Self::AuthRequired => ErrorClass::ProxyAuthRequired,
            Self::RefusedStatus(_) => ErrorClass::ProxyRefused,
            Self::OversizedHeader | Self::MalformedStatusLine | Self::InvalidProxyConfig => {
                ErrorClass::Protocol
            }
        }
    }

    pub const fn http_status(self) -> Option<u16> {
        match self {
            Self::GatewayStatus(code) | Self::RefusedStatus(code) => Some(code),
            Self::AuthRequired => Some(407),
            _ => None,
        }
    }

    pub fn into_io_error(self) -> std::io::Error {
        use std::io::ErrorKind;
        let kind = match self {
            Self::TruncatedResponse | Self::GatewayStatus(_) => ErrorKind::ConnectionReset,
            Self::TimedOut => ErrorKind::TimedOut,
            // Never use PermissionDenied here: downstream storage classifiers treat
            // io::ErrorKind::PermissionDenied as a local filesystem permission failure.
            Self::AuthRequired | Self::RefusedStatus(_) => ErrorKind::Other,
            Self::OversizedHeader | Self::MalformedStatusLine | Self::InvalidProxyConfig => {
                ErrorKind::InvalidData
            }
        };
        std::io::Error::new(kind, self)
    }
}

impl std::fmt::Display for ProxyTunnelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TruncatedResponse => f.write_str("proxy closed connection before completing CONNECT response"),
            Self::TimedOut => f.write_str("proxy CONNECT handshake timed out"),
            Self::GatewayStatus(code) => write!(f, "proxy gateway error (HTTP {code})"),
            Self::AuthRequired => f.write_str("proxy authentication required (HTTP 407)"),
            Self::RefusedStatus(code) => write!(f, "proxy refused CONNECT tunnel (HTTP {code})"),
            Self::OversizedHeader => f.write_str("proxy CONNECT response header exceeded 8 KiB limit"),
            Self::MalformedStatusLine => f.write_str("proxy returned malformed HTTP CONNECT status line"),
            Self::InvalidProxyConfig => f.write_str("invalid proxy endpoint or credentials"),
        }
    }
}

impl std::error::Error for ProxyTunnelError {}

/// Why a [`Connection`] transport retired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    ServerClose,
    SocketError(ErrorClass),
    WriteFailed,
    AlreadyClosed,
}

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: String,
    ended: AtomicBool,
    close_reason: Mutex<Option<CloseReason>>,
    out: mpsc::UnboundedSender<Vec<u8>>,
    jobs: Mutex<HashMap<u64, mpsc::UnboundedSender<Packet>>>,
    next_job: AtomicU64,
    steam_id: AtomicU64,
    session_id: AtomicI32,
}

/// Incoming messages that are not replies to a request (friend updates, etc).
pub type Events = mpsc::UnboundedReceiver<Packet>;

impl Connection {
    /// Open a WebSocket to one CM endpoint (`host:port`).
    pub async fn connect(endpoint: &str) -> Result<(Connection, Events)> {
        let request = format!("wss://{endpoint}/cmsocket/").as_str().into_client_request()?;
        let proxy = proxy_target_for_endpoint(endpoint);
        let via_proxy = proxy.is_some();
        let (address, proxy_auth) = match proxy {
            Some(p) => (p.dial_addr, p.auth_header), // Do not resolve the CM locally for a CONNECT tunnel.
            None => {
                let uri = request.uri();
                let host = uri.host().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing CM host"))?;
                (format!("{host}:{}", uri.port_u16().unwrap_or(443)), None)
            }
        };
        let dial = async {
            let tcp = tokio::net::TcpStream::connect(address).await.map_err(|e| {
                if via_proxy { Error::Io(e) } else { Error::WebSocket(WsError::Io(e)) }
            })?;
            if let Ok(peer) = tcp.peer_addr() {
                tracing::info!(ipv6 = peer.is_ipv6(), via_proxy, "CM transport connected");
            }
            Ok(tcp)
        };
        // Pass the original WSS request, including its hostname, through
        // the same native TLS and WebSocket validation on either route.
        let (ws, _) = connect_steps(
            via_proxy,
            dial,
            |tcp| tunnel_with_config(tcp, endpoint, proxy_auth.as_deref(), PROXY_TUNNEL_TIMEOUT),
            |tcp| async move { Ok(tokio_tungstenite::client_async_tls(request, tcp).await?) },
            report_stage,
        ).await?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let inner = Arc::new(Inner {
            endpoint: endpoint.to_string(),
            ended: AtomicBool::new(false),
            close_reason: Mutex::new(None),
            out: out_tx,
            jobs: Mutex::new(HashMap::new()),
            next_job: AtomicU64::new(1),
            steam_id: AtomicU64::new(0),
            session_id: AtomicI32::new(0),
        });

        // On suspend, one half can fail while the other stays pending forever.
        // Dropping either guard wakes its peer and retires this connection only.
        let (writer_done, mut writer_gone) = oneshot::channel::<()>();
        let (reader_done, mut reader_gone) = oneshot::channel::<()>();
        let writer = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut write_failed = false;
            let drain = async {
                while let Some(frame) = out_rx.recv().await {
                    if let Err(err) = sink.send(WsMessage::Binary(frame.into())).await {
                        let diag = Error::WebSocket(err).diagnostic();
                        tracing::warn!(
                            error_class = diag.class.code(),
                            retryable = diag.retryable,
                            "CM send failed"
                        );
                        write_failed = true;
                        return;
                    }
                }
                // Best effort on orderly client shutdown only.
                let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
            };
            tokio::select! { _ = &mut reader_gone => {}, _ = drain => {} }
            if let Some(inner) = writer.upgrade() {
                inner.end_transport_with(if write_failed {
                    CloseReason::WriteFailed
                } else {
                    CloseReason::AlreadyClosed
                });
            }
            drop(writer_done);
        });

        // Reader: decode frames, route job replies, forward everything else.
        let reader = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut close_reason = CloseReason::AlreadyClosed;
            while let Some(msg) = tokio::select! {
                _ = &mut writer_gone => None,
                msg = stream.next() => msg,
            } {
                let data = match msg {
                    Ok(WsMessage::Binary(b)) => b,
                    Ok(WsMessage::Close(_)) => {
                        tracing::info!("CM server closed connection");
                        close_reason = CloseReason::ServerClose;
                        break;
                    }
                    Ok(_) => continue,
                    Err(ws_err) => {
                        let diag = Error::WebSocket(ws_err).diagnostic();
                        tracing::warn!(
                            error_class = diag.class.code(),
                            retryable = diag.retryable,
                            http_status = diag.http_status,
                            "CM socket error"
                        );
                        close_reason = CloseReason::SocketError(diag.class);
                        break;
                    }
                };
                let Some(inner) = reader.upgrade() else { break };
                match decode_ws_frame(&data) {
                    Ok(crate::packet::DecodedFrame::Empty) => {}
                    Ok(crate::packet::DecodedFrame::Single(p)) => inner.route(p, &event_tx),
                    Ok(crate::packet::DecodedFrame::Multi(packets)) => {
                        for p in packets {
                            inner.route(p, &event_tx);
                        }
                    }
                    Err(err) => {
                        let diag = err.diagnostic();
                        tracing::warn!(
                            error_class = diag.class.code(),
                            retryable = diag.retryable,
                            frame_bytes = data.len(),
                            "discarding malformed or truncated CM frame"
                        );
                    }
                }
            }
            // Dropping senders wakes every pending request with Disconnected.
            if let Some(inner) = reader.upgrade() {
                inner.end_transport_with(close_reason);
            }
            drop(reader_done);
        });

        Ok((Connection { inner }, event_rx))
    }

    /// A connection that is already gone: every send fails at once with
    /// [`Error::Disconnected`]. Stands in for the real one while offline.
    pub fn closed() -> Connection {
        let (out, _) = mpsc::unbounded_channel();
        Connection {
            inner: Arc::new(Inner {
                endpoint: String::new(),
                ended: AtomicBool::new(true),
                close_reason: Mutex::new(Some(CloseReason::AlreadyClosed)),
                out,
                jobs: Mutex::new(HashMap::new()),
                next_job: AtomicU64::new(1),
                steam_id: AtomicU64::new(0),
                session_id: AtomicI32::new(0),
            }),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    pub fn is_closed(&self) -> bool {
        self.inner.ended.load(Ordering::Acquire) || self.inner.out.is_closed()
    }

    /// Structured reason this transport closed, if already retired.
    pub fn close_reason(&self) -> Option<CloseReason> {
        *lock_unpoisoned(&self.inner.close_reason)
    }

    pub fn steam_id(&self) -> u64 {
        self.inner.steam_id.load(Ordering::Relaxed)
    }

    pub fn is_logged_on(&self) -> bool {
        self.inner.session_id.load(Ordering::Relaxed) != 0
    }

    /// Remember who we are after `ClientLogon` succeeds; stamped on every
    /// following message header.
    pub fn set_session(&self, steam_id: u64, session_id: i32) {
        self.inner.steam_id.store(steam_id, Ordering::Relaxed);
        self.inner.session_id.store(session_id, Ordering::Relaxed);
    }

    fn header(&self) -> CMsgProtoBufHeader {
        let sid = self.inner.session_id.load(Ordering::Relaxed);
        CMsgProtoBufHeader {
            steamid: Some(self.steam_id()),
            client_sessionid: (sid != 0).then_some(sid),
            ..Default::default()
        }
    }

    /// Send a message without waiting for a reply.
    pub fn send(&self, emsg: u32, body: &impl Message) -> Result<()> {
        self.send_with(emsg, self.header(), body)
    }

    /// Send with a custom header (fields left at defaults are filled in).
    pub fn send_with(&self, emsg: u32, mut header: CMsgProtoBufHeader, body: &impl Message) -> Result<()> {
        if self.is_closed() { return Err(Error::Disconnected); }
        let base = self.header();
        header.steamid = header.steamid.or(base.steamid);
        header.client_sessionid = header.client_sessionid.or(base.client_sessionid);
        tracing::debug!("-> {}", emsg::name(emsg));
        self.inner
            .out
            .send(Packet::encode(emsg, &header, body))
            .map_err(|_| Error::Disconnected)
    }

    fn start_job(&self) -> (u64, mpsc::UnboundedReceiver<Packet>, JobGuard) {
        let id = self.inner.next_job.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        lock_unpoisoned(&self.inner.jobs).insert(id, tx);
        (id, rx, JobGuard { inner: self.inner.clone(), id })
    }

    /// Send a message and wait for the reply that targets its job id.
    pub async fn request(&self, emsg: u32, body: &impl Message) -> Result<Packet> {
        self.request_with(emsg, CMsgProtoBufHeader::default(), body).await
    }

    pub async fn request_with(
        &self,
        emsg: u32,
        mut header: CMsgProtoBufHeader,
        body: &impl Message,
    ) -> Result<Packet> {
        let (id, mut rx, _guard) = self.start_job();
        header.jobid_source = Some(id);
        self.send_with(emsg, header, body)?;
        match tokio::time::timeout(DEFAULT_TIMEOUT, rx.recv()).await {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(Error::Disconnected),
            Err(_) => Err(Error::Timeout),
        }
    }

    /// Like [`request`](Self::request), but collects replies until `done` says
    /// the last one arrived (PICS sends large answers in several parts), bounded
    /// by a total deadline, packet count, and aggregate byte budget.
    pub async fn request_many(
        &self,
        emsg: u32,
        body: &impl Message,
        done: impl Fn(&Packet) -> bool,
    ) -> Result<Vec<Packet>> {
        const MAX_MULTI_TIMEOUT: Duration = Duration::from_secs(120);
        const MAX_MULTI_PACKETS: usize = 256;
        const MAX_MULTI_BYTES: usize = 128 * 1024 * 1024;
        let (id, mut rx, _guard) = self.start_job();
        let header = CMsgProtoBufHeader { jobid_source: Some(id), ..Default::default() };
        self.send_with(emsg, header, body)?;
        let total_deadline = tokio::time::Instant::now() + MAX_MULTI_TIMEOUT;
        let mut out = Vec::new();
        let mut total_bytes = 0usize;
        loop {
            let now = tokio::time::Instant::now();
            let Some(rem) = total_deadline.checked_duration_since(now) else {
                return Err(Error::Timeout);
            };
            match tokio::time::timeout(DEFAULT_TIMEOUT.min(rem), rx.recv()).await {
                Ok(Some(p)) => {
                    total_bytes = total_bytes.saturating_add(p.body.len());
                    if out.len() >= MAX_MULTI_PACKETS || total_bytes > MAX_MULTI_BYTES {
                        return Err(Error::Timeout);
                    }
                    let finished = done(&p);
                    out.push(p);
                    if finished {
                        return Ok(out);
                    }
                }
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => return Err(Error::Timeout),
            }
        }
    }

    /// Like [`request_many`](Self::request_many), decoding each packet once into `T`.
    pub async fn request_many_decoded<T: Message + Default>(
        &self,
        emsg: u32,
        body: &impl Message,
        done: impl Fn(&T) -> bool,
    ) -> Result<Vec<T>> {
        const MAX_MULTI_TIMEOUT: Duration = Duration::from_secs(120);
        const MAX_MULTI_PACKETS: usize = 256;
        const MAX_MULTI_BYTES: usize = 128 * 1024 * 1024;
        let (id, mut rx, _guard) = self.start_job();
        let header = CMsgProtoBufHeader { jobid_source: Some(id), ..Default::default() };
        self.send_with(emsg, header, body)?;
        let total_deadline = tokio::time::Instant::now() + MAX_MULTI_TIMEOUT;
        let mut out = Vec::new();
        let mut total_bytes = 0usize;
        loop {
            let now = tokio::time::Instant::now();
            let Some(rem) = total_deadline.checked_duration_since(now) else {
                return Err(Error::Timeout);
            };
            match tokio::time::timeout(DEFAULT_TIMEOUT.min(rem), rx.recv()).await {
                Ok(Some(p)) => {
                    total_bytes = total_bytes.saturating_add(p.body.len());
                    if out.len() >= MAX_MULTI_PACKETS || total_bytes > MAX_MULTI_BYTES {
                        return Err(Error::Timeout);
                    }
                    let decoded: T = p.body()?;
                    let finished = done(&decoded);
                    out.push(decoded);
                    if finished {
                        return Ok(out);
                    }
                }
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => return Err(Error::Timeout),
            }
        }
    }

    /// Call a service method that has no reply (Steam's "notification"
    /// methods, e.g. `SteamNotification.MarkNotificationsRead#1`).
    pub fn notify_service<Req: Message>(&self, method: &str, req: &Req) -> Result<()> {
        let header = CMsgProtoBufHeader { target_job_name: Some(method.to_string()), ..Default::default() };
        self.send_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, req)
    }

    /// Like [`call`](Self::call) but returns the raw reply, for methods that
    /// report errors in the body as well as the header.
    pub async fn call_packet<Req: Message>(&self, method: &str, req: &Req) -> Result<Packet> {
        let emsg = if self.is_logged_on() { emsg::SERVICE_METHOD_CALL_FROM_CLIENT } else { emsg::SERVICE_METHOD_CALL_FROM_CLIENT_NON_AUTHED };
        let header = CMsgProtoBufHeader { target_job_name: Some(method.to_string()), ..Default::default() };
        self.request_with(emsg, header, req).await
    }

    /// Call a "unified" service method, e.g. `Authentication.BeginAuthSessionViaCredentials#1`.
    pub async fn call<Req: Message, Resp: Message + Default>(
        &self,
        method: &str,
        req: &Req,
    ) -> Result<Resp> {
        let emsg = if self.is_logged_on() {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT
        } else {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT_NON_AUTHED
        };
        let header = CMsgProtoBufHeader {
            target_job_name: Some(method.to_string()),
            ..Default::default()
        };
        let reply = self.request_with(emsg, header, req).await?;
        reply.check().map_err(|e| service_result_error(method, e))?.body()
    }
}

// Authentication error detail is server-controlled and can contain credentials
// or request URLs; retain the numeric classification for retry/drop decisions.
fn service_result_error(method: &str, error: Error) -> Error {
    match error {
        Error::EResult(code, _) if method.starts_with("Authentication.") => {
            let detail = if method == "Authentication.GenerateAccessTokenForApp#1"
                && matches!(code, crate::eresult::ACCESS_DENIED | crate::eresult::INVALID_PASSWORD)
            {
                "Sign in again to use online services; downloaded files are unchanged."
            } else { "" };
            Error::EResult(code, detail.to_string())
        }
        other => other,
    }
}

// DNS and TCP share one future. TLS and the HTTP Upgrade likewise
// complete together. Never pass endpoint or peer-controlled text to logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage { DirectTcp, ProxyTcp, ProxyConnect, TlsWebSocket }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome { Complete, Failed, TimedOut, TlsFailure, UpgradeRejected, Interrupted }

fn report_stage(stage: Stage, outcome: Outcome, elapsed: Duration) {
    let elapsed_ms = elapsed.as_millis() as u64;
    if outcome == Outcome::Complete {
        tracing::info!(?stage, ?outcome, elapsed_ms, "CM connection stage");
    } else {
        tracing::warn!(?stage, ?outcome, elapsed_ms, "CM connection stage");
    }
}

// The session owns both its deadline and user cancellation. If the caller
// drops this future, record the interrupted stage without guessing why.
struct Measurement<F: FnMut(Stage, Outcome, Duration)> {
    stage: Stage,
    outcome: Outcome,
    start: Instant,
    report: F,
}

impl<F: FnMut(Stage, Outcome, Duration)> Drop for Measurement<F> {
    fn drop(&mut self) {
        (self.report)(self.stage, self.outcome, self.start.elapsed());
    }
}

async fn measured<T>(
    stage: Stage, work: impl Future<Output = Result<T>>, report: impl FnMut(Stage, Outcome, Duration),
) -> Result<T> {
    let mut timer = Measurement { stage, outcome: Outcome::Interrupted, start: Instant::now(), report };
    let result = work.await;
    timer.outcome = match &result {
        Ok(_) => Outcome::Complete,
        Err(Error::Timeout) if stage == Stage::TlsWebSocket => Outcome::TimedOut,
        Err(Error::WebSocket(WsError::Tls(_))) => Outcome::TlsFailure,
        Err(Error::WebSocket(WsError::Http(_))) => Outcome::UpgradeRejected,
        Err(_) => Outcome::Failed,
    };
    result
}

/// Only a typed underlying I/O timeout is eligible. Native TLS may wrap it;
/// ambiguous TLS/certificate failures and arbitrary error text stay untouched.
fn has_typed_io_timeout(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            return io.kind() == std::io::ErrorKind::TimedOut;
        }
        let Some(source) = error.source() else { return false };
        error = source;
    }
}

fn cm_handshake_error(error: Error) -> Error {
    let timed_out = match &error {
        Error::WebSocket(WsError::Io(io)) => io.kind() == std::io::ErrorKind::TimedOut,
        Error::WebSocket(WsError::Tls(tls)) => has_typed_io_timeout(tls),
        _ => false,
    };
    // Session owns retries and cancellation. Return its existing typed,
    // retryable timeout without adding a second dial, timer, or fallback here.
    if timed_out { Error::Timeout } else { error }
}

async fn connect_steps<S, W, P, H>(
    via_proxy: bool, dial: impl Future<Output = Result<S>>,
    tunnel: impl FnOnce(S) -> P, handshake: impl FnOnce(S) -> H,
    mut report: impl FnMut(Stage, Outcome, Duration),
) -> Result<W>
where
    P: Future<Output = Result<S>>,
    H: Future<Output = Result<W>>,
{
    let stage = if via_proxy { Stage::ProxyTcp } else { Stage::DirectTcp };
    let mut tcp = measured(stage, dial, &mut report).await?;
    if via_proxy {
        tcp = measured(Stage::ProxyConnect, tunnel(tcp), &mut report).await?;
    }
    let upgrade = async { handshake(tcp).await.map_err(cm_handshake_error) };
    measured(Stage::TlsWebSocket, upgrade, report).await
}

/// Unified proxy resolution shared across Steam CM (`net::Connection`) and
/// CDN (`depot::Cdn`) so Clash/mihomo egress is identical for both transports.
///
/// Precedence:
/// 1. `STEAMINRUST_PROXY` (`"direct"` / `"none"` forces direct; otherwise explicit proxy URL).
/// 2. Ambient `HTTPS_PROXY` / `https_proxy` / `HTTP_PROXY` / `http_proxy` / `ALL_PROXY` / `all_proxy`,
///    honoring `NO_PROXY` / `no_proxy` bypass rules for `target_host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyResolution {
    Direct,
    Url(String),
}

fn strip_host_port(endpoint: &str) -> &str {
    let trimmed = endpoint.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(trimmed)
    } else {
        trimmed.split(':').next().unwrap_or(trimmed)
    }
}

fn no_proxy_matches(target_host: &str, no_proxy: &str) -> bool {
    let host = strip_host_port(target_host).to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    for raw_entry in no_proxy.split(',') {
        let entry = raw_entry.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let pattern = strip_host_port(&entry);
        if let Some(suffix) = pattern.strip_prefix('.') {
            if host == suffix || host.ends_with(&format!(".{suffix}")) {
                return true;
            }
        } else if host == pattern || host.ends_with(&format!(".{pattern}")) {
            return true;
        }
    }
    false
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        Some(trimmed.to_string())
    } else {
        Some(format!("http://{trimmed}"))
    }
}

fn resolve_proxy_from_values(
    target_host: &str,
    explicit: Option<&str>,
    ambient: Option<&str>,
    no_proxy: Option<&str>,
) -> ProxyResolution {
    if let Some(raw) = explicit.map(str::trim).filter(|v| !v.is_empty()) {
        if raw.eq_ignore_ascii_case("direct") || raw.eq_ignore_ascii_case("none") {
            return ProxyResolution::Direct;
        }
        return normalize_proxy_url(raw)
            .map(ProxyResolution::Url)
            .unwrap_or(ProxyResolution::Direct);
    }
    if let Some(np) = no_proxy.filter(|v| !v.trim().is_empty()) {
        if no_proxy_matches(target_host, np) {
            return ProxyResolution::Direct;
        }
    }
    ambient
        .and_then(normalize_proxy_url)
        .map(ProxyResolution::Url)
        .unwrap_or(ProxyResolution::Direct)
}

/// Resolve the effective proxy for `target_host` using the unified precedence
/// (`STEAMINRUST_PROXY` > system proxy honoring `NO_PROXY`).
pub fn resolve_proxy_for_host(target_host: &str) -> ProxyResolution {
    let explicit = std::env::var("STEAMINRUST_PROXY").ok();
    let ambient = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    let no_proxy = ["NO_PROXY", "no_proxy"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    resolve_proxy_from_values(
        target_host,
        explicit.as_deref(),
        ambient.as_deref(),
        no_proxy.as_deref(),
    )
}

/// Resolve the effective proxy for Steam CDN hosts, matching CM proxy parity.
pub fn resolve_steam_proxy() -> ProxyResolution {
    resolve_proxy_for_host("steamcontent.com")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProxyTarget {
    dial_addr: String,
    auth_header: Option<String>,
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn parse_proxy_target(raw: &str) -> Option<ProxyTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let (default_port, after_scheme) = if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower.starts_with("socks") {
            tracing::warn!("CM WebSocket transport does not support SOCKS proxy; connecting directly");
            return None;
        }
        match lower.as_str() {
            "http" => (80u16, rest),
            "https" => (443u16, rest),
            _ => return None,
        }
    } else {
        (80u16, trimmed)
    };
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    if authority.is_empty() {
        return None;
    }
    let (auth_header, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hp)) => {
            if userinfo.chars().any(char::is_control) {
                return None;
            }
            (Some(format!("Basic {}", base64_encode(userinfo.as_bytes()))), hp)
        }
        None => (None, authority),
    };
    if hostport.is_empty() || hostport.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let dial_addr = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let after = &hostport[close + 1..];
        if after.is_empty() {
            format!("{hostport}:{default_port}")
        } else if let Some(port) = after.strip_prefix(':') {
            port.parse::<u16>().ok()?;
            hostport.to_string()
        } else {
            return None;
        }
    } else if let Some((host, port)) = hostport.rsplit_once(':') {
        if host.is_empty() {
            return None;
        }
        port.parse::<u16>().ok()?;
        hostport.to_string()
    } else {
        format!("{hostport}:{default_port}")
    };
    Some(ProxyTarget { dial_addr, auth_header })
}

/// Parsed HTTP CONNECT proxy target (`host:port` + optional Basic auth) for the Steam CM connection.
fn proxy_target_for_endpoint(endpoint: &str) -> Option<ProxyTarget> {
    let ProxyResolution::Url(raw) = resolve_proxy_for_host(endpoint) else {
        return None;
    };
    parse_proxy_target(&raw)
}

fn parse_connect_status(head: &[u8]) -> std::result::Result<u16, ProxyTunnelError> {
    let status_line_end = head
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(head.len());
    let line = std::str::from_utf8(&head[..status_line_end])
        .map_err(|_| ProxyTunnelError::MalformedStatusLine)?;
    let mut parts = line.split_ascii_whitespace();
    let version = parts.next().ok_or(ProxyTunnelError::MalformedStatusLine)?;
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(ProxyTunnelError::MalformedStatusLine);
    }
    let code_str = parts.next().ok_or(ProxyTunnelError::MalformedStatusLine)?;
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ProxyTunnelError::MalformedStatusLine);
    }
    code_str
        .parse::<u16>()
        .map_err(|_| ProxyTunnelError::MalformedStatusLine)
}

/// A TCP tunnel to `endpoint` through an HTTP proxy (`CONNECT`).
async fn tunnel_with_config(
    mut tcp: tokio::net::TcpStream,
    endpoint: &str,
    proxy_auth: Option<&str>,
    timeout: Duration,
) -> Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if endpoint.is_empty() || endpoint.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Error::Io(ProxyTunnelError::InvalidProxyConfig.into_io_error()));
    }
    let mut req = format!("CONNECT {endpoint} HTTP/1.1\r\nHost: {endpoint}\r\n");
    if let Some(auth) = proxy_auth {
        if auth.chars().any(char::is_control) {
            return Err(Error::Io(ProxyTunnelError::InvalidProxyConfig.into_io_error()));
        }
        req.push_str("Proxy-Authorization: ");
        req.push_str(auth);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");

    let handshake = async {
        tcp.write_all(req.as_bytes()).await?;
        let mut head = Vec::with_capacity(128);
        let mut byte = [0u8; 1];
        // Read byte-by-byte so zero bytes past `\r\n\r\n` (TLS ServerHello) are consumed.
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= MAX_PROXY_HEADER_BYTES {
                return Err(Error::Io(ProxyTunnelError::OversizedHeader.into_io_error()));
            }
            if tcp.read(&mut byte).await? == 0 {
                return Err(Error::Io(ProxyTunnelError::TruncatedResponse.into_io_error()));
            }
            head.push(byte[0]);
        }
        let code = parse_connect_status(&head)
            .map_err(|e| Error::Io(e.into_io_error()))?;
        match code {
            200..=299 => Ok(tcp),
            407 => Err(Error::Io(ProxyTunnelError::AuthRequired.into_io_error())),
            408 | 425 | 429 | 500 | 502 | 503 | 504 => {
                Err(Error::Io(ProxyTunnelError::GatewayStatus(code).into_io_error()))
            }
            other => Err(Error::Io(ProxyTunnelError::RefusedStatus(other).into_io_error())),
        }
    };

    tokio::time::timeout(timeout, handshake)
        .await
        .map_err(|_| Error::Io(ProxyTunnelError::TimedOut.into_io_error()))?
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    #[cfg(test)]
    fn end_transport(&self) {
        self.end_transport_with(CloseReason::AlreadyClosed);
    }

    fn end_transport_with(&self, reason: CloseReason) {
        {
            let mut slot = lock_unpoisoned(&self.close_reason);
            if slot.is_none() {
                *slot = Some(reason);
            }
        }
        self.ended.store(true, Ordering::Release);
        lock_unpoisoned(&self.jobs).clear();
    }

    fn route(&self, p: Packet, events: &mpsc::UnboundedSender<Packet>) {
        tracing::debug!("<- {}", emsg::name(p.emsg));
        let target = p.header.jobid_target.unwrap_or(NO_JOB);
        if target != NO_JOB {
            if let Some(tx) = lock_unpoisoned(&self.jobs).get(&target) {
                let _ = tx.send(p);
                return;
            }
        }
        let _ = events.send(p);
    }
}

/// Removes a job from the routing table when the request finishes or is dropped.
struct JobGuard {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        lock_unpoisoned(&self.inner.jobs).remove(&self.id);
    }
}

fn decode_ws_frame(data: &[u8]) -> Result<crate::packet::DecodedFrame> {
    Packet::decode_frame(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::future::{pending, ready};

    #[test]
    fn wave5_access_token_rejection_keeps_classification_not_provider_detail() {
        let e = service_result_error("Authentication.GenerateAccessTokenForApp#1",
            Error::EResult(crate::eresult::ACCESS_DENIED, "synthetic-sensitive-detail".into()));
        assert!(matches!(&e, Error::EResult(code, _) if *code == crate::eresult::ACCESS_DENIED));
        assert!(e.to_string().contains("Sign in again"));
        assert!(!e.to_string().contains("synthetic-sensitive-detail"));
        assert!(matches!(service_result_error("Authentication.GenerateAccessTokenForApp#1", Error::Timeout), Error::Timeout));
    }

    #[test]
    fn wave5_disconnect_wakes_pending_jobs_and_rejects_new_sends() {
        let (out, _rx) = mpsc::unbounded_channel();
        let c = Connection { inner: Arc::new(Inner {
            endpoint: String::new(), ended: AtomicBool::new(false),
            close_reason: Mutex::new(None), out,
            jobs: Mutex::new(HashMap::new()), next_job: AtomicU64::new(1),
            steam_id: AtomicU64::new(0), session_id: AtomicI32::new(0),
        }) };
        let (_, mut jobs, _guard) = c.start_job();
        c.inner.end_transport();
        c.inner.end_transport(); // reader and writer may both observe the same outage
        assert!(c.is_closed());
        assert_eq!(c.close_reason(), Some(CloseReason::AlreadyClosed));
        assert!(matches!(jobs.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)));
        assert!(matches!(c.send(0, &CMsgProtoBufHeader::default()), Err(Error::Disconnected)));
    }

    #[test]
    fn cm_stages_distinguish_a_stalled_dial_from_a_stalled_upgrade() {
        use Outcome::{Complete, Interrupted};
        use Stage::{DirectTcp, TlsWebSocket};
        let mut log = Vec::new();
        let dial = connect_steps(
            false, pending::<Result<()>>(), |_| ready(Ok(())), |_| ready(Ok(())),
            |s, o, _| log.push((s, o)),
        );
        assert!(dial.now_or_never().is_none());
        assert_eq!(log, [(DirectTcp, Interrupted)]);

        log.clear();
        let handshake = connect_steps(
            false, ready(Ok(())), |_| ready(Ok(())), |_| pending::<Result<()>>(),
            |s, o, _| log.push((s, o)),
        );
        assert!(handshake.now_or_never().is_none());
        assert_eq!(log, [(DirectTcp, Complete), (TlsWebSocket, Interrupted)]);
    }

    #[test]
    fn cm_handshake_reports_typed_timeout_for_the_existing_retry_owner() {
        use std::io::{Error as IoError, ErrorKind};
        let mut log = Vec::new();
        let result = connect_steps(
            false,
            ready(Ok(())),
            |_| ready(Ok(())),
            |_| ready(Err::<(), _>(Error::WebSocket(WsError::Io(ErrorKind::TimedOut.into())))),
            |s, o, _| log.push((s, o)),
        ).now_or_never().unwrap();
        let error = result.unwrap_err();
        assert!(matches!(error, Error::Timeout));
        assert!(error.is_retryable());
        assert_eq!(log, [
            (Stage::DirectTcp, Outcome::Complete),
            (Stage::TlsWebSocket, Outcome::TimedOut),
        ]);

        // Message wording is not evidence, and non-timeout I/O keeps its type.
        let other = Error::WebSocket(WsError::Io(IoError::new(
            ErrorKind::PermissionDenied, "synthetic timed out text",
        )));
        assert!(matches!(cm_handshake_error(other),
            Error::WebSocket(WsError::Io(io)) if io.kind() == ErrorKind::PermissionDenied));
    }

    #[test]
    fn cm_handshake_timeout_requires_a_typed_io_cause() {
        use std::io::{Error as IoError, ErrorKind};
        #[derive(Debug, thiserror::Error)]
        #[error("synthetic handshake wrapper")]
        struct Wrapped(#[source] IoError);

        assert!(has_typed_io_timeout(&Wrapped(ErrorKind::TimedOut.into())));
        assert!(!has_typed_io_timeout(&Wrapped(IoError::new(
            ErrorKind::InvalidData, "synthetic certificate failure; not a timeout",
        ))));
    }

    #[test]
    fn cm_stages_preserve_proxy_errors_and_leave_retry_to_the_caller() {
        use Outcome::{Complete, Failed};
        use Stage::{DirectTcp, ProxyConnect, ProxyTcp, TlsWebSocket};
        let mut log = Vec::new();
        let blocked = connect_steps(
            true, ready(Ok(())), |_| ready(Err(Error::Disconnected)), |_| ready(Ok(())),
            |s, o, _| log.push((s, o)),
        );
        assert!(matches!(blocked.now_or_never(), Some(Err(Error::Disconnected))));
        assert_eq!(log, [(ProxyTcp, Complete), (ProxyConnect, Failed)]);

        for proxy in [false, true] {
            log.clear();
            let attempt = connect_steps(
                proxy, ready(Ok(1)), |n| ready(Ok(n + 1)), |n| ready(Ok(n * 10)),
                |s, o, _| log.push((s, o)),
            );
            assert_eq!(attempt.now_or_never().unwrap().unwrap(), if proxy { 20 } else { 10 });
            if proxy {
                assert_eq!(log, [(ProxyTcp, Complete), (ProxyConnect, Complete), (TlsWebSocket, Complete)]);
            } else {
                assert_eq!(log, [(DirectTcp, Complete), (TlsWebSocket, Complete)]);
            }
        }
    }

    #[test]
    fn rejects_oversized_ws_frame_before_decode() {
        let huge = vec![0u8; crate::packet::MAX_MULTI_UNZIPPED + 1];
        assert!(decode_ws_frame(&huge).is_err());
    }

    #[test]
    fn lock_unpoisoned_recovers_after_panic() {
        let mutex = Arc::new(Mutex::new(HashMap::<u64, u32>::new()));
        let clone = Arc::clone(&mutex);
        let _ = std::thread::spawn(move || {
            let mut guard = clone.lock().unwrap();
            guard.insert(1, 42);
            panic!("poison job map");
        })
        .join();
        assert!(mutex.is_poisoned());
        let guard = lock_unpoisoned(&mutex);
        assert_eq!(guard.get(&1), Some(&42));
    }

    #[test]
    fn proxy_resolution_precedence_and_no_proxy_matching() {
        // Explicit STEAMINRUST_PROXY overrides ambient proxy and NO_PROXY.
        assert_eq!(
            resolve_proxy_from_values(
                "cm01-hkg1.cm.steampowered.com:443",
                Some("127.0.0.1:7890"),
                Some("http://10.0.0.1:8080"),
                Some("*"),
            ),
            ProxyResolution::Url("http://127.0.0.1:7890".into())
        );
        // Explicit "direct" / "none" disables ambient proxy.
        assert_eq!(
            resolve_proxy_from_values("steamcontent.com", Some("direct"), Some("http://127.0.0.1:7890"), None),
            ProxyResolution::Direct
        );
        assert_eq!(
            resolve_proxy_from_values("steamcontent.com", Some("NONE"), Some("http://127.0.0.1:7890"), None),
            ProxyResolution::Direct
        );
        // Ambient proxy applies when STEAMINRUST_PROXY is unset and host is not in NO_PROXY.
        assert_eq!(
            resolve_proxy_from_values(
                "cache1-hkg1.steamcontent.com",
                None,
                Some("http://127.0.0.1:7890"),
                Some("localhost,127.0.0.1,.local"),
            ),
            ProxyResolution::Url("http://127.0.0.1:7890".into())
        );
        // NO_PROXY suffix match bypasses ambient proxy.
        assert_eq!(
            resolve_proxy_from_values(
                "cache1-sha1.steamcontent.com:443",
                None,
                Some("http://127.0.0.1:7890"),
                Some("localhost,.steamcontent.com"),
            ),
            ProxyResolution::Direct
        );
        assert!(Connection::closed().is_closed());
        assert_eq!(Connection::closed().close_reason(), Some(CloseReason::AlreadyClosed));
    }

    #[test]
    fn parse_proxy_target_handles_case_ipv6_default_ports_auth_and_rejects_control_chars() {
        assert_eq!(
            parse_proxy_target("HTTP://127.0.0.1:7890/"),
            Some(ProxyTarget { dial_addr: "127.0.0.1:7890".into(), auth_header: None })
        );
        assert_eq!(
            parse_proxy_target("http://127.0.0.1"),
            Some(ProxyTarget { dial_addr: "127.0.0.1:80".into(), auth_header: None })
        );
        assert_eq!(
            parse_proxy_target("https://[::1]"),
            Some(ProxyTarget { dial_addr: "[::1]:443".into(), auth_header: None })
        );
        assert_eq!(
            parse_proxy_target("http://[::1]:7890"),
            Some(ProxyTarget { dial_addr: "[::1]:7890".into(), auth_header: None })
        );
        let with_auth = parse_proxy_target("http://alice:s3cr3t@127.0.0.1:7890").unwrap();
        assert_eq!(with_auth.dial_addr, "127.0.0.1:7890");
        assert_eq!(with_auth.auth_header.as_deref(), Some("Basic YWxpY2U6czNjcjN0"));
        assert_eq!(parse_proxy_target("socks5://127.0.0.1:1080"), None);
        assert_eq!(parse_proxy_target("http://127.0.0.1:7890\r\nX-Inject: 1"), None);
    }

    async fn run_mock_proxy_response(raw_response: Vec<u8>) -> (Result<tokio::net::TcpStream>, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = [0u8; 1024];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let _ = req_tx.send(String::from_utf8_lossy(&buf[..n]).into_owned());
            let _ = sock.write_all(&raw_response).await;
            let _ = sock.shutdown().await;
        });
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let res = tunnel_with_config(
            tcp,
            "cm01-hkg1.cm.steampowered.com:443",
            Some("Basic YWxpY2U6czNjcjN0"),
            Duration::from_secs(2),
        )
        .await;
        let received = req_rx.await.unwrap_or_default();
        (res, received)
    }

    #[tokio::test]
    async fn proxy_tunnel_classifies_200_502_503_504_407_403_half_packet_oversized_and_timeout() {
        use tokio::io::AsyncReadExt;

        // 200 OK preserves trailing bytes immediately after \r\n\r\n (never over-reads TLS ServerHello).
        let (ok_res, sent_req) = run_mock_proxy_response(
            b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: test\r\n\r\nTLS_BYTES".to_vec(),
        )
        .await;
        assert!(sent_req.contains("CONNECT cm01-hkg1.cm.steampowered.com:443 HTTP/1.1\r\n"));
        assert!(sent_req.contains("Proxy-Authorization: Basic YWxpY2U6czNjcjN0\r\n"));
        let mut stream = ok_res.unwrap();
        let mut tail = Vec::new();
        stream.read_to_end(&mut tail).await.unwrap();
        assert_eq!(tail, b"TLS_BYTES", "tunnel must not consume bytes past \\r\\n\\r\\n");

        // HTTP 502/503/504 gateway failures -> retryable ProxyGateway with exact status & ConnectionReset.
        for code in [502u16, 503, 504] {
            let (res, _) = run_mock_proxy_response(
                format!("HTTP/1.1 {code} Gateway Error\r\nContent-Length: 0\r\n\r\n").into_bytes(),
            )
            .await;
            let err = res.unwrap_err();
            let diag = err.diagnostic();
            assert_eq!(diag.class, ErrorClass::ProxyGateway, "code={code}");
            assert!(diag.retryable, "code={code} must be retryable");
            assert_eq!(diag.http_status, Some(code));
            assert!(err.is_proxy_or_transport_drop());
            assert!(matches!(err, Error::Io(ref e) if e.kind() == std::io::ErrorKind::ConnectionReset));
        }

        // HTTP 407 Proxy Auth Required -> terminal ProxyAuthRequired (NOT PermissionDenied).
        let (res_407, _) = run_mock_proxy_response(
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n".to_vec(),
        )
        .await;
        let err_407 = res_407.unwrap_err();
        assert_eq!(err_407.classify(), ErrorClass::ProxyAuthRequired);
        assert!(!err_407.is_retryable());
        assert_eq!(err_407.http_status(), Some(407));
        assert!(matches!(err_407, Error::Io(ref e) if e.kind() == std::io::ErrorKind::Other));

        // HTTP 403 Forbidden -> terminal ProxyRefused.
        let (res_403, _) = run_mock_proxy_response(b"HTTP/1.1 403 Forbidden\r\n\r\n".to_vec()).await;
        let err_403 = res_403.unwrap_err();
        assert_eq!(err_403.classify(), ErrorClass::ProxyRefused);
        assert!(!err_403.is_retryable());
        assert_eq!(err_403.http_status(), Some(403));

        // Half-packet / truncated CONNECT response (EOF before \r\n\r\n) -> retryable ProxyDrop.
        let (res_half, _) = run_mock_proxy_response(b"HTTP/1.1 200 Connection Esta".to_vec()).await;
        let err_half = res_half.unwrap_err();
        assert_eq!(err_half.classify(), ErrorClass::ProxyDrop);
        assert!(err_half.is_retryable());
        assert!(err_half.is_proxy_or_transport_drop());
        assert!(matches!(err_half, Error::Io(ref e) if e.kind() == std::io::ErrorKind::ConnectionReset));

        // Malformed status line -> terminal Protocol error.
        let (res_mal, _) = run_mock_proxy_response(b"GARBAGE 200 OK\r\n\r\n".to_vec()).await;
        let err_mal = res_mal.unwrap_err();
        assert_eq!(err_mal.classify(), ErrorClass::Protocol);
        assert!(!err_mal.is_retryable());

        // Oversized header (>8 KiB without \r\n\r\n) -> terminal Protocol error.
        let (res_big, _) = run_mock_proxy_response(vec![b'A'; MAX_PROXY_HEADER_BYTES + 64]).await;
        let err_big = res_big.unwrap_err();
        assert_eq!(err_big.classify(), ErrorClass::Protocol);
        assert!(!err_big.is_retryable());

        // Stalled proxy -> retryable Timeout.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stall = tokio::spawn(async move {
            if let Ok((_sock, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let err_to = tunnel_with_config(tcp, "cm.invalid:443", None, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err_to.classify(), ErrorClass::Timeout);
        assert!(err_to.is_retryable());
    }

    #[test]
    fn net_error_classification_distinguishes_retryable_vs_terminal_faults() {
        use tokio_tungstenite::tungstenite::error::ProtocolError;

        let ws_reset = Error::WebSocket(WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake));
        assert_eq!(ws_reset.classify(), ErrorClass::TransportDrop);
        assert!(ws_reset.is_retryable());

        let ws_502 = Error::WebSocket(WsError::Http(Box::new(
            tokio_tungstenite::tungstenite::http::Response::builder()
                .status(502)
                .body(None)
                .unwrap(),
        )));
        assert_eq!(ws_502.classify(), ErrorClass::ProxyGateway);
        assert!(ws_502.is_retryable());
        assert_eq!(ws_502.http_status(), Some(502));

        let ws_403 = Error::WebSocket(WsError::Http(Box::new(
            tokio_tungstenite::tungstenite::http::Response::builder()
                .status(403)
                .body(None)
                .unwrap(),
        )));
        assert_eq!(ws_403.classify(), ErrorClass::Auth);
        assert!(!ws_403.is_retryable());

        let er_busy = Error::EResult(crate::eresult::SERVICE_UNAVAILABLE, String::new());
        assert_eq!(er_busy.classify(), ErrorClass::ServiceTransient);
        assert!(er_busy.is_retryable());

        let er_expired = Error::EResult(crate::eresult::EXPIRED, String::new());
        assert_eq!(er_expired.classify(), ErrorClass::Auth);
        assert!(!er_expired.is_retryable());
        assert_eq!(er_expired.diagnostic().eresult, Some(crate::eresult::EXPIRED));
    }
}
