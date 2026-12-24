//! Finds CM servers through Steam's public directory API.

use crate::connection::ProxyResolution;
use crate::{Error, Result};
use serde::Deserialize;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const DIRECTORY: &str =
    "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json";
const DIRECTORY_HOST: &str = "api.steampowered.com";

/// Fallback servers if the directory itself is unreachable.
const FALLBACK: &[&str] = &["ext1-fra2.steamserver.net:443", "ext2-ams1.steamserver.net:443"];

/// Shared default HTTP client retained for direct reuse tests.
#[cfg(test)]
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| build_directory_client(&ProxyResolution::Direct));

/// Proxy-aware cached HTTP client keyed by [`ProxyResolution`] so CM directory
/// discovery follows `STEAMINRUST_PROXY` parity with WebSocket CM and CDN traffic,
/// and can be evicted after a proxy disconnect or gateway failure.
static PROXY_HTTP: LazyLock<Mutex<Option<(ProxyResolution, reqwest::Client)>>> =
    LazyLock::new(|| Mutex::new(None));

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

fn client_for_proxy(proxy: &ProxyResolution) -> reqwest::Client {
    let mut guard = PROXY_HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_proxy, client)) = guard.as_ref() {
        if cached_proxy == proxy {
            return client.clone();
        }
    }
    let client = build_directory_client(proxy);
    *guard = Some((proxy.clone(), client.clone()));
    client
}

/// Evict the pooled CM directory HTTP client so stale proxy sockets are not
/// reused after a proxy restart or link disconnect.
pub fn evict_http_client() {
    *PROXY_HTTP.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
        if let Some(list) = list.filter(|l| !l.is_empty()) {
            self.last_good = Some((now, list));
            self.retry_at = Some(now + SUCCESS_TTL);
        } else {
            self.retry_at = Some(now + FAILURE_TTL);
        }
        self.usable(now)
    }
}
static CACHE: LazyLock<tokio::sync::Mutex<DirectoryCache>> =
    LazyLock::new(|| tokio::sync::Mutex::new(DirectoryCache::default()));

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

async fn fetch_websocket_servers_from(url: &str, proxy: &ProxyResolution) -> Result<Vec<String>> {
    let first = client_for_proxy(proxy);
    match fetch_once(&first, url).await {
        Ok(list) => Ok(list),
        Err(err) => {
            let diag = err.diagnostic();
            if diag.class.is_transport_or_proxy_drop() {
                tracing::warn!(
                    error_class = diag.class.code(),
                    http_status = diag.http_status,
                    "CM directory transient proxy/transport error; rebuilding client and retrying once"
                );
                evict_http_client();
                let fresh = client_for_proxy(proxy);
                fetch_once(&fresh, url).await
            } else {
                Err(err)
            }
        }
    }
}

/// WebSocket CM endpoints (`host:port`), best first.
pub async fn websocket_servers() -> Result<Vec<String>> {
    let mut cache = CACHE.lock().await;
    if let Some(list) = cache.cached(Instant::now()) { return list; }
    let proxy = crate::connection::resolve_proxy_for_host(DIRECTORY_HOST);
    let fetched = fetch_websocket_servers_from(DIRECTORY, &proxy).await;

    if let Err(err) = &fetched {
        let diag = err.diagnostic();
        tracing::warn!(
            error_class = diag.class.code(),
            retryable = diag.retryable,
            http_status = diag.http_status,
            "CM directory unavailable; using recent discovery or fallback"
        );
    }
    cache.finish(Instant::now(), fetched.ok())
}

fn fallback() -> Result<Vec<String>> {
    if FALLBACK.is_empty() {
        return Err(Error::NoServers);
    }
    Ok(FALLBACK.iter().map(|s| s.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
