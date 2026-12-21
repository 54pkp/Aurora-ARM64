//! A live CM connection. Cheap to clone; all clones share one socket.

use crate::{Error, Packet, Result, emsg};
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

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: String,
    ended: AtomicBool,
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
        let proxy = proxy_for_endpoint(endpoint);
        let via_proxy = proxy.is_some();
        let address = match proxy {
            Some(p) => p, // Do not resolve the CM locally for a CONNECT tunnel.
            None => {
                let uri = request.uri();
                let host = uri.host().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing CM host"))?;
                format!("{host}:{}", uri.port_u16().unwrap_or(443))
            }
        };
        let dial = async {
            let tcp = tokio::net::TcpStream::connect(address).await.map_err(|e| {
                if via_proxy { Error::Io(e) } else { Error::WebSocket(WsError::Io(e)) }
            })?;
            if let Ok(peer) = tcp.peer_addr() {
                tracing::info!(ipv6 = peer.is_ipv6(), "CM transport connected");
            }
            Ok(tcp)
        };
        // Pass the original WSS request, including its hostname, through
        // the same native TLS and WebSocket validation on either route.
        let (ws, _) = connect_steps(
            via_proxy, dial, |tcp| tunnel(tcp, endpoint),
            |tcp| async move { Ok(tokio_tungstenite::client_async_tls(request, tcp).await?) },
            report_stage,
        ).await?;
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let inner = Arc::new(Inner {
            endpoint: endpoint.to_string(),
            ended: AtomicBool::new(false),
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
            let drain = async {
                while let Some(frame) = out_rx.recv().await {
                    if sink.send(WsMessage::Binary(frame.into())).await.is_err() {
                        tracing::warn!("CM send failed");
                        return;
                    }
                }
                // Best effort on orderly client shutdown only.
                let _ = tokio::time::timeout(Duration::from_secs(1), sink.close()).await;
            };
            tokio::select! { _ = &mut reader_gone => {}, _ = drain => {} }
            if let Some(inner) = writer.upgrade() { inner.end_transport(); }
            drop(writer_done);
        });

        // Reader: decode frames, route job replies, forward everything else.
        let reader = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(msg) = tokio::select! {
                _ = &mut writer_gone => None,
                msg = stream.next() => msg,
            } {
                let data = match msg {
                    Ok(WsMessage::Binary(b)) => b,
                    Ok(WsMessage::Close(_)) => {
                        tracing::info!("CM server closed connection");
                        break;
                    }
                    Ok(_) => continue,
                    Err(_) => {
                        tracing::warn!("CM socket error");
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
                    Err(_) => tracing::warn!("bad CM frame"),
                }
            }
            // Dropping senders wakes every pending request with Disconnected.
            if let Some(inner) = reader.upgrade() { inner.end_transport(); }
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
enum Outcome { Complete, Failed, TlsFailure, UpgradeRejected, Interrupted }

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
        Err(Error::WebSocket(WsError::Tls(_))) => Outcome::TlsFailure,
        Err(Error::WebSocket(WsError::Http(_))) => Outcome::UpgradeRejected,
        Err(_) => Outcome::Failed,
    };
    result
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
    measured(Stage::TlsWebSocket, handshake(tcp), report).await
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

/// `host:port` of the HTTP CONNECT proxy for the Steam CM connection.
fn proxy_for_endpoint(endpoint: &str) -> Option<String> {
    let ProxyResolution::Url(raw) = resolve_proxy_for_host(endpoint) else {
        return None;
    };
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("socks") {
        tracing::warn!("CM WebSocket transport does not support SOCKS proxy; connecting directly");
        return None;
    }
    let rest = raw
        .trim()
        .strip_prefix("http://")
        .or_else(|| raw.trim().strip_prefix("https://"))
        .unwrap_or(raw.trim());
    let host = rest.split('/').next().unwrap_or(rest);
    (!host.is_empty()).then(|| host.to_string())
}

/// A TCP tunnel to `endpoint` through an HTTP proxy (`CONNECT`).
async fn tunnel(mut tcp: tokio::net::TcpStream, endpoint: &str) -> Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tcp.write_all(format!("CONNECT {endpoint} HTTP/1.1\r\nHost: {endpoint}\r\n\r\n").as_bytes()).await?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if tcp.read(&mut byte).await? == 0 || head.len() > 8192 {
            return Err(Error::Io(std::io::Error::new(std::io::ErrorKind::ConnectionAborted, "proxy closed the connection")));
        }
        head.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&head);
    if !status.lines().next().is_some_and(|l| l.split_whitespace().nth(1) == Some("200")) {
        return Err(Error::Io(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "proxy refused the connection")));
    }
    Ok(tcp)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    fn end_transport(&self) {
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
            endpoint: String::new(), ended: AtomicBool::new(false), out,
            jobs: Mutex::new(HashMap::new()), next_job: AtomicU64::new(1),
            steam_id: AtomicU64::new(0), session_id: AtomicI32::new(0),
        }) };
        let (_, mut jobs, _guard) = c.start_job();
        c.inner.end_transport();
        c.inner.end_transport(); // reader and writer may both observe the same outage
        assert!(c.is_closed());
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
    }
}
