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
    expires_at: Option<Instant>,
    generation: u64,
}

impl CachedToken {
    fn is_expired(&self) -> bool {
        self.expires_at.is_some_and(|exp| Instant::now() >= exp)
    }
}

fn compute_monotonic_expiry(expiration_time: Option<u32>) -> Option<Instant> {
    let exp = expiration_time.filter(|&t| t > 0)? as u64;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let raw_ttl = exp.saturating_sub(now_unix).saturating_sub(30);
    let clamped_ttl = raw_ttl.clamp(60, 86_400);
    Some(Instant::now() + Duration::from_secs(clamped_ttl))
}

pub struct Cdn {
    http: reqwest::Client,
    /// Servers best-first, with their average download speed in bytes/s
    /// (0 until measured); reordered as we learn which are fast.
    servers: Mutex<Vec<(Server, f64)>>,
    preferred_host: Option<String>,
    requests: AtomicUsize,
    auth: Option<Arc<dyn AuthTokenProvider>>,
    tokens: Mutex<HashMap<(u32, String), CachedToken>>,
    token_locks: Mutex<HashMap<(u32, String), Arc<tokio::sync::Mutex<()>>>>,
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
        ProxyConfig::Url(raw) => match reqwest::Proxy::all(raw) {
            Ok(p) => builder.no_proxy().proxy(p),
            Err(_) => {
                tracing::warn!("invalid CDN proxy URL configured; falling back to direct");
                builder.no_proxy()
            }
        },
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
        let http = build_http_client(&ProxyConfig::System);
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
            http,
            servers: Mutex::new(s),
            preferred_host: None,
            requests: AtomicUsize::new(0),
            auth: None,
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
        }
    }

    pub fn with_proxy(mut self, proxy: ProxyConfig) -> Self {
        self.http = build_http_client(&proxy);
        self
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

    #[cfg(test)]
    fn new_http_for_test(servers: Vec<Server>) -> Self {
        let http = build_http_client(&ProxyConfig::Direct);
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
            http,
            servers: Mutex::new(s),
            preferred_host: None,
            requests: AtomicUsize::new(0),
            auth: None,
            tokens: Mutex::new(HashMap::new()),
            token_locks: Mutex::new(HashMap::new()),
            token_gen: AtomicU64::new(0),
            auth_cooldown: Mutex::new(HashMap::new()),
            force_http_for_test: true,
            retry_backoff: Duration::ZERO,
            auth_cooldown_duration: AUTH_COOLDOWN,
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

    fn build_request(
        &self,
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
        let req = self.http.request(method, &url);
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

    fn cached_token_entry(&self, depot: u32, host: &str) -> Option<(String, u64)> {
        let mut tokens = lock_unpoisoned(&self.tokens);
        let key = (depot, host.to_string());
        if let Some(entry) = tokens.get(&key) {
            if !entry.is_expired() {
                return Some((entry.query.clone(), entry.generation));
            }
            tokens.remove(&key);
        }
        None
    }

    #[cfg(test)]
    fn cached_token(&self, depot: u32, host: &str) -> Option<String> {
        self.cached_token_entry(depot, host).map(|(q, _)| q)
    }

    fn token_singleflight_lock(&self, depot: u32, host: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock_unpoisoned(&self.token_locks);
        locks
            .entry((depot, host.to_string()))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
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
        let _guard = lock.lock().await;

        // If another worker already stored a newer token while we waited, adopt it.
        if let Some((current_query, current_gen)) = self.cached_token_entry(depot, host) {
            if current_gen != failed_gen && failed_query != Some(current_query.as_str()) {
                return Some((current_query, current_gen));
            }
        }

        match provider.token(depot, host).await {
            Ok(Some(auth)) => {
                let query = format_auth_query(&auth.token)?;
                let generation = self.token_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let expires_at = compute_monotonic_expiry(auth.expiration_time);
                {
                    let mut tokens = lock_unpoisoned(&self.tokens);
                    tokens.insert(
                        (depot, host.to_string()),
                        CachedToken {
                            query: query.clone(),
                            expires_at,
                            generation,
                        },
                    );
                }
                if failed_query == Some(query.as_str()) {
                    None
                } else {
                    Some((query, generation))
                }
            }
            Ok(None) => {
                self.invalidate_token_if_gen(depot, host, failed_gen);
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
    ///
    /// Rejects HTTP 401/403 and 5xx edges so fast-rejecting edges are never
    /// promoted to rank #1, and preserves any user-pinned `preferred_host` at
    /// index 0.
    pub async fn rank(&self) {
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
        let mut timed: Vec<(Server, f64)> = futures_util::future::join_all(list.into_iter().map(|s| {
            let req = self.build_request(reqwest::Method::HEAD, &s, "/", None);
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
        }))
        .await;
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

    async fn get(&self, depot: u32, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        let mut last = None;
        let mut tried: Vec<String> = Vec::new();
        let max_attempts = self.server_count().clamp(1, 8);
        for attempt in 0..max_attempts {
            let s = self.pick_unvisited(depot, attempt, &tried)?;
            tried.push(s.host.clone());
            let auth_host = s.auth_host();
            let mut refreshed_token = false;
            let (mut auth_query, mut token_gen) = match self.cached_token_entry(depot, auth_host) {
                Some((q, g)) => (Some(q), g),
                None => (None, 0),
            };
            let (server_err, immediate_failover) = loop {
                let req = self.build_request(reqwest::Method::GET, &s, path, auth_query.as_deref());
                let start = Instant::now();
                match req.send().await.and_then(|r| r.error_for_status()) {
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
                            self.clear_auth_cooldown(depot, auth_host);
                            self.record(&s.host, buf.len(), start.elapsed());
                            return Ok(buf);
                        }
                    }
                    Err(e) => {
                        if access_denied(e.status()) {
                            if !refreshed_token {
                                refreshed_token = true;
                                if let Some((fresh, fresh_gen)) = self
                                    .refresh_token_singleflight(depot, auth_host, auth_query.as_deref(), token_gen)
                                    .await
                                {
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
        if request_code == 0 {
            return Err(Error::ManifestRequestCodeDenied { depot, gid, eresult: 0 });
        }
        let path = format!("/depot/{depot}/manifest/{gid}/5/{request_code}");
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
}
