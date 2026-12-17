//! Finds CM servers through Steam's public directory API.

use crate::{Error, Result};
use serde::Deserialize;
use std::sync::LazyLock;
use std::time::Duration;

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

/// WebSocket CM endpoints (`host:port`), best first.
pub async fn websocket_servers() -> Result<Vec<String>> {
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

    match fetched {
        Ok(list) if !list.is_empty() => Ok(list),
        Ok(_) => fallback(),
        Err(_) => {
            tracing::warn!("CM directory unavailable, using fallback servers");
            fallback()
        }
    }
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
