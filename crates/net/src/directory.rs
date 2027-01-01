//! Finds CM servers through Steam's public directory API.

use crate::connection::ProxyResolution;
use crate::{Error, Result};
use serde::Deserialize;
use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

const DIRECTORY: &str =
    "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json";
const DIRECTORY_HOST: &str = "api.steampowered.com";

/// Fallback servers if the directory itself is unreachable.
const FALLBACK: &[&str] = &["ext1-fra2.steamserver.net:443", "ext2-ams1.steamserver.net:443"];

/// Shared default HTTP client retained for direct reuse tests.
#[cfg(test)]
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| build_directory_client(&ProxyResolution::Direct));

#[cfg(test)]
fn http_client() -> &'static reqwest::Client {
    &HTTP
}

fn build_directory_client(proxy: &ProxyResolution) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .no_proxy();
    if let ProxyResolution::Url(raw) = proxy {
        match reqwest::Proxy::all(raw) {
            Ok(p) => builder = builder.proxy(p),
            Err(_) => {
                tracing::warn!("invalid CM directory proxy URL configured; falling back to direct");
            }
        }
    }
    builder.build().unwrap_or_default()
}

/// Explicit link/proxy invalidation retires the current source even when the
/// next resolved setting compares equal (e.g. direct-to-direct after wake).
pub fn evict_http_client() {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).retire();
}

#[derive(Deserialize)]
struct Envelope {
    response: Body,
}
#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    serverlist: Vec<Server>,
}
#[derive(Deserialize)]
struct Server {
    endpoint: String,
    #[serde(rename = "type")]
    kind: String,
}

// Preserve actual discovered endpoint spelling/order. Normalize only the
// identity used to eliminate duplicate dials (DNS case, IPv6 spelling, numeric
// port). Do not rewrite or synthesize any endpoint for Connection::connect.
fn endpoint_key(endpoint: &str) -> Option<String> {
    if endpoint.is_empty() || endpoint.len() > 260 || !endpoint.is_ascii()
        || endpoint.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()
            || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#' | b'%')) {
        return None;
    }
    let (host, port) = if let Some(rest) = endpoint.strip_prefix('[') {
        let (ip, suffix) = rest.split_once(']')?;
        let ip = ip.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if suffix.is_empty() { None } else { Some(suffix.strip_prefix(':')?) };
        (format!("[{ip}]"), port)
    } else {
        let (host, port) = match endpoint.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (endpoint, None),
        };
        if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
            (ip.to_string(), port)
        } else {
            let name = host.strip_suffix('.').unwrap_or(host);
            // Reject ambiguous numeric authorities and malformed DNS labels.
            // Preserve a legitimate trailing root dot in the actual TLS name.
            if name.is_empty() || name.len() > 253
                || name.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                || !name.split('.').all(|label| !label.is_empty() && label.len() <= 63
                    && label.as_bytes()[0].is_ascii_alphanumeric()
                    && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                    && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
                return None;
            }
            (host.to_ascii_lowercase(), port)
        }
    };
    let port = match port {
        // Direct WSS has a default port, but CONNECT sends the original
        // authority. Do not equate an implicit port with an explicit 443
        // or rewrite either: that could discard the usable proxy authority.
        None => return Some(host),
        Some(p) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) =>
            p.parse::<u16>().ok().filter(|n| *n != 0)?,
        _ => return None,
    };
    Some(format!("{host}:{port}"))
}
fn distinct_endpoints(list: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    list.into_iter().filter(|host| endpoint_key(host).is_some_and(|key| seen.insert(key))).collect()
}

// The directory is public, not account-specific. Coalesce cold boot and wake
// bursts; keep a briefly stale *successful* list on network failure. Never let
// a failed lookup extend the age of last-known-good endpoints.
const SUCCESS_TTL: Duration = Duration::from_secs(60);
const FAILURE_TTL: Duration = Duration::from_secs(5);
const STALE_TTL: Duration = Duration::from_secs(300);
#[derive(Default)]
struct DirectoryCache {
    last_good: Option<(Instant, Vec<String>)>,
    retry_at: Option<Instant>,
}
impl DirectoryCache {
    fn usable(&self, now: Instant) -> Result<Vec<String>> {
        match &self.last_good {
            Some((at, hosts)) if now.saturating_duration_since(*at) < STALE_TTL => Ok(hosts.clone()),
            _ => fallback(),
        }
    }
    fn cached(&self, now: Instant) -> Option<Result<Vec<String>>> {
        self.retry_at.filter(|&at| now < at).map(|_| self.usable(now))
    }
    fn finish(&mut self, now: Instant, list: Option<Vec<String>>) -> Result<Vec<String>> {
        // An all-invalid discovery is a failure, not a new successful cache
        // entry; it cannot renew last-good age or suppress fallback.
        if let Some(list) = list.map(distinct_endpoints).filter(|l| !l.is_empty()) {
            self.last_good = Some((now, list));
            self.retry_at = Some(now + SUCCESS_TTL);
        } else {
            self.retry_at = Some(now + FAILURE_TTL);
        }
        self.usable(now)
    }
}
// One live source, not a map of historical proxy URLs. The Arc is a visit
// identity: A -> B -> A must not resurrect A's old discovery or dial results.
struct DirectoryRoute {
    proxy: ProxyResolution,
    cache: tokio::sync::Mutex<DirectoryCache>,
    http: Mutex<Option<reqwest::Client>>,
}
impl DirectoryRoute {
    fn new(proxy: ProxyResolution) -> Self {
        Self { proxy, cache: Default::default(), http: Default::default() }
    }

    fn client(&self, rebuild: bool) -> reqwest::Client {
        let mut pooled = self.http.lock().unwrap_or_else(|e| e.into_inner());
        if rebuild { *pooled = None; }
        pooled.get_or_insert_with(|| build_directory_client(&self.proxy)).clone()
    }
}

#[derive(Default)]
struct ActiveDirectory {
    route: Option<Arc<DirectoryRoute>>,
    order: RoundOrder,
}
impl ActiveDirectory {
    fn retire(&mut self) {
        self.route = None;
        self.order.current = None;
        self.order.exhausted.clear();
        // Keep the monotonic round sequence; an old transport may still finish.
    }

    fn select(&mut self, proxy: ProxyResolution) -> Arc<DirectoryRoute> {
        if let Some(route) = &self.route {
            if route.proxy == proxy { return Arc::clone(route); }
        }
        self.retire();
        let route = Arc::new(DirectoryRoute::new(proxy));
        self.route = Some(Arc::clone(&route));
        route
    }

    fn current(&mut self, owner: &Arc<DirectoryRoute>, live: ProxyResolution) -> Result<&mut RoundOrder> {
        if Arc::ptr_eq(owner, &self.select(live)) { Ok(&mut self.order) } else { Err(Error::Disconnected) }
    }
}
static ACTIVE: LazyLock<Mutex<ActiveDirectory>> = LazyLock::new(Default::default);

async fn fetch_once(client: &reqwest::Client, url: &str) -> Result<Vec<String>> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| Error::Http(e.without_url()))?;
    let resp = resp
        .error_for_status()
        .map_err(|e| Error::Http(e.without_url()))?;
    let env: Envelope = resp
        .json()
        .await
        .map_err(|e| Error::Http(e.without_url()))?;
    Ok(env
        .response
        .serverlist
        .into_iter()
        .filter(|s| s.kind == "websockets")
        .map(|s| s.endpoint)
        .collect())
}

async fn fetch_from_route(url: &str, route: &DirectoryRoute, is_current: impl FnOnce() -> bool) -> Result<Vec<String>> {
    let first = route.client(false);
    match fetch_once(&first, url).await {
        Ok(list) => Ok(list),
        Err(err) => {
            let diag = err.diagnostic();
            if diag.class.is_transport_or_proxy_drop() {
                if !is_current() { return Err(Error::Disconnected); }
                tracing::warn!(
                    error_class = diag.class.code(),
                    http_status = diag.http_status,
                    "CM directory transient proxy/transport error; rebuilding client and retrying once"
                );
                let fresh = route.client(true);
                fetch_once(&fresh, url).await
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(test)]
async fn fetch_websocket_servers_from(url: &str, proxy: &ProxyResolution) -> Result<Vec<String>> {
    fetch_from_route(url, &DirectoryRoute::new(proxy.clone()), || true).await
}

fn live_directory_proxy() -> ProxyResolution {
    crate::connection::resolve_proxy_for_host(DIRECTORY_HOST)
}

async fn fetch_directory(route: Arc<DirectoryRoute>) -> Result<Vec<String>> {
    fetch_from_route(DIRECTORY, &route, || {
        ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).current(&route, live_directory_proxy()).is_ok()
    }).await
}

// Only callers for the *same visit* wait on its gate. Cancellation drops the
// gate without publishing failure/backoff. No synchronous lock spans I/O.
async fn with_servers<T, F>(
    active: &Mutex<ActiveDirectory>,
    resolve: impl Fn() -> ProxyResolution,
    fetch: impl FnOnce(Arc<DirectoryRoute>) -> F,
    accept: impl FnOnce(&mut RoundOrder, Vec<String>) -> Result<T>,
) -> Result<T>
where
    F: Future<Output = Result<Vec<String>>>,
{
    let route = active.lock().unwrap_or_else(|e| e.into_inner()).select(resolve());
    let mut cache = route.cache.lock().await;
    {
        let mut active = active.lock().unwrap_or_else(|e| e.into_inner());
        let order = active.current(&route, resolve())?;
        if let Some(list) = cache.cached(Instant::now()) { return accept(order, list?); }
    }

    let fetched = fetch(Arc::clone(&route)).await;
    let mut active = active.lock().unwrap_or_else(|e| e.into_inner());
    let order = active.current(&route, resolve())?;
    if let Err(err) = &fetched {
        let diag = err.diagnostic();
        tracing::warn!(
            error_class = diag.class.code(),
            retryable = diag.retryable,
            http_status = diag.http_status,
            "CM directory unavailable; using recent discovery or fallback"
        );
    }
    accept(order, cache.finish(Instant::now(), fetched.ok())?)
}

/// WebSocket CM endpoints (`host:port`), best first.
pub async fn websocket_servers() -> Result<Vec<String>> {
    with_servers(&ACTIVE, live_directory_proxy, fetch_directory, |_, list| Ok(list)).await
}

fn fallback() -> Result<Vec<String>> {
    let list = distinct_endpoints(FALLBACK.iter().map(|s| s.to_string()).collect());
    if list.is_empty() { Err(Error::NoServers) } else { Ok(list) }
}

/// The previous transport race already had this hard four-candidate budget.
/// Selection only happens when the existing login/reconnect flow calls us.
pub const MAX_CM_DIALS: usize = 4;

#[derive(Default)]
struct RoundOrder {
    exhausted: HashSet<String>,
    sequence: u64,
    current: Option<u64>,
}

/// A bounded batch borrowed from discovery. There are no network operations
/// on completion or drop. A canceled/abandoned round is not exhausted, and a
/// late completion can never mutate a newer round's selection.
pub struct CmConnectRound {
    sequence: u64,
    endpoints: Vec<String>,
    keys: Vec<String>,
}
impl CmConnectRound {
    pub fn endpoints(&self) -> &[String] { &self.endpoints }
    /// Only after the existing transport race truly returned. A success
    /// restores best-first discovery for the next independent connection;
    /// login is deliberately outside this ranking/transport helper.
    pub fn complete(self, success: bool) {
        ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).order.complete(&self, success);
    }
}
impl RoundOrder {
    fn begin(&mut self, list: Vec<String>) -> Result<CmConnectRound> {
        let candidates: Vec<_> = distinct_endpoints(list).into_iter()
            .filter_map(|endpoint| endpoint_key(&endpoint).map(|key| (key, endpoint))).collect();
        if candidates.is_empty() { return Err(Error::NoServers); }
        // Keep progress across unchanged/reordered successful/briefly stale
        // cache lists; removed candidates never survive into a later list.
        let known: HashSet<&str> = candidates.iter().map(|(key, _)| key.as_str()).collect();
        self.exhausted.retain(|key| known.contains(key.as_str()));
        drop(known);
        if candidates.iter().all(|(key, _)| self.exhausted.contains(key)) {
            self.exhausted.clear();
        }
        self.sequence = self.sequence.checked_add(1).ok_or(Error::NoServers)?;
        self.current = Some(self.sequence);
        let (keys, endpoints) = candidates.into_iter().filter(|(key, _)| !self.exhausted.contains(key))
            .take(MAX_CM_DIALS).unzip();
        // A short tail is one finite round; do not wrap to already failed
        // endpoints until the next existing connect request.
        Ok(CmConnectRound { sequence: self.sequence, endpoints, keys })
    }

    fn complete(&mut self, round: &CmConnectRound, success: bool) {
        if self.current != Some(round.sequence) { return; }
        self.current = None;
        if success { self.exhausted.clear(); }
        else { self.exhausted.extend(round.keys.iter().cloned()); }
    }
}

/// Discover exactly as before, then choose one bounded group for the existing
/// transport race. Never start retries, login or a background task here.
pub async fn websocket_connect_round() -> Result<CmConnectRound> {
    with_servers(&ACTIVE, live_directory_proxy, fetch_directory, RoundOrder::begin).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fixtures(names: &[&str]) -> Vec<String> { names.iter().map(|name| (*name).to_owned()).collect() }


    // These drive the actual cache gate and consumer synchronously with
    // controlled futures. No resolver environment, socket or timer is used.
    fn poll_now<F: Future>(f: std::pin::Pin<&mut F>) -> std::task::Poll<F::Output> {
        f.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }
    fn immediately<F: Future>(f: F) -> F::Output {
        match poll_now(std::pin::pin!(f)) {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("blocked behind a retired or cancelled discovery"),
        }
    }
    fn reply(
        active: &Mutex<ActiveDirectory>, live: &Mutex<ProxyResolution>,
        fetched: Option<Result<Vec<String>>>,
    ) -> Result<Vec<String>> {
        immediately(with_servers(active, || live.lock().unwrap().clone(),
            |_| std::future::ready(fetched.expect("unexpected discovery; should have hit the active cache")),
            |_, list| Ok(list)))
    }
    fn other_route() -> ProxyResolution { ProxyResolution::Url("http://proxy.invalid".into()) }

    #[test]
    fn m42v_cm_cache_and_backoff_never_cross_source_visits() {
        let active = Mutex::new(ActiveDirectory::default());
        let live = Mutex::new(ProxyResolution::Direct);
        let first = fixtures(&["a.invalid:443"]);
        let next = fixtures(&["new.invalid:443"]);
        let raw = fixtures(&["a.invalid:443", "A.invalid:0443", "bad:0"]);
        assert_eq!(reply(&active, &live, Some(Ok(raw))).unwrap(), first);
        assert_eq!(reply(&active, &live, None).unwrap(), first);

        *live.lock().unwrap() = other_route();
        assert_eq!(reply(&active, &live, Some(Err(Error::Timeout))).unwrap(), fallback().unwrap());
        assert_eq!(reply(&active, &live, None).unwrap(), fallback().unwrap());
        *live.lock().unwrap() = ProxyResolution::Direct;
        assert_eq!(reply(&active, &live, Some(Ok(next.clone()))).unwrap(), next);
        assert_eq!(reply(&active, &live, None).unwrap(), next);
    }

    #[test]
    fn m42v_cm_fast_switch_late_success_or_failure_cannot_publish_after_aba() {
        for old_fails in [false, true] {
            let active = Mutex::new(ActiveDirectory::default());
            let live = Mutex::new(ProxyResolution::Direct);
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut old = Box::pin(with_servers(&active, || live.lock().unwrap().clone(),
                |_| async { rx.await.unwrap() }, |_, list| Ok(list)));
            assert!(poll_now(old.as_mut()).is_pending());
            *live.lock().unwrap() = other_route();
            let second = fixtures(&["second.invalid:443"]);
            assert_eq!(reply(&active, &live, Some(Ok(second.clone()))).unwrap(), second);
            *live.lock().unwrap() = ProxyResolution::Direct;
            let third = fixtures(&["third.invalid:443"]);
            assert_eq!(reply(&active, &live, Some(Ok(third.clone()))).unwrap(), third);
            let late = if old_fails { Err(Error::Timeout) } else { Ok(fixtures(&["late.invalid:443"])) };
            tx.send(late).unwrap();
            assert!(matches!(immediately(old), Err(Error::Disconnected)));
            assert_eq!(reply(&active, &live, None).unwrap(), third);
        }
    }

    #[test]
    fn m42v_cm_rechecks_live_source_before_accepting_inflight_result() {
        let active = Mutex::new(ActiveDirectory::default());
        let live = Mutex::new(ProxyResolution::Direct);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut old = Box::pin(with_servers(&active, || live.lock().unwrap().clone(),
            |_| async { rx.await.unwrap() }, |_, list| Ok(list)));
        assert!(poll_now(old.as_mut()).is_pending());
        *live.lock().unwrap() = other_route(); // No new caller has looked yet.
        tx.send(Ok(fixtures(&["old.invalid"]))).unwrap();
        assert!(matches!(immediately(old), Err(Error::Disconnected)));
        assert_eq!(reply(&active, &live, Some(Ok(fixtures(&["live.invalid"])))).unwrap(), fixtures(&["live.invalid"]));
    }

    #[test]
    fn m42v_cm_cancel_releases_waiter_without_backoff_and_success_coalesces_it() {
        for cancel in [false, true] {
            let active = Mutex::new(ActiveDirectory::default());
            let live = || ProxyResolution::Direct;
            let (tx, rx) = tokio::sync::oneshot::channel();
            let mut first = Box::pin(with_servers(&active, live,
                |_| async { rx.await.unwrap() }, |_, list| Ok(list)));
            assert!(poll_now(first.as_mut()).is_pending());
            let seen = AtomicUsize::new(0);
            let mut waiter = Box::pin(with_servers(&active, live,
                |_| { seen.fetch_add(1, Ordering::SeqCst); std::future::ready(Ok(fixtures(&["waiter.invalid"]))) },
                |_, list| Ok(list)));
            assert!(poll_now(waiter.as_mut()).is_pending());
            assert_eq!(seen.load(Ordering::SeqCst), 0);
            if cancel {
                drop(first);
                assert!(tx.send(Ok(fixtures(&["abandoned.invalid"]))).is_err());
                assert_eq!(immediately(waiter).unwrap(), fixtures(&["waiter.invalid"]));
                assert_eq!(seen.load(Ordering::SeqCst), 1);
            } else {
                tx.send(Ok(fixtures(&["first.invalid"]))).unwrap();
                assert_eq!(immediately(first).unwrap(), fixtures(&["first.invalid"]));
                assert_eq!(immediately(waiter).unwrap(), fixtures(&["first.invalid"]));
                assert_eq!(seen.load(Ordering::SeqCst), 0);
            }
        }
    }

    #[test]
    fn m42v_cm_link_eviction_resets_same_proxy_and_retires_old_rounds() {
        let active = Mutex::new(ActiveDirectory::default());
        let list = fixtures(&["a.invalid", "b.invalid", "c.invalid", "d.invalid", "e.invalid"]);
        let begin = |cold: bool| immediately(with_servers(&active, || ProxyResolution::Direct,
            |_| { assert!(cold, "expected cache hit"); std::future::ready(Ok(list.clone())) }, RoundOrder::begin)).unwrap();
        let first = begin(true);
        assert_eq!(first.endpoints(), &list[..MAX_CM_DIALS]);
        active.lock().unwrap().order.complete(&first, false);
        let old = begin(false);
        assert_eq!(old.endpoints(), &list[MAX_CM_DIALS..]);
        active.lock().unwrap().retire(); // Explicit link change, still direct.
        let fresh = begin(true);
        assert_eq!(fresh.endpoints(), &list[..MAX_CM_DIALS]);
        active.lock().unwrap().order.complete(&old, true);
        active.lock().unwrap().order.complete(&fresh, false);
        assert_eq!(begin(false).endpoints(), &list[MAX_CM_DIALS..]);
    }

    #[test]
    fn w42_cm_directory_preserves_first_authority_and_filters_only_malformed_duplicates() {
        let original = fixtures(&["B.test:443", "b.test:0443", "a.test", "a.test:443",
            "[2001:db8::1]:443", "[2001:0db8:0:0:0:0:0:1]:443", "other.test:27017",
            "", "bad host:443", "https://not-a-host.test", "user@host.test:443",
            "host.test:0", "host.test:70000", "host.test:bad", "host.test:",
            "host.test:443/path", "[broken]:443", "1.2.3:443"]);
        assert_eq!(distinct_endpoints(original), fixtures(&["B.test:443", "a.test", "a.test:443",
            "[2001:db8::1]:443", "other.test:27017"]));
    }

    #[test]
    fn w42_cm_exhausted_rounds_reach_new_candidates_across_cache_refresh_and_reorder() {
        let now = Instant::now();
        let mut cache = DirectoryCache::default();
        let initial = fixtures(&["a.test:443", "A.test:443", "b.test:443", "bad:0",
            "c.test:443", "d.test:443", "e.test:443", "f.test:443"]);
        let mut order = RoundOrder::default();
        let first = order.begin(cache.finish(now, Some(initial)).unwrap()).unwrap();
        assert_eq!(first.endpoints(), fixtures(&["a.test:443", "b.test:443", "c.test:443", "d.test:443"]));
        order.complete(&first, false);
        let cached = cache.cached(now + Duration::from_secs(1)).unwrap().unwrap();
        let tail = order.begin(cached).unwrap();
        assert_eq!(tail.endpoints(), fixtures(&["e.test:443", "f.test:443"]));
        // A new begin (e.g. after cancel) has not exhausted either candidate.
        let refreshed = fixtures(&["b.test:443", "a.test:443", "f.test:443", "g.test:443",
            "c.test:443", "d.test:443", "e.test:443"]);
        let next = order.begin(cache.finish(now + SUCCESS_TTL, Some(refreshed)).unwrap()).unwrap();
        assert_eq!(next.endpoints(), fixtures(&["f.test:443", "g.test:443", "e.test:443"]));
        order.complete(&tail, false); // obsolete result cannot advance next
        order.complete(&next, false);
        let again = order.begin(cache.cached(now + SUCCESS_TTL + Duration::from_secs(1)).unwrap().unwrap()).unwrap();
        assert_eq!(again.endpoints(), fixtures(&["b.test:443", "a.test:443", "f.test:443", "g.test:443"]));
        order.complete(&again, true);
        let after_success = order.begin(cache.cached(now + SUCCESS_TTL + Duration::from_secs(2)).unwrap().unwrap()).unwrap();
        assert_eq!(after_success.endpoints(), again.endpoints());
    }

    #[test]
    fn w42_cm_success_resets_ranking_but_cancel_does_not_exhaust_tail() {
        let list = fixtures(&["a.test:443", "b.test:443", "c.test:443", "d.test:443", "e.test:443", "f.test:443"]);
        let mut order = RoundOrder::default();
        let first = order.begin(list.clone()).unwrap();
        order.complete(&first, false);
        let canceled = order.begin(list.clone()).unwrap();
        let retry = order.begin(list.clone()).unwrap();
        assert_eq!(retry.endpoints(), canceled.endpoints());
        assert_eq!(retry.endpoints(), fixtures(&["e.test:443", "f.test:443"]));
        order.complete(&canceled, false);
        order.complete(&retry, true);
        assert_eq!(order.begin(list).unwrap().endpoints(), first.endpoints());
    }

    #[test]
    fn w42_cm_invalid_discovery_does_not_extend_last_good_or_synthesize_hosts() {
        let now = Instant::now();
        let mut cache = DirectoryCache::default();
        let mut order = RoundOrder::default();
        let initial = fixtures(&["a.test:443", "b.test:443", "c.test:443", "d.test:443", "e.test:443"]);
        let r = order.begin(cache.finish(now, Some(initial.clone())).unwrap()).unwrap();
        order.complete(&r, false);
        let invalid = fixtures(&["a.test:0", "bad host", "u@host:443"]);
        assert_eq!(cache.finish(now + SUCCESS_TTL, Some(invalid.clone())).unwrap(), initial);
        assert_eq!(cache.retry_at, Some(now + SUCCESS_TTL + FAILURE_TTL));
        let tail = order.begin(cache.cached(now + SUCCESS_TTL + Duration::from_secs(1)).unwrap().unwrap()).unwrap();
        assert_eq!(tail.endpoints(), fixtures(&["e.test:443"]));
        // After the original stale TTL only the unchanged built-in fallback is
        // allowed. Returning late from a previously canceled wave cannot add it.
        let fallback_round = order.begin(cache.finish(now + STALE_TTL, Some(invalid)).unwrap()).unwrap();
        assert_eq!(fallback_round.endpoints(), fallback().unwrap());
        order.complete(&tail, false);
        let retry = order.begin(fallback().unwrap()).unwrap();
        assert_eq!(retry.endpoints(), fallback_round.endpoints());
        assert!(order.begin(Vec::new()).is_err());
    }

    #[test]
    fn wave5_wake_bursts_reuse_good_hosts_and_recover_from_negative_cache() {
        let now = Instant::now();
        let mut c = DirectoryCache::default();
        let good = vec!["cm.invalid:443".to_owned()];
        assert_eq!(c.finish(now, Some(good.clone())).unwrap(), good);
        assert_eq!(c.cached(now + Duration::from_secs(1)).unwrap().unwrap(), good);
        assert!(c.cached(now + SUCCESS_TTL).is_none());
        assert_eq!(c.finish(now + SUCCESS_TTL, None).unwrap(), good);
        assert!(c.cached(now + SUCCESS_TTL + FAILURE_TTL).is_none());
        assert_eq!(c.finish(now + STALE_TTL, None).unwrap(), fallback().unwrap());
        assert_eq!(c.finish(now + STALE_TTL + FAILURE_TTL, Some(good.clone())).unwrap(), good);
    }

    #[test]
    fn http_client_reuses_single_shared_instance() {
        let first = http_client();
        let second = http_client();
        assert!(std::ptr::eq(first, second));
    }

    #[test]
    fn fallback_returns_non_empty_endpoints() {
        let list = fallback().expect("fallback servers must be configured");
        assert!(!list.is_empty());
        assert!(list.iter().all(|endpoint| endpoint.contains(':')));
    }

    async fn spawn_raw_http_server<F>(handler: F) -> String
    where
        F: Fn(usize, String) -> Vec<u8> + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let hits = hits.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let seq = hits.fetch_add(1, Ordering::SeqCst);
                    let raw = handler(seq, req);
                    if !raw.is_empty() {
                        let _ = sock.write_all(&raw).await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        addr.to_string()
    }

    #[tokio::test]
    async fn directory_recovers_from_proxy_502_drop_and_half_packet_and_does_not_retry_407() {
        let good_json = r#"{"response":{"serverlist":[{"endpoint":"cm1.test:443","type":"websockets"},{"endpoint":"cm2.test:27017","type":"netfilter"}]}}"#;
        let ok_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{good_json}",
            good_json.len()
        )
        .into_bytes();

        // 1) Proxy returns HTTP 502 Bad Gateway on first request, then 200 OK on retry.
        let ok_502 = ok_resp.clone();
        let proxy_502 = spawn_raw_http_server(move |seq, req| {
            assert!(req.starts_with("GET http://api.steampowered.com/"), "{req}");
            if seq == 0 {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                ok_502.clone()
            }
        })
        .await;
        let servers = fetch_websocket_servers_from(
            "http://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json",
            &ProxyResolution::Url(format!("http://{proxy_502}")),
        )
        .await
        .unwrap();
        assert_eq!(servers, vec!["cm1.test:443"]);

        // 2) Proxy sends a half-packet truncated JSON body on first request, then 200 OK on retry.
        let ok_half = ok_resp.clone();
        let proxy_half = spawn_raw_http_server(move |seq, _| {
            if seq == 0 {
                let partial = &good_json[..25];
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{partial}",
                    good_json.len()
                )
                .into_bytes()
            } else {
                ok_half.clone()
            }
        })
        .await;
        let servers_half = fetch_websocket_servers_from(
            "http://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json",
            &ProxyResolution::Url(format!("http://{proxy_half}")),
        )
        .await
        .unwrap();
        assert_eq!(servers_half, vec!["cm1.test:443"]);

        // 3) Proxy drops stream immediately (0 bytes) on first request, then 200 OK on retry.
        let ok_drop = ok_resp.clone();
        let proxy_drop = spawn_raw_http_server(move |seq, _| {
            if seq == 0 { Vec::new() } else { ok_drop.clone() }
        })
        .await;
        let servers_drop = fetch_websocket_servers_from(
            "http://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json",
            &ProxyResolution::Url(format!("http://{proxy_drop}")),
        )
        .await
        .unwrap();
        assert_eq!(servers_drop, vec!["cm1.test:443"]);

        // 4) Proxy returns terminal HTTP 407 Proxy Authentication Required -> fails fast with 1 hit.
        let hits_407 = Arc::new(AtomicUsize::new(0));
        let hits_407_srv = hits_407.clone();
        let proxy_407 = spawn_raw_http_server(move |_, _| {
            hits_407_srv.fetch_add(1, Ordering::SeqCst);
            b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        })
        .await;
        let err = fetch_websocket_servers_from(
            "http://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json",
            &ProxyResolution::Url(format!("http://{proxy_407}")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::ProxyAuthRequired);
        assert!(!err.is_retryable());
        assert_eq!(err.http_status(), Some(407));
        assert_eq!(hits_407.load(Ordering::SeqCst), 1, "HTTP 407 must not retry");
        evict_http_client();
    }
}
