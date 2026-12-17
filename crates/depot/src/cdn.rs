//! Content servers (Steam's CDN). Servers are ranked by the download speed
//! measured on real chunks, and a failing server is skipped automatically.
//!
//! [`Cdn::rank`] only gives a starting order (quickest to answer). While
//! downloading, every chunk's speed updates its server's average, the
//! fastest server takes the requests, and one in eight goes to one of the
//! next ones so a server that got faster (or the first one, slower) is noticed.

use crate::{Error, Result};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct Server {
    pub host: String,
    pub https: bool,
    /// Steam's reported load (lower is better).
    pub load: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthToken {
    /// Raw query string returned by Steam's `GetCDNAuthToken` (with or without leading `?`).
    pub token: String,
    /// Optional Unix timestamp (seconds) when the token expires.
    pub expiration_time: Option<u32>,
}

pub type TokenFuture = Pin<Box<dyn Future<Output = std::result::Result<Option<AuthToken>, String>> + Send>>;

pub trait AuthTokenProvider: Send + Sync {
    fn token(&self, depot: u32, host: &str) -> TokenFuture;
}

#[derive(Debug, Clone)]
struct CachedToken {
    query: String,
    expiration_time: Option<u32>,
}

impl CachedToken {
    fn is_expired(&self) -> bool {
        let Some(exp) = self.expiration_time.filter(|&t| t > 0) else {
            return false;
        };
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return false;
        };
        now.as_secs() >= (exp as u64).saturating_sub(30)
    }
}

pub struct Cdn {
    http: reqwest::Client,
    /// Servers best-first, with their average download speed in bytes/s
    /// (0 until measured); reordered as we learn which are fast.
    servers: Mutex<Vec<(Server, f64)>>,
    requests: AtomicUsize,
    auth: Option<Arc<dyn AuthTokenProvider>>,
    tokens: Mutex<HashMap<(u32, String), CachedToken>>,
    /// Per-`(depot, host)` cooldown after HTTP 401/403 persists past a fresh
    /// auth-token refresh, preventing tight retry loops against a broken edge.
    auth_cooldown: Mutex<HashMap<(u32, String), Instant>>,
    #[cfg(test)]
    scheme: &'static str,
    #[cfg(test)]
    retry_backoff: Duration,
    #[cfg(test)]
    auth_cooldown_duration: Duration,
}

/// Servers that share the requests while being measured.
const POOL: usize = 4;
/// Maximum number of servers to probe when the initial pool's fastest server is slow.
const MAX_POOL: usize = 12;
/// Speed threshold (2 MB/s) below which we expand probing beyond [`POOL`].
const SLOW_LEADER_BPS: f64 = 2.0 * 1_048_576.0;
/// Downloads smaller than this say more about latency than speed.
const MIN_SAMPLE: usize = 64 << 10;
/// How long to bypass a `(depot, host)` pair after HTTP 401/403 persists past token refresh.
const AUTH_COOLDOWN: Duration = Duration::from_secs(60);

/// Canonical user-facing notice key when CDN authorization fails and Aurora
/// fails over to another content server.
pub const CDN_AUTH_EXPIRED_NOTICE: &str = "CDN authorization expired. Retrying on another server…";

impl Error {
    /// Returns `true` when this error is an HTTP 401/403 CDN authorization rejection.
    pub fn is_auth_forbidden(&self) -> bool {
        matches!(self, Self::Http(err) if access_denied(err.status()))
    }
}

/// Classify whether a [`depot::Error`] represents an HTTP 401/403 CDN auth rejection.
pub fn is_auth_forbidden(error: &Error) -> bool {
    error.is_auth_forbidden()
}

/// Return the canonical localized notice key when `error` is a CDN 401/403 rejection.
pub fn auth_retry_notice(error: &Error) -> Option<&'static str> {
    error.is_auth_forbidden().then_some(CDN_AUTH_EXPIRED_NOTICE)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn sanitize_log_detail(detail: &str) -> &str {
    detail.split(['?', '&', '\r', '\n']).next().unwrap_or("")
}

pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

// Manifest paths contain a request code. Strip the URL before retaining a
// failure for a retry or passing it to the client (including Debug output).
fn http_error(error: reqwest::Error) -> Error {
    Error::Http(error.without_url())
}

fn access_denied(status: Option<reqwest::StatusCode>) -> bool {
    matches!(status, Some(reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN))
}

fn format_auth_query(token: &str) -> Option<String> {
    let query = token.trim().trim_start_matches(['?', '&']);
    if query.is_empty() {
        None
    } else {
        Some(format!("?{query}"))
    }
}

impl Cdn {
    pub fn new(servers: Vec<Server>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Valve/Steam HTTP Client 1.0")
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(32)
            .https_only(true)
            // Downloads spread over many connections; HTTP/2 would put them
            // all on one.
            .http1_only()
            .build()
            .expect("http client");
        let mut s: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(|s| s.https && valid_host(&s.host))
            .map(|s| (s, 0.0))
            .collect();
        s.sort_by(|a, b| a.0.load.total_cmp(&b.0.load));
        Self {
            http,
            servers: Mutex::new(s),
            requests: AtomicUsize::new(0),
            auth: None,
            tokens: Mutex::new(HashMap::new()),
            auth_cooldown: Mutex::new(HashMap::new()),
            #[cfg(test)]
            scheme: "https",
            #[cfg(test)]
            retry_backoff: Duration::from_millis(250),
            #[cfg(test)]
            auth_cooldown_duration: AUTH_COOLDOWN,
        }
    }

    pub fn with_auth_provider(mut self, provider: Arc<dyn AuthTokenProvider>) -> Self {
        self.auth = Some(provider);
        self
    }

    #[cfg(test)]
    fn new_http_for_test(servers: Vec<Server>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Valve/Steam HTTP Client 1.0")
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .http1_only()
            .build()
            .expect("http client");
        let mut s: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(|s| valid_host(&s.host))
            .map(|s| (s, 0.0))
            .collect();
        s.sort_by(|a, b| a.0.load.total_cmp(&b.0.load));
        Self {
            http,
            servers: Mutex::new(s),
            requests: AtomicUsize::new(0),
            auth: None,
            tokens: Mutex::new(HashMap::new()),
            auth_cooldown: Mutex::new(HashMap::new()),
            scheme: "http",
            retry_backoff: Duration::ZERO,
            auth_cooldown_duration: AUTH_COOLDOWN,
        }
    }

    fn scheme(&self) -> &'static str {
        #[cfg(test)]
        {
            self.scheme
        }
        #[cfg(not(test))]
        {
            "https"
        }
    }

    fn retry_delay(&self, attempt: usize) -> Duration {
        #[cfg(test)]
        {
            self.retry_backoff.saturating_mul((attempt as u32) + 1)
        }
        #[cfg(not(test))]
        {
            Duration::from_millis(250 * (attempt as u64 + 1))
        }
    }

    fn build_url(&self, host: &str, path: &str, auth_query: Option<&str>) -> String {
        match auth_query {
            Some(query) => format!("{}://{}{}{}", self.scheme(), host, path, query),
            None => format!("{}://{}{}", self.scheme(), host, path),
        }
    }

    fn auth_cooldown_duration(&self) -> Duration {
        #[cfg(test)]
        {
            self.auth_cooldown_duration
        }
        #[cfg(not(test))]
        {
            AUTH_COOLDOWN
        }
    }

    pub fn is_in_auth_cooldown(&self, depot: u32, host: &str) -> bool {
        let now = Instant::now();
        let mut map = lock_unpoisoned(&self.auth_cooldown);
        let key = (depot, host.to_string());
        match map.get(&key) {
            Some(&until) if now < until => true,
            Some(_) => {
                map.remove(&key);
                false
            }
            None => false,
        }
    }

    fn mark_auth_cooldown(&self, depot: u32, host: &str) {
        let until = Instant::now() + self.auth_cooldown_duration();
        let mut map = lock_unpoisoned(&self.auth_cooldown);
        let now = Instant::now();
        map.retain(|_, &mut exp| exp > now);
        map.insert((depot, host.to_string()), until);
    }

    fn clear_auth_cooldown(&self, depot: u32, host: &str) {
        lock_unpoisoned(&self.auth_cooldown).remove(&(depot, host.to_string()));
    }

    fn invalidate_token(&self, depot: u32, host: &str) {
        lock_unpoisoned(&self.tokens).remove(&(depot, host.to_string()));
    }

    fn cached_token(&self, depot: u32, host: &str) -> Option<String> {
        let mut tokens = lock_unpoisoned(&self.tokens);
        let key = (depot, host.to_string());
        if let Some(entry) = tokens.get(&key) {
            if !entry.is_expired() {
                return Some(entry.query.clone());
            }
            tokens.remove(&key);
        }
        None
    }

    async fn refresh_token(&self, depot: u32, host: &str, previous: Option<&str>) -> Option<String> {
        let provider = self.auth.as_ref()?;
        match provider.token(depot, host).await {
            Ok(Some(auth)) => {
                let query = format_auth_query(&auth.token)?;
                {
                    let mut tokens = lock_unpoisoned(&self.tokens);
                    tokens.insert(
                        (depot, host.to_string()),
                        CachedToken { query: query.clone(), expiration_time: auth.expiration_time },
                    );
                }
                if previous == Some(query.as_str()) {
                    None
                } else {
                    Some(query)
                }
            }
            Ok(None) => {
                self.invalidate_token(depot, host);
                None
            }
            Err(e) => {
                let detail = sanitize_log_detail(&e);
                tracing::debug!(depot, host, detail, "CDN auth token fetch failed");
                None
            }
        }
    }

    pub fn server_count(&self) -> usize {
        lock_unpoisoned(&self.servers).len()
    }

    /// Starting order: the servers that answer a tiny request quickest first
    /// (Steam just takes the directory's order). Download speed takes over
    /// once chunks arrive (see [`Cdn::record`]).
    pub async fn rank(&self) {
        let list: Vec<Server> = lock_unpoisoned(&self.servers).iter().take(8).map(|s| s.0.clone()).collect();
        let scheme = self.scheme();
        let mut timed: Vec<(Server, f64)> = futures_util::future::join_all(list.into_iter().map(|s| {
            let http = self.http.clone();
            async move {
                let url = format!("{scheme}://{}/", s.host);
                let start = Instant::now();
                let ok = matches!(
                    tokio::time::timeout(Duration::from_secs(3), http.head(&url).send()).await,
                    Ok(Ok(_))
                );
                let ms = if ok { start.elapsed().as_secs_f64() * 1000.0 } else { 10_000.0 };
                (s, ms)
            }
        }))
        .await;
        if !timed.is_empty() {
            timed.sort_by(|a, b| a.1.total_cmp(&b.1));
            tracing::info!("fastest content server: {} ({:.0} ms)", timed[0].0.host, timed[0].1);
            let mut servers = lock_unpoisoned(&self.servers);
            let rest: Vec<(Server, f64)> = servers.drain(..).filter(|s| !timed.iter().any(|t| t.0.host == s.0.host)).collect();
            // Only an order: speeds start unmeasured.
            servers.extend(timed.into_iter().map(|(s, _)| (s, 0.0)));
            servers.extend(rest);
        }
    }

    #[cfg(test)]
    fn pick(&self, attempt: usize) -> Result<Server> {
        self.pick_unvisited(0, attempt, &[])
    }

    fn pick_unvisited(&self, depot: u32, attempt: usize, tried: &[String]) -> Result<Server> {
        let n = self.requests.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let cooled_down: std::collections::HashSet<String> = {
            let mut map = lock_unpoisoned(&self.auth_cooldown);
            map.retain(|_, &mut exp| exp > now);
            map.iter()
                .filter_map(|((d, host), _)| (*d == depot).then(|| host.clone()))
                .collect()
        };
        let servers = lock_unpoisoned(&self.servers);
        if servers.is_empty() {
            return Err(Error::NoServers);
        }
        let is_healthy = |s: &Server| !cooled_down.contains(&s.host);
        if attempt > 0 {
            if !tried.is_empty() {
                if let Some((s, _)) = servers
                    .iter()
                    .find(|(s, _)| is_healthy(s) && !tried.iter().any(|h| h == &s.host))
                {
                    return Ok(s.clone());
                }
                if let Some((s, _)) = servers.iter().find(|(s, _)| !tried.iter().any(|h| h == &s.host)) {
                    return Ok(s.clone());
                }
            }
            let len = servers.len();
            if let Some(i) = (0..len)
                .map(|offset| (attempt + offset) % len)
                .find(|&i| is_healthy(&servers[i].0))
            {
                return Ok(servers[i].0.clone());
            }
            return Ok(servers[attempt % len].0.clone());
        }
        let base_pool = servers.len().min(POOL);
        let pool = if servers[..base_pool].iter().all(|s| s.1 > 0.0) && servers[0].1 < SLOW_LEADER_BPS {
            servers.len().min(MAX_POOL)
        } else {
            base_pool
        };
        // Spread requests over unmeasured servers in the active pool so already-measured
        // slow servers aren't re-hit while unmeasured candidates remain.
        let unmeasured: Vec<usize> = servers[..pool]
            .iter()
            .enumerate()
            .filter_map(|(i, (s, speed))| (*speed == 0.0 && is_healthy(s)).then_some(i))
            .collect();
        if !unmeasured.is_empty() {
            return Ok(servers[unmeasured[n % unmeasured.len()]].0.clone());
        }
        let candidate = if pool > 1 && n % 8 == 0 {
            &servers[1 + ((n / 8) % (pool - 1))].0
        } else {
            &servers[0].0
        };
        if is_healthy(candidate) {
            return Ok(candidate.clone());
        }
        if let Some((healthy, _)) = servers.iter().find(|(s, _)| is_healthy(s)) {
            return Ok(healthy.clone());
        }
        Ok(candidate.clone())
    }

    /// A download of `bytes` from `host` took `took`: update its average
    /// speed and keep the list fastest first.
    fn record(&self, host: &str, bytes: usize, took: Duration) {
        if bytes < MIN_SAMPLE {
            return;
        }
        let speed = bytes as f64 / took.as_secs_f64().max(0.001);
        let mut servers = lock_unpoisoned(&self.servers);
        let Some(s) = servers.iter_mut().find(|s| s.0.host == host) else { return };
        s.1 = if s.1 == 0.0 { speed } else { s.1 * 0.8 + speed * 0.2 };
        let leader = servers[0].0.host.clone();
        // Stable: unmeasured servers keep their place after the measured ones.
        servers.sort_by(|a, b| b.1.total_cmp(&a.1));
        if servers[0].0.host != leader {
            tracing::info!("fastest content server now {} ({:.1} MB/s)", servers[0].0.host, servers[0].1 / 1_048_576.0);
        }
    }

    fn demote(&self, host: &str) {
        let mut servers = lock_unpoisoned(&self.servers);
        if let Some(i) = servers.iter().position(|s| s.0.host == host) {
            let mut s = servers.remove(i);
            // Measured as hopeless, so speed sorting keeps it last.
            s.1 = 1.0;
            servers.push(s);
        }
    }

    const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;
    const MAX_CHUNK_BYTES: usize = 32 * 1024 * 1024;

    async fn get(&self, depot: u32, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let mut last = None;
        let mut tried: Vec<String> = Vec::new();
        let max_attempts = self.server_count().clamp(1, 8);
        for attempt in 0..max_attempts {
            let s = self.pick_unvisited(depot, attempt, &tried)?;
            tried.push(s.host.clone());
            let mut refreshed_token = false;
            let mut auth_query = self.cached_token(depot, &s.host);
            let (server_err, immediate_failover) = loop {
                let url = self.build_url(&s.host, path, auth_query.as_deref());
                let start = Instant::now();
                match self.http.get(&url).send().await.and_then(|r| r.error_for_status()) {
                    Ok(mut r) => {
                        if r.content_length().is_some_and(|n| n > max_bytes as u64) {
                            return Err(Error::Format(format!("CDN response exceeds {} byte limit", max_bytes)));
                        }
                        let cap = r.content_length().map(|n| (n as usize).min(max_bytes)).unwrap_or(0);
                        let mut buf = Vec::with_capacity(cap);
                        let mut stream_err = None;
                        loop {
                            match r.chunk().await {
                                Ok(Some(chunk)) => {
                                    if buf.len().saturating_add(chunk.len()) > max_bytes {
                                        return Err(Error::Format(format!("CDN response exceeds {} byte limit", max_bytes)));
                                    }
                                    buf.extend_from_slice(&chunk);
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    stream_err = Some(http_error(e));
                                    break;
                                }
                            }
                        }
                        if let Some(e) = stream_err {
                            break (e, false);
                        } else {
                            self.clear_auth_cooldown(depot, &s.host);
                            self.record(&s.host, buf.len(), start.elapsed());
                            return Ok(buf);
                        }
                    }
                    Err(e) => {
                        if access_denied(e.status()) {
                            if !refreshed_token {
                                refreshed_token = true;
                                self.invalidate_token(depot, &s.host);
                                if let Some(fresh) = self.refresh_token(depot, &s.host, auth_query.as_deref()).await {
                                    auth_query = Some(fresh);
                                    continue;
                                }
                            }
                            self.invalidate_token(depot, &s.host);
                            self.mark_auth_cooldown(depot, &s.host);
                            tracing::warn!(depot, host = %s.host, "{CDN_AUTH_EXPIRED_NOTICE}");
                            break (http_error(e), true);
                        }
                        break (http_error(e), false);
                    }
                }
            };
            last = Some(server_err);
            self.demote(&s.host);
            if attempt + 1 < max_attempts && !immediate_failover {
                tokio::time::sleep(self.retry_delay(attempt)).await;
            }
        }
        Err(last.unwrap_or(Error::NoServers))
    }

    pub async fn manifest(&self, depot: u32, gid: u64, request_code: u64) -> Result<Vec<u8>> {
        let path = if request_code > 0 {
            format!("/depot/{depot}/manifest/{gid}/5/{request_code}")
        } else {
            format!("/depot/{depot}/manifest/{gid}/5")
        };
        self.get(depot, &path, Self::MAX_MANIFEST_BYTES).await
    }

    pub async fn chunk(&self, depot: u32, sha: &[u8]) -> Result<Vec<u8>> {
        self.get(depot, &format!("/depot/{depot}/chunk/{}", crate::chunk::hex(sha)), Self::MAX_CHUNK_BYTES).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_errors_never_retain_manifest_or_chunk_urls() {
        // Attach a synthetic URL to a local builder error. No socket or server.
        for path in ["manifest/2/5/private-code", "chunk/private-hash"] {
            let url = format!("https://cdn.invalid/depot/1/{path}?private-query");
            let raw = reqwest::Client::builder().user_agent("\n").build().unwrap_err()
                .with_url(url.parse().unwrap());
            assert!(raw.url().is_some());
            let err = http_error(raw);
            let Error::Http(inner) = &err else { panic!("expected HTTP error") };
            assert!(inner.url().is_none());
            for text in [err.to_string(), format!("{err:?}")] {
                assert!(!text.contains("cdn.invalid") && !text.contains("/depot/") && !text.contains("private-"));
            }
        }
    }

    #[test]
    fn access_denial_triggers_auth_refresh_and_failover() {
        use reqwest::StatusCode as Code;
        for code in [Code::UNAUTHORIZED, Code::FORBIDDEN] {
            assert!(access_denied(Some(code)));
        }
        for status in [None, Some(Code::NOT_FOUND), Some(Code::TOO_MANY_REQUESTS), Some(Code::SERVICE_UNAVAILABLE)] {
            assert!(!access_denied(status));
        }
        assert_eq!(format_auth_query("?st=abc&e=123").as_deref(), Some("?st=abc&e=123"));
        assert_eq!(format_auth_query("st=abc&e=123").as_deref(), Some("?st=abc&e=123"));
        assert_eq!(format_auth_query("&st=abc").as_deref(), Some("?st=abc"));
        assert_eq!(format_auth_query("   "), None);
        assert_eq!(format_auth_query("?"), None);
    }

    async fn spawn_mock_cdn<F>(handler: F) -> String
    where
        F: Fn(String) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let (status, body) = handler(target);
                    let reason = match status {
                        200 => "OK",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        _ => "Error",
                    };
                    let header = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        addr.to_string()
    }

    struct MockAuth {
        calls: AtomicUsize,
        tokens: Mutex<Vec<Option<AuthToken>>>,
    }

    impl MockAuth {
        fn new(tokens: Vec<Option<AuthToken>>) -> Arc<Self> {
            Arc::new(Self { calls: AtomicUsize::new(0), tokens: Mutex::new(tokens) })
        }
    }

    impl AuthTokenProvider for MockAuth {
        fn token(&self, _depot: u32, _host: &str) -> TokenFuture {
            let idx = self.calls.fetch_add(1, Ordering::SeqCst);
            let tok = self.tokens.lock().unwrap().get(idx).cloned().flatten();
            Box::pin(async move { Ok(tok) })
        }
    }

    #[tokio::test]
    async fn forbidden_refreshes_cdn_auth_token_and_reuses_cache() {
        let host = spawn_mock_cdn(|target| {
            if target.ends_with("?st=good-token&e=9999999999") {
                (200, b"manifest-ok".to_vec())
            } else {
                (403, Vec::new())
            }
        })
        .await;
        let auth = MockAuth::new(vec![Some(AuthToken {
            token: "st=good-token&e=9999999999".into(),
            expiration_time: None,
        })]);
        let cdn = Cdn::new_http_for_test(vec![Server { host, https: true, load: 0.0 }])
            .with_auth_provider(auth.clone());

        let first = cdn.manifest(100, 200, 300).await.unwrap();
        assert_eq!(first, b"manifest-ok");
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);

        // Second request uses the cached token directly without another token RPC.
        let second = cdn.chunk(100, &[0xab, 0xcd]).await.unwrap();
        assert_eq!(second, b"manifest-ok");
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn forbidden_fails_over_to_working_cdn_server() {
        let bad_host = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let good_host = spawn_mock_cdn(|target| {
            if target.starts_with("/depot/42/manifest/99/5/777") {
                (200, b"from-fallback".to_vec())
            } else {
                (404, Vec::new())
            }
        })
        .await;
        let auth = MockAuth::new(vec![Some(AuthToken {
            token: "?st=rejected-by-bad-host".into(),
            expiration_time: None,
        })]);
        let cdn = Cdn::new_http_for_test(vec![
            Server { host: bad_host.clone(), https: true, load: 0.0 },
            Server { host: good_host.clone(), https: true, load: 10.0 },
        ])
        .with_auth_provider(auth.clone());

        let data = cdn.manifest(42, 99, 777).await.unwrap();
        assert_eq!(data, b"from-fallback");
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
        // Failing host was demoted behind the working server.
        assert_eq!(cdn.servers.lock().unwrap().last().unwrap().0.host, bad_host);
    }

    #[tokio::test]
    async fn all_servers_forbidden_redacts_url_and_token() {
        let host1 = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let host2 = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let auth = MockAuth::new(vec![
            Some(AuthToken { token: "?st=secret-token-1".into(), expiration_time: None }),
            Some(AuthToken { token: "?st=secret-token-2".into(), expiration_time: None }),
        ]);
        let cdn = Cdn::new_http_for_test(vec![
            Server { host: host1.clone(), https: true, load: 0.0 },
            Server { host: host2.clone(), https: true, load: 1.0 },
        ])
        .with_auth_provider(auth);

        let err = cdn.manifest(55, 66, 987654321).await.unwrap_err();
        let text = format!("{err} | {err:?}");
        assert!(!text.contains("987654321"), "{text}");
        assert!(!text.contains("secret-token"), "{text}");
        assert!(!text.contains(&host1), "{text}");
        assert!(!text.contains(&host2), "{text}");
    }

    fn cdn(hosts: &[&str]) -> Cdn {
        Cdn::new(hosts.iter().map(|h| Server { host: h.to_string(), https: true, load: 0.0 }).collect())
    }

    #[test]
    fn fastest_measured_server_takes_the_requests() {
        let c = cdn(&["a", "b", "c"]);
        // Until all are measured, requests spread over the pool.
        let first: Vec<String> = (0..3).map(|_| c.pick(0).unwrap().host).collect();
        assert_eq!(first, ["a", "b", "c"]);
        c.record("a", 1 << 20, Duration::from_millis(500)); // 2 MB/s
        c.record("b", 1 << 20, Duration::from_millis(50)); // 20 MB/s
        c.record("c", 1 << 20, Duration::from_millis(200)); // 5 MB/s
        let picks: Vec<String> = (0..16).map(|_| c.pick(0).unwrap().host).collect();
        assert!(picks.iter().filter(|h| *h == "b").count() >= 13, "{picks:?}");
        // Too small to say anything about speed.
        c.record("a", 1000, Duration::from_micros(1));
        assert_eq!(c.servers.lock().unwrap()[0].0.host, "b");
        // A failing server goes last even though it was fast.
        c.demote("b");
        assert_eq!(c.servers.lock().unwrap().last().unwrap().0.host, "b");
        c.record("c", 1 << 20, Duration::from_millis(200));
        assert_ne!(c.servers.lock().unwrap()[0].0.host, "b");
    }

    #[test]
    fn filters_out_plaintext_http_servers() {
        let c = Cdn::new(vec![
            Server { host: "plain.example.com".into(), https: false, load: 0.0 },
            Server { host: "tls.example.com".into(), https: true, load: 50.0 },
        ]);
        assert_eq!(c.server_count(), 1);
        assert_eq!(c.pick(0).unwrap().host, "tls.example.com");

        let only_http = Cdn::new(vec![Server { host: "plain.example.com".into(), https: false, load: 0.0 }]);
        assert_eq!(only_http.server_count(), 0);
        assert!(matches!(only_http.pick(0), Err(Error::NoServers)));
    }

    #[test]
    fn unmeasured_only_probing_skips_already_measured_server() {
        let c = cdn(&["a", "b", "c", "d"]);
        c.record("a", 1 << 20, Duration::from_secs(2)); // 0.5 MB/s
        let picks: Vec<String> = (0..6).map(|_| c.pick(0).unwrap().host).collect();
        assert!(!picks.iter().any(|h| h == "a"), "{picks:?}");
        assert_eq!(picks, ["b", "c", "d", "b", "c", "d"]);
    }

    #[test]
    fn reprobe_hits_non_leader_servers() {
        let c = cdn(&["a", "b", "c", "d"]);
        c.record("a", 10 << 20, Duration::from_secs(1));
        c.record("b", 5 << 20, Duration::from_secs(1));
        c.record("c", 4 << 20, Duration::from_secs(1));
        c.record("d", 3 << 20, Duration::from_secs(1));
        let picks: Vec<String> = (0..24).map(|_| c.pick(0).unwrap().host).collect();
        assert_eq!(picks[0], "b");
        assert_eq!(picks[8], "c");
        assert_eq!(picks[16], "d");
        assert_eq!(picks.iter().filter(|h| *h == "a").count(), 21);
    }

    #[test]
    fn slow_leader_expands_pool_beyond_initial_four() {
        let c = cdn(&["a", "b", "c", "d", "e", "f"]);
        c.record("a", 1 << 20, Duration::from_secs(1));
        c.record("b", 800 << 10, Duration::from_secs(1));
        c.record("c", 600 << 10, Duration::from_secs(1));
        c.record("d", 400 << 10, Duration::from_secs(1));
        let picks: Vec<String> = (0..4).map(|_| c.pick(0).unwrap().host).collect();
        assert_eq!(picks, ["e", "f", "e", "f"]);

        // Once a fast server is found, pool collapses back to the initial 4.
        c.record("e", 10 << 20, Duration::from_secs(1));
        let after: Vec<String> = (0..16).map(|_| c.pick(0).unwrap().host).collect();
        assert!(!after.iter().any(|h| h == "f"), "{after:?}");
        assert!(after.iter().filter(|h| *h == "e").count() >= 13, "{after:?}");
    }

    #[test]
    fn fast_leader_stays_within_initial_pool() {
        let c = cdn(&["a", "b", "c", "d", "e", "f"]);
        c.record("a", 4 << 20, Duration::from_secs(1));
        c.record("b", 1 << 20, Duration::from_secs(1));
        c.record("c", 1 << 20, Duration::from_secs(1));
        c.record("d", 1 << 20, Duration::from_secs(1));
        let picks: Vec<String> = (0..32).map(|_| c.pick(0).unwrap().host).collect();
        assert!(!picks.iter().any(|h| h == "e" || h == "f"), "{picks:?}");
        assert_eq!(picks.iter().filter(|h| *h == "a").count(), 28);
    }

    #[test]
    fn retry_attempts_reach_beyond_initial_pool() {
        let c = cdn(&["a", "b", "c", "d", "e", "f"]);
        assert_eq!(c.pick(1).unwrap().host, "b");
        assert_eq!(c.pick(4).unwrap().host, "e");
        assert_eq!(c.pick(5).unwrap().host, "f");
        assert_eq!(c.pick(6).unwrap().host, "a");
    }

    #[tokio::test]
    async fn forbidden_host_enters_depot_cooldown_and_fails_over_immediately() {
        let bad_hits = Arc::new(AtomicUsize::new(0));
        let bad_hits_srv = bad_hits.clone();
        let bad_host = spawn_mock_cdn(move |_| {
            bad_hits_srv.fetch_add(1, Ordering::SeqCst);
            (403, Vec::new())
        })
        .await;
        let good_host = spawn_mock_cdn(|_| (200, b"chunk-ok".to_vec())).await;
        let auth = MockAuth::new(vec![
            Some(AuthToken { token: "?st=rejected-token".into(), expiration_time: None }),
            Some(AuthToken { token: "?st=unused-second-token".into(), expiration_time: None }),
        ]);
        let mut cdn = Cdn::new_http_for_test(vec![
            Server { host: bad_host.clone(), https: true, load: 0.0 },
            Server { host: good_host.clone(), https: true, load: 5.0 },
        ])
        .with_auth_provider(auth.clone());
        // Even with a large retry_backoff, 403 failover must be immediate.
        cdn.retry_backoff = Duration::from_secs(5);

        let start = Instant::now();
        let first = cdn.chunk(77, &[0x01, 0x02]).await.unwrap();
        assert_eq!(first, b"chunk-ok");
        assert!(start.elapsed() < Duration::from_secs(2), "403 failover should not sleep");
        assert!(cdn.is_in_auth_cooldown(77, &bad_host));
        assert!(!cdn.is_in_auth_cooldown(77, &good_host));
        // Cooldown is scoped per depot: another depot is unaffected.
        assert!(!cdn.is_in_auth_cooldown(88, &bad_host));
        // Rejected token was evicted from cache.
        assert!(cdn.cached_token(77, &bad_host).is_none());
        let hits_after_first = bad_hits.load(Ordering::SeqCst);
        assert_eq!(hits_after_first, 2, "initial 403 + one refreshed retry before failover");

        // Subsequent chunks for the same depot bypass the cooled-down host completely.
        for i in 0..4u8 {
            let chunk = cdn.chunk(77, &[i, 0xaa]).await.unwrap();
            assert_eq!(chunk, b"chunk-ok");
        }
        assert_eq!(bad_hits.load(Ordering::SeqCst), hits_after_first);
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn all_servers_forbidden_is_classified_as_auth_forbidden_without_leaking_tokens() {
        let host1 = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let host2 = spawn_mock_cdn(|_| (401, Vec::new())).await;
        let auth = MockAuth::new(vec![
            Some(AuthToken { token: "?st=secret-alpha".into(), expiration_time: None }),
            Some(AuthToken { token: "?st=secret-beta".into(), expiration_time: None }),
        ]);
        let cdn = Cdn::new_http_for_test(vec![
            Server { host: host1.clone(), https: true, load: 0.0 },
            Server { host: host2.clone(), https: true, load: 1.0 },
        ])
        .with_auth_provider(auth);

        let err = cdn.manifest(99, 123, 555666777).await.unwrap_err();
        assert!(err.is_auth_forbidden());
        assert!(is_auth_forbidden(&err));
        assert_eq!(auth_retry_notice(&err), Some(CDN_AUTH_EXPIRED_NOTICE));
        assert!(!Error::NoServers.is_auth_forbidden());
        assert_eq!(auth_retry_notice(&Error::NoServers), None);

        let text = format!("{err} | {err:?}");
        assert!(!text.contains("secret-alpha"), "{text}");
        assert!(!text.contains("secret-beta"), "{text}");
        assert!(!text.contains("555666777"), "{text}");
        assert!(!text.contains(&host1), "{text}");
        assert!(!text.contains(&host2), "{text}");
        assert_eq!(sanitize_log_detail("rpc failed?st=secret&e=1"), "rpc failed");
    }
}
