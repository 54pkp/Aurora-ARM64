//! Content servers (Steam's CDN). Servers are ranked by the download speed
//! measured on real chunks, and a failing server is skipped automatically.
//!
//! [`Cdn::rank`] only gives a starting order (quickest to answer). While
//! downloading, every chunk's speed updates its server's average, the
//! fastest server takes the requests, and one in eight goes to one of the
//! next ones so a server that got faster (or the first one, slower) is noticed.

use crate::{Error, Result};
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HttpsSupport {
    #[default]
    Mandatory,
    Optional,
    Unavailable,
}

impl HttpsSupport {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("mandatory") {
            Self::Mandatory
        } else if trimmed.eq_ignore_ascii_case("optional") || trimmed.is_empty() {
            Self::Optional
        } else {
            Self::Unavailable
        }
    }

    pub fn supports_https(self) -> bool {
        matches!(self, Self::Mandatory | Self::Optional)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServerType {
    #[default]
    SteamCache,
    Cdn,
    OpenCache,
}

impl ServerType {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("SteamCache") {
            Some(Self::SteamCache)
        } else if raw.eq_ignore_ascii_case("CDN") {
            Some(Self::Cdn)
        } else if raw.eq_ignore_ascii_case("OpenCache") {
            Some(Self::OpenCache)
        } else {
            None
        }
    }
}

/// Proxy configuration passed from `crates/client` into [`Cdn::with_proxy`] so
/// CDN HTTP(S) traffic shares the exact egress path as the Steam CM socket.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProxyConfig {
    /// Inherit system proxy environment (`HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`).
    #[default]
    System,
    /// Connect directly without any proxy (ignoring ambient environment variables).
    Direct,
    /// Route all CDN traffic through an explicit proxy URL (e.g. `http://127.0.0.1:7890`).
    Url(String),
}

#[derive(Debug, Clone)]
pub struct Server {
    /// Canonical server host (`server.host` from `GetServersForSteamPipe#1`).
    /// Used for `GetCDNAuthToken#1` `host_name` and HTTP connect target.
    pub host: String,
    /// Virtual host (`server.vhost`, defaults to `host` when empty).
    /// Used as the HTTP `Host` header and HTTPS SNI/authority when distinct from `host`.
    pub vhost: String,
    /// Convenience flag kept aligned with `https_support.supports_https()`.
    pub https: bool,
    pub https_support: HttpsSupport,
    pub server_type: ServerType,
    pub priority_class: u32,
    /// Steam's reported load (lower is better).
    pub load: f32,
    pub weighted_load: f32,
    pub allowed_app_ids: Vec<u32>,
    pub cell_id: u32,
    pub use_as_proxy: bool,
}

impl Server {
    pub fn simple(host: impl Into<String>, https: bool, load: f32) -> Self {
        let host = host.into();
        let https_support = if https { HttpsSupport::Optional } else { HttpsSupport::Unavailable };
        Self {
            vhost: host.clone(),
            host,
            https,
            https_support,
            server_type: ServerType::SteamCache,
            priority_class: 0,
            load,
            weighted_load: load,
            allowed_app_ids: Vec::new(),
            cell_id: 0,
            use_as_proxy: false,
        }
    }

    pub fn effective_vhost(&self) -> &str {
        if self.vhost.is_empty() {
            &self.host
        } else {
            &self.vhost
        }
    }

    pub fn auth_host(&self) -> &str {
        &self.host
    }

    pub fn scheme(&self) -> &'static str {
        if self.https && self.https_support.supports_https() {
            "https"
        } else {
            "http"
        }
    }

    pub fn effective_load(&self) -> f32 {
        if self.weighted_load > 0.0 {
            self.weighted_load
        } else {
            self.load
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct AuthToken {
    /// Raw query string returned by Steam's `GetCDNAuthToken` (with or without leading `?`).
    pub token: String,
    /// Optional Unix timestamp (seconds) when the token expires.
    pub expiration_time: Option<u32>,
}

impl std::fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthToken").field("token", &"[REDACTED]").field("expiration_time", &self.expiration_time).finish()
    }
}

pub type TokenFuture = Pin<Box<dyn Future<Output = std::result::Result<Option<AuthToken>, String>> + Send>>;

pub trait AuthTokenProvider: Send + Sync {
    fn token(&self, depot: u32, host: &str) -> TokenFuture;
}

pub type ServerRefreshFuture = Pin<Box<dyn Future<Output = std::result::Result<Vec<Server>, String>> + Send>>;

pub trait ServerPoolRefresher: Send + Sync {
    fn refresh(&self) -> ServerRefreshFuture;
}

#[derive(Clone)]
struct CachedToken {
    query: String,
    lifetime: TokenLifetime,
    generation: u64,
}

#[derive(Clone, Copy)]
struct TokenLifetime {
    mono: Instant,
    wall: SystemTime,
}
impl TokenLifetime {
    fn from_server(expires: Option<u32>, mono: Instant, wall: SystemTime) -> Option<Self> {
        let ttl = match expires.filter(|&t| t != 0) {
            Some(unix) => (UNIX_EPOCH + Duration::from_secs(unix.into())).duration_since(wall).ok()?,
            None => Duration::from_secs(900),
        };
        if ttl.is_zero() { return None; }
        // Never extend a short server deadline. Monotonic time bounds clock
        // rollback; wall time catches sleep on platforms whose clock pauses.
        let ttl = ttl.min(Duration::from_secs(86_400));
        let ttl = ttl - (ttl / 4).min(Duration::from_secs(30));
        Some(Self { mono: mono + ttl, wall: wall.checked_add(ttl)? })
    }

    fn expired(self, mono: Instant, wall: SystemTime) -> bool {
        mono >= self.mono || wall >= self.wall
    }
}

enum TokenState { Fresh(String, u64), Expired(u64), Missing }

#[derive(Debug, Clone)]
pub(crate) struct ResponseMeta {
    pub origin: String,
    pub had_content_length: bool,
}

pub struct Cdn {
    proxy: ProxyConfig,
    /// Generation-tracked pooled HTTP client so proxy disconnects / HTTP 502
    /// gateway errors can evict stale keep-alive proxy sockets cleanly.
    http: Mutex<(u64, reqwest::Client)>,
    /// Servers best-first, with their average download speed in bytes/s
    /// (0 until measured); reordered as we learn which are fast.
    servers: Mutex<Vec<(Server, f64)>>,
    preferred_host: Option<String>,
    requests: AtomicUsize,
    auth: Option<Arc<dyn AuthTokenProvider>>,
    progress: Option<Arc<crate::install::Progress>>,
    server_refresher: Option<Arc<dyn ServerPoolRefresher>>,
    refresh_lock: tokio::sync::Mutex<()>,
    last_server_refresh: Mutex<Option<Instant>>,
    tokens: Mutex<HashMap<(u32, String), CachedToken>>,
    token_locks: Mutex<HashMap<(u32, String), Arc<tokio::sync::Mutex<Option<Instant>>>>>,
    token_gen: AtomicU64,
    /// Per-`(depot, host)` cooldown after HTTP 401/403 persists past a fresh
    /// auth-token refresh, preventing tight retry loops against a broken edge.
    auth_cooldown: Mutex<HashMap<(u32, String), Instant>>,
    #[cfg(test)]
    force_http_for_test: bool,
    #[cfg(test)]
    retry_backoff: Duration,
    #[cfg(test)]
    auth_cooldown_duration: Duration,
    #[cfg(test)]
    server_refresh_cooldown: Duration,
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
/// Minimum interval between mid-download `GetServersForSteamPipe` pool refreshes.
const SERVER_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);
/// Maximum duration honored from an HTTP `Retry-After` header.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Canonical notice key when CDN authorization fails mid-transfer and Aurora
/// fails over to another content server.
pub const CDN_AUTH_EXPIRED_NOTICE: &str = "CDN authorization expired. Retrying on another server…";

/// Canonical terminal user-facing notice when all CDN servers refuse authorization
/// (HTTP 401/403) and the download is paused/held for retry.
pub const CDN_AUTH_TERMINAL_NOTICE: &str =
    "Steam content server refused authorization (HTTP 403). Your partial progress is saved; retry when ready.";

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

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

/// Compute exponential backoff `base_ms * 2^attempt` + jitter, honoring any
/// explicit HTTP `Retry-After` duration on 429/503 responses.
pub fn compute_backoff(
    base_ms: u64,
    attempt: usize,
    jitter_seed: u64,
    retry_after: Option<Duration>,
) -> Duration {
    if let Some(ra) = retry_after {
        return ra.min(MAX_RETRY_AFTER);
    }
    if base_ms == 0 {
        return Duration::ZERO;
    }
    let exp_ms = base_ms
        .saturating_mul(1u64 << attempt.min(6))
        .min(16_000);
    let jitter_span = (exp_ms / 2).max(1);
    let jitter_ms = jitter_seed % jitter_span;
    Duration::from_millis(exp_ms.saturating_add(jitter_ms).min(24_000))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlSignal {
    Cancelled,
    Paused,
}

async fn wait_control(progress: &crate::install::Progress) -> ControlSignal {
    loop {
        if progress.cancel.load(Ordering::Acquire) {
            return ControlSignal::Cancelled;
        }
        if progress.paused.load(Ordering::Acquire) {
            return ControlSignal::Paused;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn format_auth_query(token: &str) -> Option<String> {
    let query = token.trim().trim_start_matches(['?', '&']);
    if query.is_empty() {
        None
    } else {
        Some(format!("?{query}"))
    }
}

fn build_http_client(proxy: &ProxyConfig) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .user_agent("Valve/Steam HTTP Client 1.0")
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(32)
        // Downloads spread over many connections; HTTP/2 would put them
        // all on one.
        .http1_only()
        // Allow HTTP only when explicitly selected for `https_support="unavailable"`
        // cells, and strictly forbid HTTPS -> HTTP downgrade redirects.
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            let was_https = attempt.previous().iter().any(|u| u.scheme() == "https");
            if was_https && attempt.url().scheme() != "https" {
                return attempt.error("refusing HTTPS to HTTP downgrade redirect");
            }
            attempt.follow()
        }));

    builder = match proxy {
        ProxyConfig::System => builder,
        ProxyConfig::Direct => builder.no_proxy(),
        ProxyConfig::Url(raw) => {
            let trimmed = raw.trim();
            let normalized = if trimmed.contains("://") {
                trimmed.to_string()
            } else {
                format!("http://{trimmed}")
            };
            match reqwest::Proxy::all(&normalized) {
                Ok(p) => builder.no_proxy().proxy(p),
                Err(_) => {
                    tracing::warn!("invalid CDN proxy URL configured; falling back to direct");
                    builder.no_proxy()
                }
            }
        }
    };

    builder.build().expect("http client")
}

fn sort_servers(servers: &mut [(Server, f64)]) {
    servers.sort_by(|a, b| {
        a.0.priority_class
            .cmp(&b.0.priority_class)
            .then_with(|| {
                let a_https = a.0.https && a.0.https_support.supports_https();
                let b_https = b.0.https && b.0.https_support.supports_https();
                b_https.cmp(&a_https)
            })
            .then_with(|| a.0.effective_load().total_cmp(&b.0.effective_load()))
    });
}

impl Cdn {
    pub fn new(servers: Vec<Server>) -> Self {
        let proxy = ProxyConfig::System;
        let http = build_http_client(&proxy);
        let mut s: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(|s| {
                !s.use_as_proxy
                    && valid_host(&s.host)
                    && (s.vhost.is_empty() || valid_host(&s.vhost))
            })
            .map(|s| (s, 0.0))
            .collect();
        sort_servers(&mut s);
        Self {
            proxy,
            http: Mutex::new((0, http)),
            servers: Mutex::new(s),
            preferred_host: None,
            requests: AtomicUsize::new(0),
            auth: None,
            progress: None,
            server_refresher: None,
            refresh_lock: tokio::sync::Mutex::new(()),
            last_server_refresh: Mutex::new(None),
            tokens: Mutex::new(HashMap::new()),
            token_locks: Mutex::new(HashMap::new()),
            token_gen: AtomicU64::new(0),
            auth_cooldown: Mutex::new(HashMap::new()),
            #[cfg(test)]
            force_http_for_test: false,
            #[cfg(test)]
            retry_backoff: Duration::from_millis(250),
            #[cfg(test)]
            auth_cooldown_duration: AUTH_COOLDOWN,
            #[cfg(test)]
            server_refresh_cooldown: SERVER_REFRESH_COOLDOWN,
        }
    }

    pub fn with_proxy(mut self, proxy: ProxyConfig) -> Self {
        let client = build_http_client(&proxy);
        self.proxy = proxy;
        *lock_unpoisoned(&self.http) = (0, client);
        self
    }

    /// Returns `true` when this CDN client may traverse an explicit or system proxy.
    pub fn uses_proxy(&self) -> bool {
        !matches!(self.proxy, ProxyConfig::Direct)
    }

    fn http_client(&self) -> (u64, reqwest::Client) {
        let guard = lock_unpoisoned(&self.http);
        (guard.0, guard.1.clone())
    }

    #[cfg(test)]
    fn http_pool_generation(&self) -> u64 {
        lock_unpoisoned(&self.http).0
    }

    /// Rebuild the pooled HTTP client, dropping any idle keep-alive sockets
    /// (for example after a `STEAMINRUST_PROXY` restart or link disconnect).
    pub fn reset_http_pool(&self) {
        let mut guard = lock_unpoisoned(&self.http);
        guard.0 = guard.0.saturating_add(1);
        guard.1 = build_http_client(&self.proxy);
    }

    fn reset_http_pool_if_gen(&self, seen_gen: u64) -> bool {
        let mut guard = lock_unpoisoned(&self.http);
        if guard.0 != seen_gen {
            return false;
        }
        guard.0 = guard.0.saturating_add(1);
        guard.1 = build_http_client(&self.proxy);
        true
    }

    /// Demote a content server that returned corrupt or truncated payload bytes
    /// and optionally evict pooled proxy/keep-alive sockets before retrying.
    pub(crate) fn report_corrupt_origin(&self, host: &str, reset_pool: bool) {
        self.demote(host);
        if reset_pool {
            self.reset_http_pool();
        }
    }

    pub fn with_preferred_host(mut self, host: impl Into<String>) -> Self {
        let host = host.into();
        if valid_host(&host) {
            let mut servers = lock_unpoisoned(&self.servers);
            if let Some(pos) = servers.iter().position(|(s, _)| s.host == host || s.effective_vhost() == host) {
                let entry = servers.remove(pos);
                servers.insert(0, entry);
            }
            drop(servers);
            self.preferred_host = Some(host);
        }
        self
    }

    pub fn with_auth_provider(mut self, provider: Arc<dyn AuthTokenProvider>) -> Self {
        self.auth = Some(provider);
        self
    }

    pub fn with_progress(mut self, progress: Arc<crate::install::Progress>) -> Self {
        self.progress = Some(progress);
        self
    }

    pub fn with_server_refresher(mut self, refresher: Arc<dyn ServerPoolRefresher>) -> Self {
        self.server_refresher = Some(refresher);
        self
    }

    /// Replace the active content-server pool (e.g. after a mid-download
    /// `GetServersForSteamPipe` refresh), preserving any user-pinned
    /// `preferred_host` at index 0.
    pub fn replace_servers(&self, servers: Vec<Server>) -> usize {
        let mut next: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(|s| {
                !s.use_as_proxy
                    && valid_host(&s.host)
                    && (s.vhost.is_empty() || valid_host(&s.vhost))
            })
            .map(|s| (s, 0.0))
            .collect();
        if next.is_empty() {
            return 0;
        }
        sort_servers(&mut next);
        if let Some(pref) = self.preferred_host.as_deref() {
            if let Some(pos) = next
                .iter()
                .position(|(s, _)| s.host == pref || s.effective_vhost() == pref)
            {
                let entry = next.remove(pos);
                next.insert(0, entry);
            }
        }
        let count = next.len();
        *lock_unpoisoned(&self.servers) = next;
        count
    }

    #[cfg(test)]
    pub(crate) fn new_http_for_test(servers: Vec<Server>) -> Self {
        let proxy = ProxyConfig::Direct;
        let http = build_http_client(&proxy);
        let mut s: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(|s| {
                !s.use_as_proxy
                    && valid_host(&s.host)
                    && (s.vhost.is_empty() || valid_host(&s.vhost))
            })
            .map(|s| (s, 0.0))
            .collect();
        sort_servers(&mut s);
        Self {
            proxy,
            http: Mutex::new((0, http)),
            servers: Mutex::new(s),
            preferred_host: None,
            requests: AtomicUsize::new(0),
            auth: None,
            progress: None,
            server_refresher: None,
            refresh_lock: tokio::sync::Mutex::new(()),
            last_server_refresh: Mutex::new(None),
            tokens: Mutex::new(HashMap::new()),
            token_locks: Mutex::new(HashMap::new()),
            token_gen: AtomicU64::new(0),
            auth_cooldown: Mutex::new(HashMap::new()),
            force_http_for_test: true,
            retry_backoff: Duration::ZERO,
            auth_cooldown_duration: AUTH_COOLDOWN,
            server_refresh_cooldown: Duration::ZERO,
        }
    }

    fn scheme_for(&self, server: &Server) -> &'static str {
        #[cfg(test)]
        {
            if self.force_http_for_test {
                return "http";
            }
        }
        server.scheme()
    }

    fn retry_delay_for(&self, attempt: usize, retry_after: Option<Duration>) -> Duration {
        let seed = RandomState::new().build_hasher().finish();
        #[cfg(test)]
        let base_ms = self.retry_backoff.as_millis() as u64;
        #[cfg(not(test))]
        let base_ms = 250u64;
        compute_backoff(base_ms, attempt, seed, retry_after)
    }

    fn server_refresh_cooldown(&self) -> Duration {
        #[cfg(test)]
        {
            self.server_refresh_cooldown
        }
        #[cfg(not(test))]
        {
            SERVER_REFRESH_COOLDOWN
        }
    }

    async fn wait_while_paused(&self) -> Result<()> {
        let Some(progress) = self.progress.as_ref() else {
            return Ok(());
        };
        loop {
            if progress.cancel.load(Ordering::Acquire) {
                return Err(Error::Cancelled);
            }
            if !progress.paused.load(Ordering::Acquire) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn run_controlled<T, F: Future<Output = T>>(
        &self,
        fut: F,
    ) -> std::result::Result<T, ControlSignal> {
        let Some(progress) = self.progress.as_ref() else {
            return Ok(fut.await);
        };
        if progress.cancel.load(Ordering::Acquire) {
            return Err(ControlSignal::Cancelled);
        }
        if progress.paused.load(Ordering::Acquire) {
            return Err(ControlSignal::Paused);
        }
        tokio::select! {
            biased;
            sig = wait_control(progress) => Err(sig),
            val = fut => Ok(val),
        }
    }

    fn all_servers_in_cooldown(&self, depot: u32) -> bool {
        let now = Instant::now();
        let cooled: std::collections::HashSet<String> = {
            let mut map = lock_unpoisoned(&self.auth_cooldown);
            map.retain(|_, &mut exp| exp > now);
            map.iter()
                .filter_map(|((d, host), _)| (*d == depot).then(|| host.clone()))
                .collect()
        };
        let servers = lock_unpoisoned(&self.servers);
        !servers.is_empty() && servers.iter().all(|(s, _)| cooled.contains(s.auth_host()))
    }

    async fn try_refresh_servers(&self, depot: u32) -> Result<bool> {
        let Some(refresher) = self.server_refresher.as_ref() else {
            return Ok(false);
        };
        let _guard = match self.run_controlled(self.refresh_lock.lock()).await {
            Ok(g) => g,
            Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
            Err(ControlSignal::Paused) => {
                self.wait_while_paused().await?;
                return Ok(false);
            }
        };
        let cooldown = self.server_refresh_cooldown();
        if let Some(last) = *lock_unpoisoned(&self.last_server_refresh) {
            if last.elapsed() < cooldown {
                return Ok(false);
            }
        }
        let refreshed = match self.run_controlled(refresher.refresh()).await {
            Ok(res) => res,
            Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
            Err(ControlSignal::Paused) => {
                self.wait_while_paused().await?;
                return Ok(false);
            }
        };
        *lock_unpoisoned(&self.last_server_refresh) = Some(Instant::now());
        match refreshed {
            Ok(servers) if !servers.is_empty() => {
                let count = self.replace_servers(servers);
                if count > 0 {
                    let mut map = lock_unpoisoned(&self.auth_cooldown);
                    map.retain(|(d, _), _| *d != depot);
                    tracing::info!(depot, count, "refreshed Steam content server pool mid-download");
                    return Ok(true);
                }
                Ok(false)
            }
            Ok(_) => Ok(false),
            Err(e) => {
                tracing::debug!(depot, detail = sanitize_log_detail(&e), "mid-download server pool refresh failed");
                Ok(false)
            }
        }
    }

    fn build_request(
        &self,
        client: &reqwest::Client,
        method: reqwest::Method,
        server: &Server,
        path: &str,
        auth_query: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let scheme = self.scheme_for(server);
        let url_host = if scheme == "https" {
            server.effective_vhost()
        } else {
            &server.host
        };
        let url = match auth_query {
            Some(query) => format!("{scheme}://{url_host}{path}{query}"),
            None => format!("{scheme}://{url_host}{path}"),
        };
        let req = client.request(method, &url);
        if scheme == "http" && !server.vhost.is_empty() && server.vhost != server.host {
            req.header(reqwest::header::HOST, &server.vhost)
        } else {
            req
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

    fn invalidate_token_if_gen(&self, depot: u32, host: &str, expected_gen: u64) {
        let mut tokens = lock_unpoisoned(&self.tokens);
        let key = (depot, host.to_string());
        if tokens.get(&key).is_some_and(|entry| entry.generation == expected_gen) {
            tokens.remove(&key);
        }
    }

    fn token_state(&self, depot: u32, host: &str) -> TokenState {
        let tokens = lock_unpoisoned(&self.tokens);
        match tokens.get(&(depot, host.to_string())) {
            Some(t) if t.lifetime.expired(Instant::now(), SystemTime::now()) => TokenState::Expired(t.generation),
            Some(t) => TokenState::Fresh(t.query.clone(), t.generation),
            None => TokenState::Missing,
        }
    }

    fn cached_token_entry(&self, depot: u32, host: &str) -> Option<(String, u64)> {
        match self.token_state(depot, host) {
            TokenState::Fresh(q, g) => Some((q, g)),
            _ => None,
        }
    }

    #[cfg(test)]
    fn cached_token(&self, depot: u32, host: &str) -> Option<String> {
        self.cached_token_entry(depot, host).map(|(q, _)| q)
    }

    fn token_singleflight_lock(&self, depot: u32, host: &str) -> Arc<tokio::sync::Mutex<Option<Instant>>> {
        let mut locks = lock_unpoisoned(&self.token_locks);
        locks
            .entry((depot, host.to_string()))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
            .clone()
    }

    /// Per-`(depot, host)` singleflight token refresh: concurrent workers that
    /// hit 401/403 on the same generation serialize here; only the first worker
    /// calls `GetCDNAuthToken#1`, and waiting workers adopt the fresh token
    /// without evicting it.
    async fn refresh_token_singleflight(
        &self,
        depot: u32,
        host: &str,
        failed_query: Option<&str>,
        failed_gen: u64,
    ) -> Option<(String, u64)> {
        let provider = self.auth.as_ref()?;
        let lock = self.token_singleflight_lock(depot, host);
        let mut retry_at = lock.lock().await;

        // If another worker already stored a newer token while we waited, adopt it.
        if let Some((current_query, current_gen)) = self.cached_token_entry(depot, host) {
            if current_gen != failed_gen && failed_query != Some(current_query.as_str()) {
                return Some((current_query, current_gen));
            }
        }

        if retry_at.as_ref().is_some_and(|at| Instant::now() < *at) {
            return None;
        }
        let auth = match provider.token(depot, host).await {
            Ok(token) => token,
            Err(_) => {
                // Provider error strings may embed credentials or request URLs.
                tracing::debug!(depot, host, "CDN auth token fetch failed");
                None
            }
        };
        let fresh = auth.and_then(|auth| {
            let query = format_auth_query(&auth.token)?;
            if failed_query == Some(query.as_str()) { return None; }
            let lifetime = TokenLifetime::from_server(auth.expiration_time, Instant::now(), SystemTime::now())?;
            Some((query, lifetime))
        });
        let Some((query, lifetime)) = fresh else {
            // Coalesce failures too: a queue of parallel chunk workers must
            // not replay a failed refresh RPC once each after a wake.
            *retry_at = Some(Instant::now() + Duration::from_secs(5));
            self.invalidate_token_if_gen(depot, host, failed_gen);
            return None;
        };
        *retry_at = None;
        let generation = self.token_gen.fetch_add(1, Ordering::AcqRel) + 1;
        lock_unpoisoned(&self.tokens).insert(
            (depot, host.to_string()),
            CachedToken { query: query.clone(), lifetime, generation },
        );
        Some((query, generation))
    }

    pub fn server_count(&self) -> usize {
        lock_unpoisoned(&self.servers).len()
    }

    /// Starting order: the servers that answer a tiny request quickest first
    /// (Steam just takes the directory's order). Download speed takes over
    /// once chunks arrive (see [`Cdn::record`]).
    ///
    /// Rejects HTTP 401/403 and 5xx edges so fast-rejecting edges are never
    /// promoted to rank #1, and preserves any user-pinned `preferred_host` at
    /// index 0.
    pub async fn rank(&self) {
        if self.wait_while_paused().await.is_err() {
            return;
        }
        let pinned_first = {
            let servers = lock_unpoisoned(&self.servers);
            self.preferred_host.as_ref().is_some_and(|pref| {
                servers
                    .first()
                    .is_some_and(|(s, _)| s.host == *pref || s.effective_vhost() == *pref)
            })
        };
        let skip = usize::from(pinned_first);
        let list: Vec<Server> = lock_unpoisoned(&self.servers)
            .iter()
            .skip(skip)
            .take(8)
            .map(|s| s.0.clone())
            .collect();
        let (_, probe_client) = self.http_client();
        let probe_fut = futures_util::future::join_all(list.into_iter().map(|s| {
            let req = self.build_request(&probe_client, reqwest::Method::HEAD, &s, "/", None);
            async move {
                let start = Instant::now();
                let ms = match tokio::time::timeout(Duration::from_secs(3), req.send()).await {
                    Ok(Ok(resp)) => {
                        let st = resp.status();
                        if st.is_success() || st == reqwest::StatusCode::NOT_FOUND {
                            start.elapsed().as_secs_f64() * 1000.0
                        } else if access_denied(Some(st)) {
                            20_000.0
                        } else {
                            15_000.0
                        }
                    }
                    _ => 10_000.0,
                };
                (s, ms)
            }
        }));
        let mut timed: Vec<(Server, f64)> = match self.run_controlled(probe_fut).await {
            Ok(results) => results,
            Err(_) => return,
        };
        if !timed.is_empty() {
            timed.sort_by(|a, b| a.1.total_cmp(&b.1));
            tracing::info!("fastest content server: {} ({:.0} ms)", timed[0].0.host, timed[0].1);
            let mut servers = lock_unpoisoned(&self.servers);
            let pinned = if pinned_first && !servers.is_empty() {
                Some(servers.remove(0))
            } else {
                None
            };
            let rest: Vec<(Server, f64)> = servers
                .drain(..)
                .filter(|s| !timed.iter().any(|t| t.0.host == s.0.host))
                .collect();
            if let Some(p) = pinned {
                servers.push(p);
            }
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
        let is_healthy = |s: &Server| !cooled_down.contains(s.auth_host());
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
    const MAX_RESPONSE_PREALLOC: usize = 1024 * 1024;

    async fn get_from_meta(
        &self,
        depot: u32,
        path: &str,
        max_bytes: usize,
        avoid: &[String],
    ) -> Result<(Vec<u8>, ResponseMeta)> {
        let mut last = None;
        // A previously corrupt payload is not a transport outage: avoid its
        // origin for this chunk if another healthy content server exists.
        let mut tried = avoid.to_vec();
        let initial_count = self.server_count();
        if initial_count == 0 {
            return Err(Error::NoServers);
        }
        let mut max_attempts = initial_count.clamp(3, 8);
        let mut attempt = 0usize;
        let mut refreshed_pool = false;
        while attempt < max_attempts {
            self.wait_while_paused().await?;
            if !refreshed_pool && self.all_servers_in_cooldown(depot) {
                if self.try_refresh_servers(depot).await? {
                    refreshed_pool = true;
                    tried.clear();
                    tried.extend_from_slice(avoid);
                    attempt = 0;
                    max_attempts = self.server_count().clamp(3, 8);
                    continue;
                }
            }
            let s = self.pick_unvisited(depot, if tried.is_empty() { attempt } else { attempt.max(1) }, &tried)?;
            tried.push(s.host.clone());
            let auth_host = s.auth_host();
            let mut refreshed_token = false;
            let (mut auth_query, mut token_gen) = match self.token_state(depot, auth_host) {
                TokenState::Fresh(q, g) => (Some(q), g),
                TokenState::Missing => (None, 0), // truly public servers need no token
                TokenState::Expired(g) => {
                    let fresh = loop {
                        self.wait_while_paused().await?;
                        match self.run_controlled(self.refresh_token_singleflight(depot, auth_host, None, g)).await {
                            Ok(fresh) => break fresh,
                            Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                            Err(ControlSignal::Paused) => continue,
                        }
                    };
                    refreshed_token = true;
                    fresh.map(|(q, new_gen)| (Some(q), new_gen)).unwrap_or((None, g))
                }
            };
            let (server_err, immediate_failover, retry_after, seen_client_gen) = loop {
                self.wait_while_paused().await?;
                let (client_gen, client) = self.http_client();
                let req = self.build_request(&client, reqwest::Method::GET, &s, path, auth_query.as_deref());
                let start = Instant::now();
                let send_result = match self.run_controlled(req.send()).await {
                    Ok(res) => res,
                    Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                    Err(ControlSignal::Paused) => {
                        self.wait_while_paused().await?;
                        continue;
                    }
                };
                let (resp_result, retry_after) = match send_result {
                    Ok(resp) => {
                        let status = resp.status();
                        let ra = if matches!(
                            status,
                            reqwest::StatusCode::TOO_MANY_REQUESTS
                                | reqwest::StatusCode::BAD_GATEWAY
                                | reqwest::StatusCode::SERVICE_UNAVAILABLE
                                | reqwest::StatusCode::GATEWAY_TIMEOUT
                        ) {
                            parse_retry_after(resp.headers())
                        } else {
                            None
                        };
                        (resp.error_for_status(), ra)
                    }
                    Err(e) => (Err(e), None),
                };
                match resp_result {
                    Ok(mut r) => {
                        let expected_len = r.content_length();
                        if expected_len.is_some_and(|n| n > max_bytes as u64) {
                            break (
                                Error::Format(format!("CDN response exceeds {} byte limit", max_bytes)),
                                false,
                                None,
                                client_gen,
                            );
                        }
                        let cap = expected_len
                            .map(|n| (n as usize).min(max_bytes).min(Self::MAX_RESPONSE_PREALLOC))
                            .unwrap_or(0);
                        let mut buf = Vec::with_capacity(cap);
                        let mut stream_err = None;
                        let mut paused_mid_stream = false;
                        loop {
                            match self.run_controlled(r.chunk()).await {
                                Ok(Ok(Some(chunk))) => {
                                    if buf.len().saturating_add(chunk.len()) > max_bytes {
                                        stream_err = Some(Error::Format(format!(
                                            "CDN response exceeds {} byte limit",
                                            max_bytes
                                        )));
                                        break;
                                    }
                                    buf.extend_from_slice(&chunk);
                                }
                                Ok(Ok(None)) => break,
                                Ok(Err(e)) => {
                                    stream_err = Some(http_error(e));
                                    break;
                                }
                                Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                                Err(ControlSignal::Paused) => {
                                    paused_mid_stream = true;
                                    break;
                                }
                            }
                        }
                        if paused_mid_stream {
                            self.wait_while_paused().await?;
                            continue;
                        }
                        if let Some(e) = stream_err {
                            break (e, false, None, client_gen);
                        } else if expected_len.is_some_and(|n| buf.len() as u64 != n) {
                            break (
                                Error::Io(std::io::Error::new(
                                    std::io::ErrorKind::ConnectionReset,
                                    "truncated CDN response",
                                )),
                                false,
                                None,
                                client_gen,
                            );
                        } else if buf.is_empty() {
                            break (
                                Error::Io(std::io::Error::new(
                                    std::io::ErrorKind::ConnectionReset,
                                    "empty CDN response",
                                )),
                                false,
                                None,
                                client_gen,
                            );
                        } else {
                            self.clear_auth_cooldown(depot, auth_host);
                            self.record(&s.host, buf.len(), start.elapsed());
                            return Ok((
                                buf,
                                ResponseMeta {
                                    origin: s.host.clone(),
                                    had_content_length: expected_len.is_some(),
                                },
                            ));
                        }
                    }
                    Err(e) => {
                        // HTTP 407 Proxy Authentication Required is a deterministic local
                        // proxy configuration error; fail fast without demoting healthy edges.
                        if e.status() == Some(reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED) {
                            let err = http_error(e);
                            let diag = err.diagnostic();
                            tracing::warn!(
                                depot,
                                error_class = diag.class.code(),
                                http_status = diag.http_status,
                                "CDN proxy authentication required; aborting retries"
                            );
                            return Err(err);
                        }
                        if access_denied(e.status()) {
                            if !refreshed_token {
                                refreshed_token = true;
                                let refresh_res = match self
                                    .run_controlled(self.refresh_token_singleflight(
                                        depot,
                                        auth_host,
                                        auth_query.as_deref(),
                                        token_gen,
                                    ))
                                    .await
                                {
                                    Ok(val) => val,
                                    Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                                    Err(ControlSignal::Paused) => {
                                        self.wait_while_paused().await?;
                                        refreshed_token = false;
                                        continue;
                                    }
                                };
                                if let Some((fresh, fresh_gen)) = refresh_res {
                                    auth_query = Some(fresh);
                                    token_gen = fresh_gen;
                                    continue;
                                }
                            }
                            self.invalidate_token_if_gen(depot, auth_host, token_gen);
                            self.mark_auth_cooldown(depot, auth_host);
                            tracing::warn!(
                                depot,
                                host = %s.host,
                                vhost = %s.effective_vhost(),
                                cell_id = s.cell_id,
                                status = ?e.status().map(|c| c.as_u16()),
                                has_token = auth_query.is_some(),
                                "{CDN_AUTH_EXPIRED_NOTICE}"
                            );
                            break (http_error(e), true, None, client_gen);
                        }
                        break (http_error(e), false, retry_after, client_gen);
                    }
                }
            };
            let diag = server_err.diagnostic();
            if diag.class.should_reset_pool() {
                let pool_reset = self.reset_http_pool_if_gen(seen_client_gen);
                tracing::debug!(
                    depot,
                    attempt = attempt + 1,
                    max_attempts,
                    error_class = diag.class.code(),
                    http_status = diag.http_status,
                    pool_reset,
                    "CDN transient proxy/transport fault; failing over"
                );
            }
            last = Some(server_err);
            self.demote(&s.host);
            attempt += 1;
            if attempt >= max_attempts && !refreshed_pool {
                if self.try_refresh_servers(depot).await? {
                    refreshed_pool = true;
                    tried.clear();
                    tried.extend_from_slice(avoid);
                    attempt = 0;
                    max_attempts = self.server_count().clamp(3, 8);
                    continue;
                }
            }
            if attempt < max_attempts && (!immediate_failover || retry_after.is_some()) {
                let delay = self.retry_delay_for(attempt - 1, retry_after);
                if !delay.is_zero() {
                    match self.run_controlled(tokio::time::sleep(delay)).await {
                        Ok(()) => {}
                        Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                        Err(ControlSignal::Paused) => {
                            self.wait_while_paused().await?;
                        }
                    }
                }
            }
        }
        Err(last.unwrap_or(Error::NoServers))
    }

    pub async fn manifest(&self, depot: u32, gid: u64, request_code: u64) -> Result<Vec<u8>> {
        if request_code == 0 {
            return Err(Error::ManifestRequestCodeDenied { depot, gid, eresult: 0 });
        }
        let path = format!("/depot/{depot}/manifest/{gid}/5/{request_code}");
        self.get_from_meta(depot, &path, Self::MAX_MANIFEST_BYTES, &[])
            .await
            .map(|(data, _)| data)
    }

    /// Fetch, unzip, parse, and identity-verify a depot or Workshop manifest,
    /// retrying on another CDN server if a proxy or edge returns a truncated
    /// or corrupted ZIP payload.
    pub async fn manifest_verified(&self, depot: u32, gid: u64, request_code: u64) -> Result<crate::Manifest> {
        if request_code == 0 {
            return Err(Error::ManifestRequestCodeDenied { depot, gid, eresult: 0 });
        }
        let path = format!("/depot/{depot}/manifest/{gid}/5/{request_code}");
        let mut bad_origins = Vec::with_capacity(2);
        let mut last_err = None;
        let mut all_close_delimited_trunc = true;
        for attempt in 0..3 {
            self.wait_while_paused().await?;
            let (raw, meta) = self
                .get_from_meta(depot, &path, Self::MAX_MANIFEST_BYTES, &bad_origins)
                .await?;
            match crate::Manifest::from_cdn(&raw) {
                Ok(m) if m.depot == depot && m.gid == gid => return Ok(m),
                Ok(m) => {
                    all_close_delimited_trunc = false;
                    self.report_corrupt_origin(&meta.origin, false);
                    if !bad_origins.contains(&meta.origin) {
                        bad_origins.push(meta.origin);
                    }
                    last_err = Some(Error::Format(format!(
                        "manifest identity mismatch: expected depot {depot} gid {gid}, got depot {} gid {}",
                        m.depot, m.gid
                    )));
                }
                Err(err) => {
                    let close_delimited = !meta.had_content_length;
                    if !close_delimited {
                        all_close_delimited_trunc = false;
                    }
                    self.report_corrupt_origin(&meta.origin, close_delimited || self.uses_proxy());
                    if !bad_origins.contains(&meta.origin) {
                        bad_origins.push(meta.origin);
                    }
                    tracing::warn!(
                        depot,
                        gid,
                        attempt = attempt + 1,
                        close_delimited,
                        error_class = err.classify().code(),
                        "CDN manifest decode failed; retrying on another origin"
                    );
                    last_err = Some(err);
                }
            }
            if attempt < 2 {
                let delay = self.retry_delay_for(attempt, None);
                if !delay.is_zero() {
                    match self.run_controlled(tokio::time::sleep(delay)).await {
                        Ok(()) => {}
                        Err(ControlSignal::Cancelled) => return Err(Error::Cancelled),
                        Err(ControlSignal::Paused) => {
                            self.wait_while_paused().await?;
                        }
                    }
                }
            }
        }
        if all_close_delimited_trunc && last_err.is_some() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "truncated CDN manifest response",
            )));
        }
        Err(last_err.unwrap_or(Error::NoServers))
    }

    pub async fn chunk(&self, depot: u32, sha: &[u8]) -> Result<Vec<u8>> {
        self.chunk_from_meta(depot, sha, &[]).await.map(|(data, _)| data)
    }

    pub(crate) async fn chunk_from_meta(
        &self,
        depot: u32,
        sha: &[u8],
        avoid: &[String],
    ) -> Result<(Vec<u8>, ResponseMeta)> {
        self.get_from_meta(
            depot,
            &format!("/depot/{depot}/chunk/{}", crate::chunk::hex(sha)),
            Self::MAX_CHUNK_BYTES,
            avoid,
        )
        .await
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
    fn wave5_token_uses_both_clocks_and_never_extends_server_expiry() {
        let m = Instant::now();
        let w = UNIX_EPOCH + Duration::from_secs(1000);
        assert!(TokenLifetime::from_server(Some(999), m, w).is_none());
        assert!(TokenLifetime::from_server(Some(1000), m, w).is_none());
        let t = TokenLifetime::from_server(Some(1008), m, w).unwrap();
        assert!(!t.expired(m, w + Duration::from_secs(5)));
        assert!(t.expired(m, w + Duration::from_secs(8))); // suspension
        assert!(t.expired(m + Duration::from_secs(8), w)); // clock correction
        let unknown = TokenLifetime::from_server(None, m, w).unwrap();
        assert!(unknown.expired(m, w + Duration::from_secs(900)));
        assert!(!format!("{:?}", AuthToken { token: "private".into(), expiration_time: None }).contains("private"));
    }

    #[tokio::test]
    async fn wave5_failed_refresh_is_singleflight_even_on_provider_outage() {
        struct Denied(AtomicUsize);
        impl AuthTokenProvider for Denied {
            fn token(&self, _: u32, _: &str) -> TokenFuture {
                self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Err("synthetic provider failure".into()) })
            }
        }
        let auth = Arc::new(Denied(AtomicUsize::new(0)));
        let cdn = Cdn::new_http_for_test(Vec::new()).with_auth_provider(auth.clone());
        let (a, b) = tokio::join!(
            cdn.refresh_token_singleflight(9, "invalid.test", None, 0),
            cdn.refresh_token_singleflight(9, "invalid.test", None, 0),
        );
        assert!(a.is_none() && b.is_none());
        assert_eq!(auth.0.load(Ordering::SeqCst), 1);
        // A different depot has independent authorization.
        assert!(cdn.refresh_token_singleflight(10, "invalid.test", None, 0).await.is_none());
        assert_eq!(auth.0.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn wave5_integrity_retry_prefers_a_different_server_without_excluding_the_only_one() {
        let a = Server::simple("a.invalid", true, 0.0);
        let b = Server::simple("b.invalid", true, 0.0);
        let cdn = Cdn::new_http_for_test(vec![a.clone(), b.clone()]);
        assert_eq!(cdn.pick_unvisited(1, 1, &[a.host.clone()]).unwrap().host, b.host);
        let sole = Cdn::new_http_for_test(vec![a.clone()]);
        assert_eq!(sole.pick_unvisited(1, 1, &[a.host.clone()]).unwrap().host, a.host);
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
        let cdn = Cdn::new_http_for_test(vec![Server::simple(host, true, 0.0)])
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
            Server::simple(bad_host.clone(), true, 0.0),
            Server::simple(good_host.clone(), true, 10.0),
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
            Server::simple(host1.clone(), true, 0.0),
            Server::simple(host2.clone(), true, 1.0),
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
        Cdn::new(hosts.iter().map(|h| Server::simple(*h, true, 0.0)).collect())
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
    fn prefers_https_and_allows_http_only_fallback() {
        let c = Cdn::new(vec![
            Server::simple("plain.example.com", false, 0.0),
            Server::simple("tls.example.com", true, 50.0),
        ]);
        assert_eq!(c.server_count(), 2);
        // HTTPS server is ordered before HTTP-only even with higher load.
        assert_eq!(c.servers.lock().unwrap()[0].0.host, "tls.example.com");
        assert_eq!(c.servers.lock().unwrap()[0].0.scheme(), "https");
        assert_eq!(c.servers.lock().unwrap()[1].0.host, "plain.example.com");
        assert_eq!(c.servers.lock().unwrap()[1].0.scheme(), "http");

        // HTTP-only CN cells remain usable instead of returning NoServers.
        let only_http = Cdn::new(vec![Server::simple("plain.example.com", false, 0.0)]);
        assert_eq!(only_http.server_count(), 1);
        let picked = only_http.pick(0).unwrap();
        assert_eq!(picked.host, "plain.example.com");
        assert_eq!(picked.scheme(), "http");

        // Proxy-only servers are rejected.
        let mut proxy_srv = Server::simple("proxy.example.com", true, 0.0);
        proxy_srv.use_as_proxy = true;
        let only_proxy = Cdn::new(vec![proxy_srv]);
        assert_eq!(only_proxy.server_count(), 0);
        assert!(matches!(only_proxy.pick(0), Err(Error::NoServers)));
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
            Server::simple(bad_host.clone(), true, 0.0),
            Server::simple(good_host.clone(), true, 5.0),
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
            Server::simple(host1.clone(), true, 0.0),
            Server::simple(host2.clone(), true, 1.0),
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

    #[tokio::test]
    async fn rank_rejects_fast_403_edge_and_preserves_preferred_host() {
        let fast_403 = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let healthy = spawn_mock_cdn(|_| (200, Vec::new())).await;
        let pinned = spawn_mock_cdn(|_| (404, Vec::new())).await;

        let cdn = Cdn::new_http_for_test(vec![
            Server::simple(fast_403.clone(), true, 0.0),
            Server::simple(healthy.clone(), true, 5.0),
            Server::simple(pinned.clone(), true, 10.0),
        ])
        .with_preferred_host(pinned.clone());

        cdn.rank().await;
        let order: Vec<String> = cdn.servers.lock().unwrap().iter().map(|(s, _)| s.host.clone()).collect();
        assert_eq!(order[0], pinned, "preferred host must stay pinned at index 0");
        assert_eq!(order[1], healthy, "healthy 200 edge must beat fast 403 edge");
        assert_eq!(order[2], fast_403, "403 edge must be demoted behind healthy edges");
    }

    #[tokio::test]
    async fn singleflight_token_refresh_deduplicates_concurrent_403_workers() {
        let host = spawn_mock_cdn(|target| {
            if target.ends_with("?st=singleflight-ok") {
                (200, b"payload".to_vec())
            } else {
                (403, Vec::new())
            }
        })
        .await;

        struct SlowMockAuth {
            calls: AtomicUsize,
        }
        impl AuthTokenProvider for SlowMockAuth {
            fn token(&self, _depot: u32, _host: &str) -> TokenFuture {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(Some(AuthToken {
                        token: "?st=singleflight-ok".into(),
                        expiration_time: None,
                    }))
                })
            }
        }

        let auth = Arc::new(SlowMockAuth { calls: AtomicUsize::new(0) });
        let cdn = Arc::new(
            Cdn::new_http_for_test(vec![Server::simple(host, true, 0.0)])
                .with_auth_provider(auth.clone()),
        );

        let mut handles = Vec::new();
        for i in 0..8u8 {
            let cdn = cdn.clone();
            handles.push(tokio::spawn(async move { cdn.chunk(500, &[i, 0x01]).await }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap().unwrap(), b"payload");
        }
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1, "concurrent 403s must coalesce into one token RPC");
    }

    #[tokio::test]
    async fn manifest_rejects_zero_request_code() {
        let cdn = Cdn::new_http_for_test(vec![Server::simple("127.0.0.1:9", true, 0.0)]);
        let err = cdn.manifest(10, 20, 0).await.unwrap_err();
        assert!(matches!(err, Error::ManifestRequestCodeDenied { depot: 10, gid: 20, eresult: 0 }));
    }

    #[test]
    fn compute_backoff_applies_exponential_jitter_and_honors_retry_after() {
        let d0 = compute_backoff(250, 0, 0, None);
        let d1 = compute_backoff(250, 1, 0, None);
        let d2 = compute_backoff(250, 2, 0, None);
        assert_eq!(d0, Duration::from_millis(250));
        assert_eq!(d1, Duration::from_millis(500));
        assert_eq!(d2, Duration::from_millis(1000));

        // Nonzero jitter seed adds bounded jitter within [exp, 1.5*exp).
        let j1 = compute_backoff(250, 1, 123, None);
        assert!(j1 >= Duration::from_millis(500) && j1 < Duration::from_millis(750), "{j1:?}");

        // Explicit Retry-After overrides exponential backoff and is capped at MAX_RETRY_AFTER.
        assert_eq!(
            compute_backoff(250, 0, 99, Some(Duration::from_secs(7))),
            Duration::from_secs(7)
        );
        assert_eq!(
            compute_backoff(250, 0, 99, Some(Duration::from_secs(999))),
            MAX_RETRY_AFTER
        );

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "4".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(4)));
        headers.insert(reqwest::header::RETRY_AFTER, "999".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(MAX_RETRY_AFTER));
    }

    #[tokio::test]
    async fn single_server_pool_retries_up_to_three_times() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let host = spawn_mock_cdn(move |_| {
            let n = hits_srv.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                (503, Vec::new())
            } else {
                (200, b"third-try-ok".to_vec())
            }
        })
        .await;
        let cdn = Cdn::new_http_for_test(vec![Server::simple(host, true, 0.0)]);
        let data = cdn.chunk(10, &[0x11, 0x22]).await.unwrap();
        assert_eq!(data, b"third-try-ok");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn paused_cdn_emits_zero_gets_until_resumed_and_cancel_aborts_immediately() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let host = spawn_mock_cdn(move |_| {
            hits_srv.fetch_add(1, Ordering::SeqCst);
            (200, b"resumed-ok".to_vec())
        })
        .await;

        let progress = Arc::new(crate::install::Progress::default());
        progress.paused.store(true, Ordering::Release);
        let cdn = Arc::new(
            Cdn::new_http_for_test(vec![Server::simple(host, true, 0.0)])
                .with_progress(progress.clone()),
        );

        let cdn_task = cdn.clone();
        let handle = tokio::spawn(async move { cdn_task.chunk(11, &[0xaa]).await });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 0, "must emit 0 CDN GETs while paused");

        progress.paused.store(false, Ordering::Release);
        let bytes = handle.await.unwrap().unwrap();
        assert_eq!(bytes, b"resumed-ok");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Cancelling while paused returns Error::Cancelled immediately with 0 GETs.
        progress.paused.store(true, Ordering::Release);
        progress.cancel.store(true, Ordering::Release);
        let err = cdn.chunk(11, &[0xbb]).await.unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mid_download_server_refresh_recovers_after_all_servers_cooldown() {
        let bad_host = spawn_mock_cdn(|_| (403, Vec::new())).await;
        let fresh_host = spawn_mock_cdn(|_| (200, b"from-refreshed-pool".to_vec())).await;

        struct MockRefresher {
            calls: AtomicUsize,
            fresh: String,
        }
        impl ServerPoolRefresher for MockRefresher {
            fn refresh(&self) -> ServerRefreshFuture {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let fresh = self.fresh.clone();
                Box::pin(async move { Ok(vec![Server::simple(fresh, true, 0.0)]) })
            }
        }

        let refresher = Arc::new(MockRefresher {
            calls: AtomicUsize::new(0),
            fresh: fresh_host,
        });
        let cdn = Cdn::new_http_for_test(vec![Server::simple(bad_host, true, 0.0)])
            .with_server_refresher(refresher.clone());

        let data = cdn.chunk(33, &[0xde, 0xad]).await.unwrap();
        assert_eq!(data, b"from-refreshed-pool");
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
    }

    async fn spawn_raw_cdn<F>(handler: F) -> String
    where
        F: Fn(String) -> Vec<u8> + Send + Sync + 'static,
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
                    let raw = handler(target);
                    let _ = sock.write_all(&raw).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        addr.to_string()
    }

    #[tokio::test]
    async fn truncated_empty_and_oversized_responses_fail_over_and_never_return_partial_data() {
        // Server 1 declares Content-Length: 4096 but disconnects after 64 bytes.
        let trunc_host = spawn_raw_cdn(|_| {
            let mut raw = b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
            raw.extend_from_slice(&[0x55u8; 64]);
            raw
        })
        .await;
        // Server 2 returns HTTP 200 with empty body.
        let empty_host = spawn_mock_cdn(|_| (200, Vec::new())).await;
        // Server 3 advertises Content-Length exceeding MAX_CHUNK_BYTES (32 MiB + 1).
        let oversized_host = spawn_raw_cdn(|_| {
            let over = (Cdn::MAX_CHUNK_BYTES as u64) + 1;
            format!("HTTP/1.1 200 OK\r\nContent-Length: {over}\r\nConnection: close\r\n\r\n").into_bytes()
        })
        .await;
        let healthy_host = spawn_mock_cdn(|_| (200, b"complete-chunk-body".to_vec())).await;

        // With only broken edges, CDN must reject rather than returning partial/empty data.
        let only_trunc = Cdn::new_http_for_test(vec![Server::simple(trunc_host.clone(), true, 0.0)]);
        assert!(only_trunc.chunk(1, &[0xaa]).await.is_err());

        let only_empty = Cdn::new_http_for_test(vec![Server::simple(empty_host.clone(), true, 0.0)]);
        assert!(matches!(
            only_empty.chunk(1, &[0xbb]).await,
            Err(Error::Io(ref e)) if e.kind() == std::io::ErrorKind::ConnectionReset
        ));

        let only_over = Cdn::new_http_for_test(vec![Server::simple(oversized_host.clone(), true, 0.0)]);
        assert!(matches!(only_over.chunk(1, &[0xcc]).await, Err(Error::Format(_))));

        // With a healthy fallback edge, each bad edge is demoted and the chunk succeeds.
        for bad in [trunc_host, empty_host, oversized_host] {
            let cdn = Cdn::new_http_for_test(vec![
                Server::simple(bad.clone(), true, 0.0),
                Server::simple(healthy_host.clone(), true, 10.0),
            ]);
            let data = cdn.chunk(2, &[0xdd]).await.unwrap();
            assert_eq!(data, b"complete-chunk-body");
            assert_eq!(cdn.servers.lock().unwrap().last().unwrap().0.host, bad);
        }
    }

    async fn spawn_sequenced_proxy<F>(handler: F) -> String
    where
        F: Fn(usize, String) -> Vec<u8> + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seq = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let seq = seq.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let attempt = seq.fetch_add(1, Ordering::SeqCst);
                    let raw = handler(attempt, req);
                    if !raw.is_empty() {
                        let _ = sock.write_all(&raw).await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        addr.to_string()
    }

    fn zip_manifest_bytes(manifest: &crate::Manifest) -> Vec<u8> {
        use std::io::Write;
        let raw = manifest.to_bytes();
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            z.start_file(
                "z",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )
            .unwrap();
            z.write_all(&raw).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[tokio::test]
    async fn steaminrust_proxy_stream_drop_and_502_recover_with_pool_reset() {
        let seen_requests = Arc::new(AtomicUsize::new(0));
        let seen_srv = seen_requests.clone();
        // Simulates STEAMINRUST_PROXY dropping TCP on attempt 0, returning HTTP 502 on attempt 1,
        // and succeeding with 200 OK on attempt 2.
        let proxy_addr = spawn_sequenced_proxy(move |seq, req| {
            assert!(
                req.starts_with("GET http://cdn-proxy-target.invalid/depot/42/chunk/"),
                "request must route via configured proxy: {req}"
            );
            seen_srv.fetch_add(1, Ordering::SeqCst);
            match seq {
                0 => Vec::new(), // immediate proxy stream drop before headers
                1 => b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 11\r\nConnection: close\r\n\r\nbad gateway".to_vec(),
                _ => b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\nConnection: close\r\n\r\nproxy-recovered-ok".to_vec(),
            }
        })
        .await;

        // Pass schemeless host:port to also verify ProxyConfig::Url normalization.
        let cdn = Cdn::new_http_for_test(vec![Server::simple("cdn-proxy-target.invalid", true, 0.0)])
            .with_proxy(ProxyConfig::Url(proxy_addr));
        assert!(cdn.uses_proxy());
        assert_eq!(cdn.http_pool_generation(), 0);

        let body = cdn.chunk(42, &[0xde, 0xad]).await.unwrap();
        assert_eq!(body, b"proxy-recovered-ok");
        assert_eq!(seen_requests.load(Ordering::SeqCst), 3);
        assert!(
            cdn.http_pool_generation() >= 2,
            "stream drop and HTTP 502 must evict stale proxy pool connections"
        );
    }

    #[tokio::test]
    async fn http_502_504_exhaustion_and_407_proxy_auth_are_classified_deterministically() {
        // 1) Exhausted HTTP 502 Bad Gateway -> retryable ProxyOrGateway with exact status and no URL leak.
        let proxy_502 = spawn_sequenced_proxy(|_, _| {
            b"HTTP/1.1 502 Bad Gateway\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        })
        .await;
        let cdn_502 = Cdn::new_http_for_test(vec![Server::simple("edge1.invalid", true, 0.0)])
            .with_proxy(ProxyConfig::Url(format!("http://{proxy_502}")));
        let err_502 = cdn_502.manifest(7, 8, 999888777).await.unwrap_err();
        let diag_502 = err_502.diagnostic();
        assert_eq!(diag_502.class, crate::ErrorClass::ProxyOrGateway);
        assert!(diag_502.retryable);
        assert!(err_502.is_gateway_error());
        assert!(!err_502.is_auth_forbidden());
        assert!(!err_502.is_proxy_auth_required());
        assert_eq!(diag_502.http_status, Some(502));
        assert!(!format!("{err_502} | {err_502:?}").contains("999888777"));

        // 2) Exhausted HTTP 504 Gateway Timeout -> retryable ProxyOrGateway.
        let proxy_504 = spawn_sequenced_proxy(|_, _| {
            b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        })
        .await;
        let cdn_504 = Cdn::new_http_for_test(vec![Server::simple("edge1.invalid", true, 0.0)])
            .with_proxy(ProxyConfig::Url(format!("http://{proxy_504}")));
        let err_504 = cdn_504.chunk(7, &[0x12]).await.unwrap_err();
        assert_eq!(err_504.classify(), crate::ErrorClass::ProxyOrGateway);
        assert!(err_504.is_retryable());
        assert_eq!(err_504.http_status(), Some(504));

        // 3) HTTP 407 Proxy Authentication Required -> fails fast on attempt 1 (0 wasted retries).
        let hits_407 = Arc::new(AtomicUsize::new(0));
        let hits_407_srv = hits_407.clone();
        let proxy_407 = spawn_sequenced_proxy(move |_, _| {
            hits_407_srv.fetch_add(1, Ordering::SeqCst);
            b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        })
        .await;
        let cdn_407 = Cdn::new_http_for_test(vec![
            Server::simple("edge1.invalid", true, 0.0),
            Server::simple("edge2.invalid", true, 5.0),
            Server::simple("edge3.invalid", true, 10.0),
        ])
        .with_proxy(ProxyConfig::Url(format!("http://{proxy_407}")));
        let err_407 = cdn_407.chunk(7, &[0x34]).await.unwrap_err();
        assert_eq!(err_407.classify(), crate::ErrorClass::ProxyAuthRequired);
        assert!(err_407.is_proxy_auth_required());
        assert!(!err_407.is_auth_forbidden());
        assert!(!err_407.is_retryable());
        assert_eq!(err_407.http_status(), Some(407));
        assert_eq!(hits_407.load(Ordering::SeqCst), 1, "HTTP 407 must fail fast without retrying edges");

        // 4) Permanent HTTP 404 -> non-retryable ClientHttp.
        let host_404 = spawn_mock_cdn(|_| (404, Vec::new())).await;
        let cdn_404 = Cdn::new_http_for_test(vec![Server::simple(host_404, true, 0.0)]);
        let err_404 = cdn_404.chunk(7, &[0x56]).await.unwrap_err();
        assert_eq!(err_404.classify(), crate::ErrorClass::ClientHttp);
        assert!(!err_404.is_retryable());
        assert_eq!(err_404.http_status(), Some(404));

        // 5) Storage vs Integrity vs Cancelled classification checks.
        assert_eq!(
            Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied")).classify(),
            crate::ErrorClass::Storage
        );
        assert!(!Error::Format("corrupt".into()).is_retryable());
        assert_eq!(Error::Format("corrupt".into()).classify(), crate::ErrorClass::Integrity);
        assert_eq!(Error::Cancelled.classify(), crate::ErrorClass::Cancelled);
        assert!(!Error::Cancelled.is_retryable());
    }

    #[tokio::test]
    async fn half_packet_chunked_body_truncated_header_and_manifest_verified_recover_cleanly() {
        // 1) Attempt 0 sends half-packet response headers; attempt 1 sends truncated chunked body;
        //    attempt 2 succeeds with complete body.
        let flaky_proxy = spawn_sequenced_proxy(|seq, _| match seq {
            0 => b"HTTP/1.1 200 OK\r\nCont".to_vec(),
            1 => b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n20\r\npartial-chunk".to_vec(),
            _ => b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\nfull-valid-chunk".to_vec(),
        })
        .await;
        let cdn = Cdn::new_http_for_test(vec![Server::simple("chunked.invalid", true, 0.0)])
            .with_proxy(ProxyConfig::Url(format!("http://{flaky_proxy}")));
        let data = cdn.chunk(9, &[0xaa, 0xbb]).await.unwrap();
        assert_eq!(data, b"full-valid-chunk");
        assert!(cdn.http_pool_generation() >= 2);

        // 2) manifest_verified recovers from close-delimited truncated ZIP half-packet via failover/retry.
        let valid_manifest = crate::Manifest {
            depot: 4200,
            gid: 5555,
            encrypted_names: false,
            files: vec![crate::manifest::FileEntry {
                name: "mod/content.pak".into(),
                size: 0,
                sha: vec![0; 20],
                chunks: vec![],
                directory: false,
                executable: false,
                link: None,
            }],
            original_size: 0,
            compressed_size: 0,
        };
        let full_zip = zip_manifest_bytes(&valid_manifest);
        let half_zip = full_zip[..full_zip.len() / 2].to_vec();

        let half_for_srv = half_zip.clone();
        let full_for_srv = full_zip.clone();
        let manifest_proxy = spawn_sequenced_proxy(move |seq, _| {
            if seq == 0 {
                // Close-delimited HTTP/1.1 response WITHOUT Content-Length cut mid-ZIP!
                let mut raw = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
                raw.extend_from_slice(&half_for_srv);
                raw
            } else {
                let mut raw = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    full_for_srv.len()
                )
                .into_bytes();
                raw.extend_from_slice(&full_for_srv);
                raw
            }
        })
        .await;
        let cdn_m = Cdn::new_http_for_test(vec![
            Server::simple("m1.invalid", true, 0.0),
            Server::simple("m2.invalid", true, 5.0),
        ])
        .with_proxy(ProxyConfig::Url(format!("http://{manifest_proxy}")));
        let parsed = cdn_m.manifest_verified(4200, 5555, 12345).await.unwrap();
        assert_eq!((parsed.depot, parsed.gid, parsed.files.len()), (4200, 5555, 1));
        assert_eq!(cdn_m.servers.lock().unwrap().last().unwrap().0.host, "m1.invalid");

        // 3) Persistent close-delimited truncated manifest ZIP classifies as retryable TransportDrop.
        let half_only = half_zip.clone();
        let trunc_only_proxy = spawn_sequenced_proxy(move |_, _| {
            let mut raw = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
            raw.extend_from_slice(&half_only);
            raw
        })
        .await;
        let cdn_trunc = Cdn::new_http_for_test(vec![Server::simple("m-trunc.invalid", true, 0.0)])
            .with_proxy(ProxyConfig::Url(format!("http://{trunc_only_proxy}")));
        let err = cdn_trunc.manifest_verified(4200, 5555, 12345).await.unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::TransportDrop);
        assert!(err.is_retryable());
        assert!(err.is_transport_drop());

        // 4) Wrong manifest identity (depot/gid mismatch) is rejected as Integrity error.
        let wrong_manifest = crate::Manifest { gid: 9999, ..valid_manifest };
        let wrong_zip = zip_manifest_bytes(&wrong_manifest);
        let wrong_host = spawn_mock_cdn(move |_| (200, wrong_zip.clone())).await;
        let cdn_wrong = Cdn::new_http_for_test(vec![Server::simple(wrong_host, true, 0.0)]);
        let err_id = cdn_wrong.manifest_verified(4200, 5555, 12345).await.unwrap_err();
        assert_eq!(err_id.classify(), crate::ErrorClass::Integrity);
        assert!(!err_id.is_retryable());
    }
}
