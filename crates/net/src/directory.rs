//! Finds CM servers through Steam's public directory API.

use crate::{Error, Result};
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const DIRECTORY: &str =
    "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?cellid=0&format=json";

/// Fallback servers if the directory itself is unreachable.
const FALLBACK: &[&str] = &["ext1-fra2.steamserver.net:443", "ext2-ams1.steamserver.net:443"];

/// Shared HTTP client so reconnects reuse the TLS root store and connection pool.
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    // Without a timeout a dead network can hang here for a long time.
    reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_default()
});

fn http_client() -> &'static reqwest::Client {
    &HTTP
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

/// WebSocket CM endpoints (`host:port`), best first.
pub async fn websocket_servers() -> Result<Vec<String>> {
    let mut cache = CACHE.lock().await;
    if let Some(list) = cache.cached(Instant::now()) { return list; }
    let fetched: Result<Vec<String>> = async {
        let env: Envelope = http_client().get(DIRECTORY).send().await?.error_for_status()?.json().await?;
        Ok(env
            .response
            .serverlist
            .into_iter()
            .filter(|s| s.kind == "websockets")
            .map(|s| s.endpoint)
            .collect())
    }
    .await;

    if fetched.is_err() {
        tracing::warn!("CM directory unavailable; using recent discovery or fallback");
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
}
