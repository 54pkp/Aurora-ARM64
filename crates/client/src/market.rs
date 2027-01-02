//! Signed-in steamcommunity.com session and the Community Market.
//!
//! The web session is made the same way the official client makes it: a
//! short-lived access token generated from your saved sign-in, sent as the
//! `steamLoginSecure` cookie. It lives in memory only. Listing an item still
//! needs your confirmation in the Steam Mobile app, exactly like on Steam.

use model::{AppId, SteamId};
use net::Connection;
use proto::*;
use serde_json::Value;

use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) mod big_picture_reader;

pub struct Web {
    pub http: reqwest::Client,
    pub me: SteamId,
    pub session_id: String,
    // Same existing authenticated Web session, dedicated zero-redirect GET only.
    group_http: Option<reqwest::Client>,
}

impl Web {
    /// A signed-out session, for public pages.
    pub fn anonymous() -> Web {
        Web { http: crate::http(), me: 0, session_id: String::new(), group_http: None }
    }
}

#[derive(Default)]
pub struct WebCacheInner {
    // Fetch serialization does not delay revocation of the credential.
    refresh: tokio::sync::Mutex<()>,
    state: std::sync::Mutex<WebCacheState>,
}
#[derive(Default)]
struct WebCacheState {
    retired: bool,
    cached: Option<(Arc<Web>, Instant)>,
    // A rejected full quote marks the exact cached generation; a Weak does
    // not keep credentials alive if another request renews or ends the session.
    retry_after_quote: Option<std::sync::Weak<Web>>,
}
pub type WebCache = Arc<WebCacheInner>;

/// A login/connection owns the cache. Detached workers receive only its revocable handle.
#[derive(Default)]
pub(crate) struct OwnedWebCache(pub(crate) WebCache);
impl std::ops::Deref for OwnedWebCache {
    type Target = WebCache;
    fn deref(&self) -> &WebCache { &self.0 }
}
impl Drop for OwnedWebCache {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        s.retired = true;
        s.cached = None;
        s.retry_after_quote = None;
    }
}

const COMMUNITY: &str = "https://steamcommunity.com";
const STEAM_WEB_HOSTS: [&str; 3] = ["steamcommunity.com", "store.steampowered.com", "help.steampowered.com"];

fn cached_web_valid(w: &Web, me: SteamId, elapsed: Duration) -> bool {
    me != 0 && w.me == me && elapsed < Duration::from_secs(20 * 60)
}

/// Drop the cached web session so the next call generates a fresh access token.
pub async fn invalidate_web(cache: &WebCache) {
    let mut slot = cache.state.lock().unwrap_or_else(|e| e.into_inner());
    slot.cached = None;
    slot.retry_after_quote = None;
}

// Failed quote observation is not permission to retire a shared Web cache.
// A later explicit native Retry can consume the marker only while it matches
// the exact active generation. Never retain the cookie jar via the marker.
fn mark_web_for_quote_retry(cache: &WebCache, used: &Arc<Web>) {
    let mut slot = cache.state.lock().unwrap_or_else(|e| e.into_inner());
    if !slot.retired && slot.cached.as_ref().is_some_and(|(current, _)| Arc::ptr_eq(current, used)) {
        slot.retry_after_quote = Some(Arc::downgrade(used));
    }
}

fn retire_web_for_quote_retry(cache: &WebCache, used: &Arc<Web>) -> bool {
    let mut slot = cache.state.lock().unwrap_or_else(|e| e.into_inner());
    if !slot.retired && slot.cached.as_ref().is_some_and(|(current, _)| Arc::ptr_eq(current, used))
        && slot.retry_after_quote.as_ref().is_some_and(|marked| marked.ptr_eq(&Arc::downgrade(used)))
    {
        slot.cached = None;
        slot.retry_after_quote = None;
        true
    } else {
        false
    }
}


// An actor owns the only live full-quote slot for one item and wallet
// generation. Replacing/removing that owner retires the worker before the
// next attempt or wallet event. The five-second UI Retry delay is not a TTL.
#[derive(Debug)]
pub(crate) struct MarketQuoteOwner {
    state: Arc<std::sync::Mutex<MarketQuoteState>>,
}

#[derive(Debug)]
struct MarketQuoteState {
    currency: i32,
    live: bool,
    published: bool,
    rules: Option<model::fees::Rules>,
}

#[derive(Clone)]
pub(crate) struct MarketQuoteAttempt {
    state: Arc<std::sync::Mutex<MarketQuoteState>>,
}

impl MarketQuoteOwner {
    pub(crate) fn new(currency: i32) -> Self {
        Self { state: Arc::new(std::sync::Mutex::new(MarketQuoteState {
            currency, live: true, published: false, rules: None,
        })) }
    }

    pub(crate) fn attempt(&self) -> MarketQuoteAttempt {
        MarketQuoteAttempt { state: self.state.clone() }
    }

    pub(crate) fn rules(&self, currency: Option<i32>) -> Option<model::fees::Rules> {
        let state = self.state.lock().ok()?;
        if !state.live || !state.published || currency != Some(state.currency) { return None; }
        state.rules
    }
}

impl Drop for MarketQuoteOwner {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        state.live = false;
        state.rules = None;
    }
}

impl MarketQuoteAttempt {
    // Guard synchronous side effects, not Web I/O. Old attempts cannot
    // consume/mark the shared Web retry state on a later valid quote.
    fn while_pending<T>(&self, apply: impl FnOnce() -> T) -> Option<T> {
        let state = self.state.lock().ok()?;
        if !state.live || state.published { return None; }
        Some(apply())
    }

    // The same guard protects both the fee evidence and synchronous FIFO
    // enqueue, so an old success/error cannot pass a check then publish
    // after replacement. Only the complete current response is accepted.
    pub(crate) fn publish(
        self, result: Result<model::MarketPrice, String>,
        enqueue: impl FnOnce(Result<model::MarketPrice, String>),
    ) -> bool {
        let Ok(mut state) = self.state.lock() else { return false; };
        if !state.live || state.published { return false; }
        state.rules = result.as_ref().ok().and_then(|quote|
            quote.fee_rules.filter(|_| quote.currency == state.currency));
        state.published = true;
        enqueue(result);
        true
    }
}

fn pending_quote<T>(attempt: Option<&MarketQuoteAttempt>, apply: impl FnOnce() -> T) -> Option<T> {
    match attempt {
        Some(attempt) => attempt.while_pending(apply),
        None => Some(apply()),
    }
}

#[cfg(test)]
mod market_quote_publication_tests {
    use super::*;

    fn quote(currency: i32, minimum: u64) -> Result<model::MarketPrice, String> {
        Ok(model::MarketPrice {
            currency, fee_rules: Some(model::fees::Rules { minimum, ..Default::default() }),
            ..Default::default()
        })
    }

    #[test]
    fn same_item_replacement_revokes_old_success_and_error_before_fee_or_event() {
        let old = MarketQuoteOwner::new(23);
        let old_worker = old.attempt();
        let duplicate = old_worker.clone();
        drop(old);
        let new = MarketQuoteOwner::new(23);
        assert!(new.rules(Some(23)).is_none());
        let mut count = 0;
        assert!(new.attempt().publish(quote(23, 9), |_| count += 1));
        assert!(!old_worker.publish(quote(23, 7), |_| count += 1));
        assert!(!duplicate.publish(Err("obsolete".into()), |_| count += 1));
        assert_eq!(count, 1);
        assert_eq!(new.rules(Some(23)).unwrap().minimum, 9);
    }

    #[test]
    fn current_error_or_other_currency_never_installs_fee_rules() {
        let current = MarketQuoteOwner::new(23);
        assert!(current.attempt().publish(Err("current error".into()), |r| assert!(r.is_err())));
        assert!(current.rules(Some(23)).is_none());
        let current = MarketQuoteOwner::new(23);
        assert!(current.attempt().publish(quote(24, 7), |_| {}));
        assert!(current.rules(Some(23)).is_none());
        assert!(current.rules(Some(24)).is_none());
    }

    #[test]
    fn one_terminal_and_pending_side_effects_expire_with_ownership() {
        let current = MarketQuoteOwner::new(23);
        let attempt = current.attempt();
        assert_eq!(attempt.while_pending(|| 5), Some(5));
        let once = attempt.clone();
        assert!(once.publish(quote(23, 9), |_| {}));
        assert_eq!(attempt.while_pending(|| panic!("duplicate side effect")), None::<()>);
        assert!(!attempt.clone().publish(Err("duplicate".into()), |_| panic!("duplicate terminal")));
        assert!(current.rules(Some(24)).is_none());
        drop(current);
        assert_eq!(attempt.while_pending(|| panic!("retired side effect")), None::<()>);
        assert!(!attempt.publish(quote(23, 7), |_| panic!("retired terminal")));
    }

    #[test]
    fn publication_holds_the_same_lease_lock_through_event_enqueue() {
        let owner = MarketQuoteOwner::new(23);
        let worker = owner.attempt();
        let probe = worker.clone();
        assert!(worker.publish(quote(23, 3), |_| {
            assert!(matches!(probe.state.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        }));
        assert_eq!(owner.rules(Some(23)).unwrap().minimum, 3);
    }

    #[test]
    fn retired_pending_owner_rejects_cache_effects_without_retiring_other_item() {
        let a = MarketQuoteOwner::new(23);
        let b = MarketQuoteOwner::new(23);
        let stale = a.attempt();
        let current = b.attempt();
        drop(a);
        assert_eq!(pending_quote(Some(&stale), || panic!("stale cache mutation")), None::<()>);
        assert_eq!(pending_quote(Some(&current), || 7), Some(7));
        assert_eq!(pending_quote(None, || 8), Some(8));
        assert!(current.publish(quote(23, 12), |_| {}));
        assert_eq!(b.rules(Some(23)).unwrap().minimum, 12);
    }
}

// One UI preview owns at most one full market quote. Retry session acquisition
// before the quote, never a fee rejection after the quote has started. In
// particular, an authoritative wallet rejection must not be replaced by fees
// from a second Web session while retaining the first one's buyer prices.
pub(crate) async fn one_market_price_attempt<R, RFut, Q, QFut>(
    cache: &WebCache, initial: Result<Arc<Web>, String>, full: bool,
    explicit_retry: bool, attempt: Option<&MarketQuoteAttempt>, retry_web: R, fetch_quote: Q,
) -> Result<model::MarketPrice, String>
where
    R: FnOnce() -> RFut,
    RFut: std::future::Future<Output = Result<Arc<Web>, String>>,
    Q: FnOnce(Option<Arc<Web>>) -> QFut,
    QFut: std::future::Future<Output = Result<model::MarketPrice, String>>,
{
    // An automatic full read never consumes the failure marker. When the
    // Web has already been renewed, the marker cannot retire its replacement.
    let renew = full && pending_quote(attempt, || initial.is_err() || (explicit_retry
        && initial.as_ref().is_ok_and(|used| retire_web_for_quote_retry(cache, used)))).unwrap_or(false);
    let web = if renew { retry_web().await.ok() } else { initial.ok() };
    if pending_quote(attempt, || ()).is_none() { return Err("Market quote superseded".into()); }
    let result = fetch_quote(web.clone()).await;
    // Mark a failed current generation for an explicit Retry, but do not
    // invalidate the cache during this quote or an automatic read.
    let refresh_next = full && match &result {
        Ok(q) => q.fee_rules.is_none(),
        Err(e) => !e.contains("Steam is limiting price requests")
            && !e.contains("Nobody is selling"),
    };
    if refresh_next && let Some(used) = &web {
        let _ = pending_quote(attempt, || mark_web_for_quote_retry(cache, used));
    }
    result
}

/// The signed-in web session, made on first use and renewed every 20 minutes.
pub async fn web(conn: &Connection, me: SteamId, refresh: &str, cache: &WebCache) -> Result<Arc<Web>, String> {
    let _guard = cache.refresh.lock().await;
    {
        let mut slot = cache.state.lock().unwrap_or_else(|e| e.into_inner());
        if slot.retired || me == 0 || refresh.is_empty() {
            slot.cached = None;
            slot.retry_after_quote = None;
            return Err("Steam web session unavailable".into());
        }
        if let Some((w, at)) = &slot.cached {
            if cached_web_valid(w, me, at.elapsed()) { return Ok(w.clone()); }
        }
        slot.cached = None;
        slot.retry_after_quote = None;
    }
    let req = CAuthenticationAccessTokenGenerateForAppRequest { refresh_token: Some(refresh.to_string()), steamid: Some(me), ..Default::default() };
    let r: CAuthenticationAccessTokenGenerateForAppResponse =
        conn.call("Authentication.GenerateAccessTokenForApp#1", &req).await.map_err(|e| e.to_string())?;
    let access_token = r.access_token().trim();
    if access_token.is_empty() || access_token.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';') {
        return Err("Steam didn't give a web sign-in".into());
    }
    let session_id = new_session_id();
    let jar = build_cookie_jar(me, access_token, &session_id);
    if tracing::enabled!(tracing::Level::DEBUG) {
        use reqwest::cookie::CookieStore;
        let url = reqwest::Url::parse(COMMUNITY).expect("constant Community origin");
        let names = jar.cookies(&url);
        let has_name = |name: &str| names.as_ref().and_then(|header| header.to_str().ok())
            .is_some_and(|header| header.split(';').any(|pair|
                pair.trim().split_once('=').is_some_and(|(key, _)| key == name)));
        tracing::debug!(login_cookie_present = has_name("steamLoginSecure"),
            session_cookie_present = has_name("sessionid"), "market session cookie names");
    }
    let proxy = net::connection::resolve_proxy_for_host("steamcommunity.com");
    let http = build_web_http_with_proxy(jar.clone(), &proxy)?;
    let group_http = big_picture_reader::client(jar, &proxy).ok();
    let w = Arc::new(Web { http, me, session_id, group_http });
    let mut slot = cache.state.lock().unwrap_or_else(|e| e.into_inner());
    if slot.retired { return Err("Steam web session changed".into()); }
    slot.cached = Some((w.clone(), Instant::now()));
    slot.retry_after_quote = None;
    Ok(w)
}

fn build_cookie_jar(me: SteamId, access_token: &str, session_id: &str) -> Arc<reqwest::cookie::Jar> {
    let access_token = access_token.trim();
    let session_id = session_id.trim();
    let jar = Arc::new(reqwest::cookie::Jar::default());
    for host in STEAM_WEB_HOSTS.into_iter().chain([crate::chat_attachments::HOST]) {
        let url: reqwest::Url = format!("https://{host}").parse().unwrap();
        // Omit Domain= so cookies stay host-only and cannot be sent to subdomains.
        jar.add_cookie_str(&format!("steamLoginSecure={me}%7C%7C{access_token}; Path=/; Secure; HttpOnly"), &url);
        jar.add_cookie_str(&format!("sessionid={session_id}; Path=/; Secure"), &url);
    }
    jar
}

fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn apply_market_proxy(
    builder: reqwest::ClientBuilder,
    proxy: &net::connection::ProxyResolution,
) -> reqwest::ClientBuilder {
    match proxy {
        net::connection::ProxyResolution::Direct => builder.no_proxy(),
        net::connection::ProxyResolution::Url(raw) => {
            let normalized = normalize_proxy_url(raw);
            match reqwest::Proxy::all(&normalized) {
                Ok(p) => builder
                    .no_proxy()
                    .proxy(p.no_proxy(reqwest::NoProxy::from_string("127.0.0.1,localhost,::1"))),
                Err(_) => {
                    tracing::warn!("invalid market proxy URL configured; falling back to direct");
                    builder.no_proxy()
                }
            }
        }
    }
}

fn build_web_http_with_proxy(
    jar: Arc<reqwest::cookie::Jar>,
    proxy: &net::connection::ProxyResolution,
) -> Result<reqwest::Client, String> {
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().iter().any(|url| url.host_str() == Some(crate::chat_attachments::HOST)) {
            return attempt.error("Steam Chat redirected the request");
        }
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if check_steam_url_parts(attempt.url(), &STEAM_WEB_HOSTS).is_ok() {
            attempt.follow()
        } else {
            attempt.error("redirect leaves allowed Steam origins")
        }
    });
    let builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .cookie_provider(jar)
        .redirect(redirect)
        .timeout(Duration::from_secs(20));
    apply_market_proxy(builder, proxy).build().map_err(|e| e.to_string())
}

fn build_web_http(jar: Arc<reqwest::cookie::Jar>) -> Result<reqwest::Client, String> {
    let proxy = net::connection::resolve_proxy_for_host("steamcommunity.com");
    build_web_http_with_proxy(jar, &proxy)
}

fn market_public_http() -> reqwest::Client {
    let proxy = net::connection::resolve_proxy_for_host("steamcommunity.com");
    let builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20));
    apply_market_proxy(builder, &proxy).build().unwrap_or_else(|_| crate::http())
}

fn decode_percent_segment(seg: &str) -> Result<String, String> {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).and_then(|s| std::str::from_utf8(s).ok()).ok_or_else(|| "invalid percent-encoding in URL path".to_string())?;
            let b = u8::from_str_radix(hex, 16).map_err(|_| "invalid percent-encoding in URL path".to_string())?;
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    if out.iter().any(|&b| b == b'/' || b == b'\\' || b < 0x20 || b == 0x7f) {
        return Err("forbidden character in URL path".into());
    }
    String::from_utf8(out).map_err(|_| "non-UTF-8 URL path".into())
}

fn check_segment(seg: &str) -> Result<(), String> {
    if seg == "." || seg == ".." {
        return Err("path traversal in URL".into());
    }
    let decoded = decode_percent_segment(seg)?;
    if decoded == "." || decoded == ".." {
        return Err("encoded path traversal in URL".into());
    }
    Ok(())
}

fn check_steam_url_parts(url: &reqwest::Url, allowed_hosts: &[&str]) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err("Steam URL must use https".into());
    }
    let Some(host) = url.host_str() else {
        return Err("Steam URL missing host".into());
    };
    if !allowed_hosts.contains(&host) {
        return Err("not a Steam URL".into());
    }
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return Err("unexpected authority components in Steam URL".into());
    }
    if let Some(segments) = url.path_segments() {
        for seg in segments {
            check_segment(seg)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_steam_url_hosts(raw: &str, allowed_hosts: &[&str]) -> Result<reqwest::Url, String> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) || raw.contains('\\') {
        return Err("forbidden character in URL".into());
    }
    let url = reqwest::Url::parse(raw).map_err(|e| e.to_string())?;
    check_steam_url_parts(&url, allowed_hosts)?;
    // Check raw pre-normalization segments so literal `/../` is rejected before Url::parse collapses it.
    if let Some((_, after_scheme)) = raw.split_once("://") {
        let before_q = after_scheme.split(['?', '#']).next().unwrap_or("");
        if let Some((_, raw_path)) = before_q.split_once('/') {
            for seg in raw_path.split('/') {
                check_segment(seg)?;
            }
        }
    }
    Ok(url)
}

pub(crate) fn validate_steam_url(raw: &str, expected_host: &str) -> Result<reqwest::Url, String> {
    validate_steam_url_hosts(raw, &[expected_host])
}

fn new_session_id() -> String {
    auth::random_hex(12)
}

/// Every game with items in an account's inventory, read from the
/// `g_rgAppContextData` list that Steam's inventory page is built from.
pub async fn inventory_apps(web: Option<&Web>, steam_id: SteamId) -> (Result<Vec<model::InventoryApp>, String>, Option<model::fees::Rules>) {
    let (apps, fees) = inventory_apps_with_wallet(web, steam_id).await;
    (apps, fees.map(|(_, rules)| rules))
}

pub(crate) async fn inventory_apps_with_wallet(web: Option<&Web>, steam_id: SteamId) -> (Result<Vec<model::InventoryApp>, String>, Option<(i32, model::fees::Rules)>) {
    let url = profile_inventory_url(steam_id);
    let client = web.map(|w| w.http.clone()).unwrap_or_else(market_public_http);
    let body = community_page(&client, &url, true, None).await;
    match body {
        Ok(b) => (parse_app_contexts(&b), wallet_rates(&b).filter(|_| web.is_some_and(|w| w.me == steam_id && steam_id != 0))),
        Err(e) => (Err(e), None),
    }
}

fn transient_http_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502 | 503 | 504)
}

// Only these idempotent HTML GETs may repeat after a transient transport or gateway failure.
async fn community_page(
    http: &reqwest::Client, url: &str, retry: bool, mut quote: Option<&mut WalletQuotePage>,
) -> Result<String, String> {
    let mut retry = retry;
    let mut request_slot = 0;
    loop {
        if let Some(page) = quote.as_deref_mut() {
            page.evidence.http[request_slot] = Some(WalletHttpEvidence::NoResponse);
        }
        let attempt = match http.get(url).send().await {
            Ok(r) => {
                let status = r.status();
                let login_redirect = r.url().path().split('/').any(|part| part.eq_ignore_ascii_case("login"));
                if let Some(page) = quote.as_deref_mut() {
                    page.evidence.http[request_slot] = Some(WalletHttpEvidence::Response {
                        http_status: status.as_u16(),
                        login_redirect,
                    });
                } else {
                    tracing::debug!(http_status = status.as_u16(), login_redirect, "market Community page");
                }
                if retry && transient_http_status(status) {
                    retry = false;
                    request_slot = 1;
                    continue;
                }
                if status != reqwest::StatusCode::OK { return Err(format!("Steam answered {status}")); }
                if r.url().host_str() != Some("steamcommunity.com") || login_redirect {
                    return Err("Steam web sign-in required".into());
                }
                if let Some(page) = quote.as_deref_mut() {
                    page.require_expected_endpoint(url, r.url())?;
                }
                r.text().await
            }
            Err(e) => Err(e),
        };
        match attempt {
            Ok(body) => return Ok(body),
            Err(e) if retry && transient_page_error(&e) => {
                retry = false;
                request_slot = 1;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn transient_page_error(e: &reqwest::Error) -> bool {
    use std::error::Error;
    if e.is_connect() || e.is_timeout() || e.is_body() { return true; }
    let mut cause = e.source();
    while let Some(err) = cause {
        if err.downcast_ref::<std::io::Error>().is_some_and(|io| matches!(io.kind(),
            std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset |
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof)) { return true; }
        // HTTP/1 peer closed after headers/before a complete message (hyper).
        if err.to_string().to_ascii_lowercase().contains("connection closed before message completed") { return true; }
        cause = err.source();
    }
    false
}

/// Fee rules for the signed-in wallet, from a page's `g_rgWalletInfo`.
pub fn wallet_rules(body: &str) -> Option<model::fees::Rules> {
    wallet_rates(body).map(|(_, r)| r)
}

pub(crate) fn known_currency(code: i32) -> bool {
    code > 0 && !model::currency(code).0.is_empty()
}

fn code(v: &Value) -> Option<i32> {
    match v {
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => i32::try_from(v.as_u64()?).ok(),
    }
}

type WalletRates = Result<(i32, model::fees::Rules), WalletFeeReject>;

// Fixed, data-free codes for the first rejection in the existing quote path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalletFeeReject {
    ListingPageUnavailable,
    MarketHomeUnavailable,
    InventoryUnavailable,
    WalletAssignmentUnavailable,
    FeesDisabled,
    InvalidFeeFlag,
    MissingCurrency,
    InvalidCurrency,
    ConflictingCurrency,
    UnsupportedCurrency,
    MissingMinimum,
    InvalidMinimum,
    MissingPercent,
    InvalidPercent,
    MissingBase,
    InvalidBase,
    MissingPublisherDefault,
    InvalidPublisherDefault,
    Unauthenticated,
    QuoteCurrencyMismatch,
}

impl WalletFeeReject {
    fn code(self) -> &'static str {
        match self {
            Self::ListingPageUnavailable => "listing.page_unavailable",
            Self::MarketHomeUnavailable => "market_home.page_unavailable",
            Self::InventoryUnavailable => "inventory.page_unavailable",
            Self::WalletAssignmentUnavailable => "wallet.assignment_unavailable",
            Self::FeesDisabled => "wallet.fees_disabled",
            Self::InvalidFeeFlag => "wallet.fee_flag_invalid",
            Self::MissingCurrency => "wallet.currency_missing",
            Self::InvalidCurrency => "wallet.currency_invalid",
            Self::ConflictingCurrency => "wallet.currency_conflict",
            Self::UnsupportedCurrency => "wallet.currency_unsupported",
            Self::MissingMinimum => "wallet.fee_minimum_missing",
            Self::InvalidMinimum => "wallet.fee_minimum_invalid",
            Self::MissingPercent => "wallet.fee_percent_missing",
            Self::InvalidPercent => "wallet.fee_percent_invalid",
            Self::MissingBase => "wallet.fee_base_missing",
            Self::InvalidBase => "wallet.fee_base_invalid",
            Self::MissingPublisherDefault => "wallet.publisher_default_missing",
            Self::InvalidPublisherDefault => "wallet.publisher_default_invalid",
            Self::Unauthenticated => "quote.unauthenticated",
            Self::QuoteCurrencyMismatch => "quote.currency_mismatch",
        }
    }
}

fn wallet_rates(body: &str) -> Option<(i32, model::fees::Rules)> {
    checked_wallet_rates(body).ok()
}

fn checked_wallet_rates(body: &str) -> WalletRates {
    let v = wallet_assignment(body).map_err(|_| WalletFeeReject::WalletAssignmentUnavailable)?;
    let rates = validate_wallet_rates(&v);
    // Non-quote callers retain their independent shape event. Quote shape is
    // recorded only in the scoped aggregate, never attributed to inventory.
    tracing::debug!(
        fee_type = wallet_field_type(v.get("wallet_fee")),
        currency_type = wallet_field_type(v.get("wallet_currency")),
        minimum_type = wallet_field_type(v.get("wallet_fee_minimum")),
        base_type = wallet_field_type(v.get("wallet_fee_base")),
        percent_type = wallet_field_type(v.get("wallet_fee_percent")),
        publisher_default_type = wallet_field_type(v.get("wallet_publisher_fee_percent_default")),
        validation_code = rates.as_ref().map_or_else(|reject| reject.code(), |_| "wallet.validated"),
        "market wallet evidence shape"
    );
    rates
}

// Diagnostic only: the deepest failed check on a scanned candidate, unless
// the existing markup scan terminated on a broken script envelope. A miss
// does not prove that the page omitted wallet data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum WalletExtractStage {
    NoCandidate,
    ScriptBoundary,
    UnrecognizedAssignment,
    NonObjectRhs,
    InvalidJson,
    TailBoundary,
    Extracted,
}

impl WalletExtractStage {
    fn code(self) -> &'static str {
        match self {
            Self::NoCandidate => "no_candidate",
            Self::ScriptBoundary => "script_boundary",
            Self::UnrecognizedAssignment => "unrecognized_assignment",
            Self::NonObjectRhs => "non_object_rhs",
            Self::InvalidJson => "invalid_json",
            Self::TailBoundary => "tail_boundary",
            Self::Extracted => "extracted",
        }
    }
}

// Match the assignment, not a reference, a property with a similar name, or a
// brace further down the page. Do not search past the first actual JSON object:
// a disabled wallet or bad currency is authoritative and must fail closed.
fn wallet_assignment(body: &str) -> Result<Value, WalletExtractStage> {
    use WalletExtractStage::*;
    if !body.trim_start().starts_with('<') { return script_wallet_assignment(body); }
    // Ignore markup and attributes (including user-controlled descriptions).
    let mut rest = body;
    let mut stage = NoCandidate;
    while let Some(at) = rest.find("<script") {
        rest = &rest[at + "<script".len()..];
        if !rest.starts_with(|c: char| c == '>' || c.is_ascii_whitespace()) {
            stage = stage.max(ScriptBoundary);
            continue;
        }
        let (_, content) = rest.split_once('>').ok_or(ScriptBoundary)?;
        let (script, tail) = content.split_once("</script>").ok_or(ScriptBoundary)?;
        match script_wallet_assignment(script) {
            Ok(value) => return Ok(value),
            Err(failed) => stage = stage.max(failed),
        }
        rest = tail;
    }
    Err(stage)
}

// Track literals and comments so text mentioning an assignment inside a
// string, template, or comment cannot be mistaken for wallet data.
fn live_js_prefix(bytes: &[u8]) -> bool {
    let (mut i, mut quote, mut line, mut block) = (0, 0u8, false, false);
    while i < bytes.len() {
        let c = bytes[i];
        if line {
            line = !matches!(c, b'\n' | b'\r');
        } else if block {
            if c == b'*' && bytes.get(i+1) == Some(&b'/') { block = false; i += 1; }
        } else if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            } else if quote != b'`' && matches!(c, b'\n' | b'\r') {
                // Single/double-quoted JS strings cannot span unescaped newlines;
                // resetting here prevents an earlier regex literal (e.g. /['"]/)
                // from poisoning subsequent lines.
                quote = 0;
            }
        } else if matches!(c, b'\'' | b'"' | b'`') {
            quote = c;
        } else if c == b'/' {
            match bytes.get(i+1) { Some(b'/') => { line = true; i += 1; }, Some(b'*') => { block = true; i += 1; }, _ => {} }
        }
        i += 1;
    }
    quote == 0 && !line && !block
}

fn decode_js_string_literal(s: &str) -> Option<(String, usize)> {
    let mut chars = s.char_indices();
    let (_, quote) = chars.next()?;
    if !matches!(quote, '"' | '\'') {
        return None;
    }
    let mut out = String::new();
    while let Some((idx, c)) = chars.next() {
        if c == '\\' {
            let (_, esc) = chars.next()?;
            match esc {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?.1);
                    }
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    out.push(char::from_u32(code)?);
                }
                other => out.push(other),
            }
        } else if c == quote {
            return Some((out, idx + c.len_utf8()));
        } else if matches!(c, '\n' | '\r') {
            return None;
        } else {
            out.push(c);
        }
    }
    None
}

fn parse_json_parse_object(rhs: &str) -> Option<Result<(Value, usize), WalletExtractStage>> {
    use WalletExtractStage::*;
    let after_fn = rhs.strip_prefix("JSON.parse")?;
    let trimmed_fn = after_fn.trim_start();
    let after_lparen = trimmed_fn.strip_prefix('(')?;
    let trimmed_arg = after_lparen.trim_start();
    let arg_offset = rhs.len() - trimmed_arg.len();
    let (decoded, str_len) = match decode_js_string_literal(trimmed_arg) {
        Some(v) => v,
        None => return Some(Err(InvalidJson)),
    };
    let after_str = &rhs[arg_offset + str_len..];
    let trimmed_close = after_str.trim_start();
    let Some(after_rparen) = trimmed_close.strip_prefix(')') else {
        return Some(Err(InvalidJson));
    };
    let end_offset = rhs.len() - after_rparen.len();
    let value: Value = match serde_json::from_str(&decoded) {
        Ok(v) => v,
        Err(_) => return Some(Err(InvalidJson)),
    };
    if !value.is_object() {
        return Some(Err(NonObjectRhs));
    }
    Some(Ok((value, end_offset)))
}

fn is_valid_statement_tail(raw_tail: &str) -> bool {
    let trimmed = raw_tail.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with([';', '}'])
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
    {
        return true;
    }
    let leading_ws = &raw_tail[..raw_tail.len() - trimmed.len()];
    leading_ws.contains(['\n', '\r'])
        && !trimmed.starts_with(['+', '-', '*', '/', '.', '[', '(', '?', ':', ',', '=', '&', '|', '^', '%'])
}

fn script_wallet_assignment(body: &str) -> Result<Value, WalletExtractStage> {
    use WalletExtractStage::*;
    const NAME: &str = "g_rgWalletInfo";
    let mut stage = NoCandidate;
    for (at, _) in body.match_indices(NAME) {
        stage = stage.max(UnrecognizedAssignment);
        let raw_before = &body[..at];
        let before = raw_before.trim_end();
        let statement = |prefix: &str| prefix.is_empty() || prefix.ends_with([';', '{', '}']);
        let newline_statement = |raw: &str| raw.trim_end_matches([' ', '\t']).ends_with(['\n', '\r']);
        let declaration = raw_before.ends_with(char::is_whitespace) && ["var", "let", "const"].iter().any(|kw| {
            before.strip_suffix(*kw).is_some_and(|p| p.chars().next_back().is_none_or(|c|
                !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))))
        });
        let window_global = raw_before.strip_suffix("window.").is_some_and(|prefix| {
            statement(prefix.trim_end()) || newline_statement(prefix)
        });
        if !statement(before) && !newline_statement(raw_before) && !declaration && !window_global { continue; }
        let Some(rhs) = body[at + NAME.len()..].trim_start().strip_prefix('=') else { continue };
        let rhs = rhs.trim_start();
        if !rhs.starts_with('{') && !rhs.starts_with("JSON.parse") {
            stage = stage.max(NonObjectRhs);
            continue;
        }
        if !live_js_prefix(&body.as_bytes()[..at]) { continue; }
        let (value, end_offset) = if rhs.starts_with('{') {
            let mut stream = serde_json::Deserializer::from_str(rhs).into_iter::<Value>();
            let value = stream.next().and_then(Result::ok).ok_or(InvalidJson)?;
            (value, stream.byte_offset())
        } else {
            match parse_json_parse_object(rhs) {
                Some(Ok(pair)) => pair,
                Some(Err(NonObjectRhs)) => {
                    stage = stage.max(NonObjectRhs);
                    continue;
                }
                Some(Err(err)) => return Err(err),
                None => {
                    stage = stage.max(NonObjectRhs);
                    continue;
                }
            }
        };
        if !is_valid_statement_tail(&rhs[end_offset..]) { return Err(TailBoundary); }
        return Ok(value);
    }
    Err(stage)
}

// Integer wire values have always been minor units; only strings containing a
// decimal point are major units. Never round, use floats, or expand the legacy
// i32 bound. Currency tags use code() and cannot take this decimal path.
fn wallet_fee_units(v: &Value) -> Option<u64> {
    let Some((whole, frac)) = v.as_str().and_then(|s| s.split_once('.')) else {
        return u64::try_from(code(v)?).ok();
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) ||
        !(1..=2).contains(&frac.len()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole = whole.parse::<i32>().ok()?.checked_mul(100)?;
    let minor = frac.parse::<i32>().ok()?.checked_mul(if frac.len() == 1 { 10 } else { 1 })?;
    u64::try_from(whole.checked_add(minor)?).ok()
}

fn wallet_field_type(v: Option<&Value>) -> &'static str {
    match v {
        None => "missing", Some(Value::Null) => "null", Some(Value::Bool(_)) => "bool",
        Some(Value::Number(_)) => "number", Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array", Some(Value::Object(_)) => "object",
    }
}

fn parse_fee_rate_value(x: &Value) -> Option<f64> {
    x.as_f64()
        .or_else(|| x.as_str()?.trim().parse::<f64>().ok())
        .filter(|v| is_valid_fee_rate(*v))
}

fn validate_rate_field(
    v: &Value,
    primary: &str,
    alias: &str,
    missing: WalletFeeReject,
    invalid: WalletFeeReject,
) -> Result<f64, WalletFeeReject> {
    match (v.get(primary), v.get(alias)) {
        (Some(p), Some(a)) => {
            let pv = parse_fee_rate_value(p).ok_or(invalid)?;
            let av = parse_fee_rate_value(a).ok_or(invalid)?;
            if (pv - av).abs() > 1e-12 {
                return Err(invalid);
            }
            Ok(pv)
        }
        (Some(p), None) => parse_fee_rate_value(p).ok_or(invalid),
        (None, Some(a)) => parse_fee_rate_value(a).ok_or(invalid),
        (None, None) => Err(missing),
    }
}

fn validate_wallet_rates(v: &Value) -> WalletRates {
    use WalletFeeReject::*;
    // Old pages omit this flag. If present, never invent fee rules
    // from a disabled or malformed wallet even if stale rates are present.
    if let Some(flag) = v.get("wallet_fee") {
        let flag_code = code(flag);
        if flag.as_bool() != Some(true) && flag_code != Some(1) {
            return Err(if flag.as_bool() == Some(false) || flag_code == Some(0) {
                FeesDisabled
            } else {
                InvalidFeeFlag
            });
        }
    }
    let currency = checked_record_market_currency(v)?;
    if !known_currency(currency) { return Err(UnsupportedCurrency); }
    let units = |k: &str, missing, invalid| wallet_fee_units(v.get(k).ok_or(missing)?).ok_or(invalid);
    Ok((currency, model::fees::Rules {
        minimum: units("wallet_fee_minimum", MissingMinimum, InvalidMinimum)?,
        percent: validate_rate_field(v, "wallet_fee_percent", "steam_fee_percent", MissingPercent, InvalidPercent)?,
        base: units("wallet_fee_base", MissingBase, InvalidBase)?,
        game_default: validate_rate_field(
            v,
            "wallet_publisher_fee_percent_default",
            "publisher_fee_percent",
            MissingPublisherDefault,
            InvalidPublisherDefault,
        )?,
    }))
}

fn validate_wallet_rates_with_fallback_currency(v: &Value, fallback_currency: Option<i32>) -> WalletRates {
    match validate_wallet_rates(v) {
        Err(WalletFeeReject::MissingCurrency) => {
            let Some(currency) = fallback_currency.filter(|&c| known_currency(c)) else {
                return Err(WalletFeeReject::MissingCurrency);
            };
            let Some(mut obj) = v.as_object().cloned() else {
                return Err(WalletFeeReject::MissingCurrency);
            };
            obj.insert("wallet_currency".into(), Value::from(currency));
            validate_wallet_rates(&Value::Object(obj))
        }
        other => other,
    }
}

// The overview and histogram are requested in a specific currency. Ignore
// replies that explicitly contradict it, including malformed currency tags.
fn matches_request(v: &Value, currency: i32) -> bool {
    known_currency(currency) && ["currency", "currencyid", "eCurrency", "ecurrency"].iter()
        .all(|k| v.get(*k).is_none_or(|v| market_currency_tag(v) == Some(currency)))
}

pub fn parse_app_contexts(body: &str) -> Result<Vec<model::InventoryApp>, String> {
    let Some(at) = body.find("g_rgAppContextData") else {
        return Err(if body.contains("profile_private_info") || body.contains("private_profile") { "private".into() } else { "unavailable".into() });
    };
    let rest = &body[at..];
    let start = rest.find('{').ok_or("unavailable")?;
    let value = serde_json::Deserializer::from_str(&rest[start..]).into_iter::<Value>().next().ok_or("unavailable")?.map_err(|e| e.to_string())?;
    let mut apps: Vec<model::InventoryApp> = value
        .as_object()
        .map(|o| o.values().collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| {
            let app_id = num(a.get("appid")?)? as AppId;
            let mut contexts: Vec<(u64, String, u32)> = a
                .get("rgContexts")
                .and_then(|c| c.as_object())
                .map(|c| {
                    c.values()
                        .filter_map(|x| {
                            let id = num(x.get("id")?)?;
                            Some((id, str_of(x, "name"), x.get("asset_count").and_then(num).unwrap_or(0) as u32))
                        })
                        .collect()
                })
                .unwrap_or_default();
            contexts.sort_by_key(|c| c.0);
            Some(model::InventoryApp { app_id, name: str_of(a, "name"), icon: Some(str_of(a, "icon")).filter(|s| !s.is_empty()), contexts })
        })
        .collect();
    let count = |a: &model::InventoryApp| a.contexts.iter().map(|c| c.2 as u64).sum::<u64>();
    apps.sort_by(|a, b| count(b).cmp(&count(a)).then_with(|| a.name.cmp(&b.name)));
    Ok(apps)
}

fn num(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim();
    if s.is_empty()
        || s.starts_with(',')
        || s.ends_with(',')
        || s.contains(",,")
        || !s.bytes().all(|b| b.is_ascii_digit() || b == b',')
    {
        return None;
    }
    s.replace(',', "").parse().ok()
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(|n| n.as_str()).unwrap_or_default().to_string()
}

pub(crate) fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Market listing page of an item.
pub fn listing_url(app: AppId, hash_name: &str) -> String {
    format!("{COMMUNITY}/market/listings/{app}/{}", encode(hash_name))
}

fn profile_inventory_url(steam_id: SteamId) -> String {
    format!("{COMMUNITY}/profiles/{steam_id}/inventory/")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalletQuoteSource {
    Listing,
    MarketHome,
    Inventory,
}

impl WalletQuoteSource {
    fn code(self) -> &'static str {
        match self {
            Self::Listing => "listing",
            Self::MarketHome => "market_home",
            Self::Inventory => "inventory",
        }
    }
}

// Neither page/attempt type implements Debug. Only this fixed-label projection
// can enter tracing, which also writes the configured on-disk log.
#[derive(Clone, Copy)]
enum WalletHttpEvidence {
    NoResponse,
    Response { http_status: u16, login_redirect: bool },
}

impl std::fmt::Debug for WalletHttpEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoResponse => f.write_str("no_response"),
            Self::Response { http_status, login_redirect } => f.debug_struct("response")
                .field("http_status", http_status)
                .field("login_redirect", login_redirect)
                .finish(),
        }
    }
}

const WALLET_SHAPE_FIELDS: [&str; 7] = [
    "wallet_fee", "wallet_currency", "currencyid", "wallet_fee_minimum",
    "wallet_fee_base", "wallet_fee_percent", "wallet_publisher_fee_percent_default",
];

struct WalletFieldTypes([&'static str; 7]);

impl std::fmt::Debug for WalletFieldTypes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut types = f.debug_struct("field_types");
        for (key, kind) in WALLET_SHAPE_FIELDS.into_iter().zip(self.0) {
            types.field(key, &kind);
        }
        types.finish()
    }
}

// Diagnostic shadow scan only. It does not supply a wallet or participate in
// the legacy extractor. The projection contains no slices or decoded values.
const WALLET_PROBE_BODY_LIMIT: usize = 2 * 1024 * 1024;
const WALLET_PROBE_JSON_LIMIT: usize = 16 * 1024;
const WALLET_PROBE_JSON_ATTEMPTS: usize = 64;
const WALLET_PROBE_NAME: &[u8] = b"g_rgWalletInfo";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum WalletProbeShape {
    NoKnownObject,
    OnlyReferenceOrInert,
    OtherDataShape,
    ExactNameStaticObject,
    Uncertain,
}

struct WalletHtmlStructure {
    scan_complete: bool,
    limit_reached: bool,
    // NoCandidate implies zero literal candidates in the legacy scan.
    legacy_candidates: u8,
    script_tags: u32,
    marker_in_body: bool,
    marker_in_script: bool,
    shape: WalletProbeShape,
    wallet_keys_same_object: bool,
}

impl std::fmt::Debug for WalletHtmlStructure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WalletHtmlStructure")
            .field("scan_complete", &self.scan_complete)
            .field("limit_reached", &self.limit_reached)
            .field("legacy_candidates", &self.legacy_candidates)
            .field("script_tags", &self.script_tags)
            .field("marker_in_body", &self.marker_in_body)
            .field("marker_in_script", &self.marker_in_script)
            .field("shape", &self.shape)
            .field("wallet_keys_same_object", &self.wallet_keys_same_object)
            .finish()
    }
}

fn wallet_probe_contains(bytes: &[u8], marker: &[u8]) -> bool {
    bytes.windows(marker.len()).any(|part| part == marker)
}

const WALLET_PROBE_FEE_KEYS: [&str; 4] = [
    "wallet_fee_minimum", "wallet_fee_percent", "wallet_fee_base",
    "wallet_publisher_fee_percent_default",
];

fn wallet_probe_has_known_keys(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            ((object.contains_key("wallet_currency") || object.contains_key("currencyid"))
                && WALLET_PROBE_FEE_KEYS.iter().any(|key| object.contains_key(*key)))
                || object.values().any(wallet_probe_has_known_keys)
        }
        Value::Array(array) => array.iter().any(wallet_probe_has_known_keys),
        _ => false,
    }
}

fn wallet_probe_relevant(bytes: &[u8]) -> bool {
    wallet_probe_contains(bytes, WALLET_PROBE_NAME)
        || WALLET_PROBE_FEE_KEYS.iter().any(|key| wallet_probe_contains(bytes, key.as_bytes()))
}

// Budget both the page scan and the sum of speculative JSON reads. Only the
// shape of a complete static value is used, never strings encoding an object.
fn wallet_probe_json(bytes: &[u8], budget: &mut usize) -> Result<(Value, usize), bool> {
    if *budget == 0 { return Err(true); }
    *budget -= 1;
    let end = bytes.len().min(WALLET_PROBE_JSON_LIMIT);
    let mut values = serde_json::Deserializer::from_slice(&bytes[..end]).into_iter::<Value>();
    match values.next() {
        Some(Ok(value)) => Ok((value, values.byte_offset())),
        Some(Err(error)) => Err(error.is_eof() && end < bytes.len()),
        None => Err(false),
    }
}

fn wallet_probe_tag_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut quote = 0;
    for (offset, &byte) in bytes[from..].iter().enumerate() {
        if quote != 0 {
            if byte == quote { quote = 0; }
        } else if matches!(byte, b'\'' | b'"') {
            quote = byte;
        } else if byte == b'>' {
            return Some(from + offset + 1);
        }
    }
    None
}

fn wallet_probe_name_end(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'>' | b'/')
}

fn wallet_probe_raw_end(bytes: &[u8], mut from: usize, name: &[u8]) -> Option<(usize, usize)> {
    while let Some(at) = bytes[from..].iter().position(|&byte| byte == b'<') {
        let at = from + at;
        let name_at = at + 2;
        let name_end = name_at + name.len();
        if bytes.get(at + 1) == Some(&b'/')
            && bytes.get(name_at..name_end).is_some_and(|tag| tag.eq_ignore_ascii_case(name))
            && bytes.get(name_end).is_some_and(|&byte| wallet_probe_name_end(byte)) {
            return Some((at, wallet_probe_tag_end(bytes, name_end)?));
        }
        from = at + 1;
    }
    None
}

enum WalletProbeScript { Js, Json, Inert }

fn wallet_probe_script_kind(mut attrs: &[u8]) -> WalletProbeScript {
    let mut typ = None;
    loop {
        attrs = attrs.trim_ascii_start();
        if attrs.is_empty() { break; }
        let end = attrs.iter().position(|&c| c.is_ascii_whitespace() || matches!(c, b'=' | b'/'))
            .unwrap_or(attrs.len());
        if end == 0 { attrs = &attrs[1..]; continue; }
        let name = &attrs[..end];
        attrs = attrs[end..].trim_ascii_start();
        if name.eq_ignore_ascii_case(b"src") { return WalletProbeScript::Inert; }
        let mut value: &[u8] = b"";
        if attrs.first() == Some(&b'=') {
            attrs = attrs[1..].trim_ascii_start();
            if let Some(quote @ (b'\'' | b'"')) = attrs.first().copied() {
                let Some(end) = attrs[1..].iter().position(|&c| c == quote) else { return WalletProbeScript::Inert };
                value = &attrs[1..end + 1];
                attrs = &attrs[end + 2..];
            } else {
                let end = attrs.iter().position(u8::is_ascii_whitespace).unwrap_or(attrs.len());
                value = &attrs[..end];
                attrs = &attrs[end..];
            }
        }
        if typ.is_none() && name.eq_ignore_ascii_case(b"type") { typ = Some(value); }
    }
    let typ = typ.unwrap_or_default().split(|&c| c == b';').next().unwrap_or_default().trim_ascii();
    if [b"application/json".as_slice(), b"application/ld+json"].iter().any(|t| t.eq_ignore_ascii_case(typ)) {
        WalletProbeScript::Json
    } else if typ.is_empty() || [
        b"module".as_slice(), b"text/javascript", b"application/javascript",
        b"text/ecmascript", b"application/ecmascript",
    ].iter().any(|t| t.eq_ignore_ascii_case(typ)) {
        WalletProbeScript::Js
    } else {
        WalletProbeScript::Inert
    }
}

fn wallet_probe_js_string(bytes: &[u8], mut i: usize) -> Option<usize> {
    let quote = bytes[i];
    i += 1;
    while i < bytes.len() {
        if bytes[i] == quote { return Some(i + 1); }
        // Interpolated templates need a full JS lexer; no positive or negative
        // object conclusion is made for this ambiguous script.
        if quote == b'\x60' && bytes[i..].starts_with(b"\x24{") { return None; }
        i += if bytes[i] == b'\\' { 2 } else { 1 };
    }
    None
}

fn wallet_probe_identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

impl WalletHtmlStructure {
    fn record_object(&mut self, value: &Value, exact_name: bool) {
        let keys = wallet_probe_has_known_keys(value);
        self.wallet_keys_same_object |= keys;
        if exact_name {
            self.shape = self.shape.max(WalletProbeShape::ExactNameStaticObject);
        } else if keys {
            self.shape = self.shape.max(WalletProbeShape::OtherDataShape);
        }
    }

    fn scan_json(&mut self, bytes: &[u8], budget: &mut usize) {
        let bytes = bytes.trim_ascii_start();
        match wallet_probe_json(bytes, budget) {
            Ok((value, end)) if bytes[end..].trim_ascii().is_empty() => self.record_object(&value, false),
            Err(limited) => { self.limit_reached |= limited; self.scan_complete = false; }
            _ => self.scan_complete = false,
        }
    }

    fn scan_js(&mut self, bytes: &[u8], budget: &mut usize) {
        let (mut i, mut statement, mut declaration, mut named) = (0, true, false, 0);
        while i < bytes.len() {
            let byte = bytes[i];
            if byte.is_ascii_whitespace() { i += 1; continue; }
            if bytes[i..].starts_with(b"//") {
                i += bytes[i..].iter().position(|&b| matches!(b, b'\r' | b'\n')).unwrap_or(bytes.len() - i);
                continue;
            }
            if bytes[i..].starts_with(b"/*") {
                let Some(end) = bytes[i + 2..].windows(2).position(|word| word == b"*/") else { break };
                i += 4 + end;
                continue;
            }
            if matches!(byte, b'\'' | b'"' | b'\x60') {
                let Some(end) = wallet_probe_js_string(bytes, i) else { break };
                i = end;
            } else if byte == b'/' || bytes[i..].starts_with(b"<!--") || bytes[i..].starts_with(b"-->") {
                // Regex/division and legacy script escapes are ambiguous here.
                break;
            } else if wallet_probe_identifier(byte) {
                let start = i;
                i += 1;
                while i < bytes.len() && wallet_probe_identifier(bytes[i]) { i += 1; }
                let word = &bytes[start..i];
                named = u8::from((statement || declaration) && word == WALLET_PROBE_NAME);
                declaration = statement && matches!(word, b"var" | b"let" | b"const");
                statement = false;
                continue;
            } else if byte == b'=' && named == 1 {
                named = 2;
                i += 1;
                continue;
            } else if byte == b'{' && (named == 2
                || matches!(bytes[i + 1..].trim_ascii_start().first(), Some(b'"'))) {
                match wallet_probe_json(&bytes[i..], budget) {
                    Ok((value, end)) => {
                        let tail = bytes[i + end..].trim_ascii_start();
                        let exact = named == 2 && (tail.is_empty() || matches!(tail[0], b';' | b'}'));
                        if named == 2 && !exact { self.scan_complete = false; }
                        self.record_object(&value, exact);
                        i += end;
                    }
                    Err(limited) => {
                        self.limit_reached |= limited;
                        if named == 2 || limited { self.scan_complete = false; }
                        if limited { return; }
                        i += 1;
                    }
                }
            } else {
                i += 1;
            }
            named = 0;
            declaration = false;
            statement = matches!(byte, b';' | b'{' | b'}');
        }
        if i < bytes.len() { self.scan_complete = false; }
    }

    fn scan_html(&mut self, bytes: &[u8], budget: &mut usize) -> Option<()> {
        let (mut from, mut template_depth) = (0, 0usize);
        while let Some(at) = bytes[from..].iter().position(|&byte| byte == b'<') {
            let at = from + at;
            let rest = &bytes[at..];
            if rest.starts_with(b"<!--") {
                from = at + 4 + rest[4..].windows(3).position(|word| word == b"-->")? + 3;
                continue;
            }
            if rest.starts_with(b"<![CDATA[") {
                from = at + 9 + rest[9..].windows(3).position(|word| word == b"]]>")? + 3;
                continue;
            }
            let closing = rest.starts_with(b"</");
            let name_at = at + if closing { 2 } else { 1 };
            let Some(&first) = bytes.get(name_at) else { return None };
            if first == b'!' || first == b'?' {
                from = wallet_probe_tag_end(bytes, name_at + 1)?;
                continue;
            }
            if !first.is_ascii_alphabetic() { from = at + 1; continue; }
            let name_end = name_at + bytes[name_at..].iter().position(|&byte| wallet_probe_name_end(byte))?;
            let name = &bytes[name_at..name_end];
            let end = wallet_probe_tag_end(bytes, name_end)?;
            from = end;
            if name.eq_ignore_ascii_case(b"template") {
                template_depth = if closing { template_depth.saturating_sub(1) } else { template_depth + 1 };
            }
            if closing { continue; }
            if name.eq_ignore_ascii_case(b"plaintext") { return Some(()); }
            let script = name.eq_ignore_ascii_case(b"script");
            if !script && ![
                b"title".as_slice(), b"textarea", b"style", b"xmp", b"iframe", b"noembed", b"noframes", b"noscript",
            ].iter().any(|tag| tag.eq_ignore_ascii_case(name)) { continue; }
            if script { self.script_tags += 1; }
            let (close, after) = wallet_probe_raw_end(bytes, end, name)?;
            from = after;
            if !script || template_depth != 0 { continue; }
            let payload = &bytes[end..close];
            // An HTML script escape can change which end tag the browser sees.
            // Do not classify later bytes as ordinary markup across this boundary.
            if wallet_probe_contains(payload, b"<!--") { return None; }
            self.marker_in_script |= wallet_probe_contains(payload, WALLET_PROBE_NAME);
            if wallet_probe_relevant(payload) {
                let attrs = &bytes[name_end..end - 1];
                match wallet_probe_script_kind(attrs) {
                    WalletProbeScript::Js => self.scan_js(payload, budget),
                    WalletProbeScript::Json => self.scan_json(payload, budget),
                    WalletProbeScript::Inert => {}
                }
            }
        }
        (template_depth == 0).then_some(())
    }
}

fn wallet_html_structure(body: &str) -> WalletHtmlStructure {
    let bytes = &body.as_bytes()[..body.len().min(WALLET_PROBE_BODY_LIMIT)];
    let limit_reached = bytes.len() < body.len();
    let mut result = WalletHtmlStructure {
        scan_complete: !limit_reached, limit_reached, legacy_candidates: 0, script_tags: 0,
        marker_in_body: wallet_probe_contains(bytes, WALLET_PROBE_NAME), marker_in_script: false,
        shape: WalletProbeShape::NoKnownObject, wallet_keys_same_object: false,
    };
    let mut budget = WALLET_PROBE_JSON_ATTEMPTS;
    if bytes.trim_ascii_start().starts_with(b"<") {
        if result.scan_html(bytes, &mut budget).is_none() { result.scan_complete = false; }
    } else if wallet_probe_relevant(bytes) {
        if matches!(bytes.trim_ascii_start().first(), Some(b'{' | b'[')) {
            result.scan_json(bytes, &mut budget);
        } else {
            result.scan_complete = false;
        }
    }
    if !result.scan_complete {
        result.shape = WalletProbeShape::Uncertain;
    } else if result.shape == WalletProbeShape::NoKnownObject && result.marker_in_body {
        result.shape = WalletProbeShape::OnlyReferenceOrInert;
    }
    result
}

#[derive(Default)]
struct WalletPageEvidence {
    http: [Option<WalletHttpEvidence>; 2],
    extraction: Option<WalletExtractStage>,
    html_structure: Option<WalletHtmlStructure>,
    types: Option<WalletFieldTypes>,
    validation_code: Option<&'static str>,
}

impl std::fmt::Debug for WalletPageEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut page = f.debug_struct("page");
        page.field("requests", &self.http);
        if let Some(stage) = self.extraction {
            page.field("extraction_stage", &stage.code());
        }
        if let Some(structure) = &self.html_structure {
            page.field("html_structure", structure);
        }
        if let Some(types) = &self.types {
            page.field("types", types);
        }
        if let Some(code) = self.validation_code {
            page.field("validation_code", &code);
        }
        page.finish()
    }
}

struct WalletQuotePage {
    attempt: u64,
    evidence: WalletPageEvidence,
}

fn is_profile_inventory_path(path: &str) -> bool {
    path.strip_prefix("/profiles/")
        .and_then(|rest| rest.strip_suffix("/inventory/"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn is_vanity_inventory_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/id/") else { return false };
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let Some(vanity) = rest.strip_suffix("/inventory") else { return false };
    !vanity.is_empty()
        && !vanity.contains('/')
        && !vanity.eq_ignore_ascii_case("login")
        && check_segment(vanity).is_ok()
}

fn listing_paths_match(requested: &str, received: &str) -> bool {
    if received == requested {
        return true;
    }
    let Some(req_rest) = requested.strip_prefix("/market/listings/") else {
        return false;
    };
    let Some(rec_rest) = received.strip_prefix("/market/listings/") else {
        return false;
    };
    let rec_rest = rec_rest.strip_suffix('/').unwrap_or(rec_rest);
    let (Some((req_app, req_item)), Some((rec_app, rec_item))) =
        (req_rest.split_once('/'), rec_rest.split_once('/'))
    else {
        return false;
    };
    if req_app != rec_app || req_item.contains('/') || rec_item.contains('/') {
        return false;
    }
    if check_segment(rec_item).is_err() {
        return false;
    }
    matches!(
        (decode_percent_segment(req_item), decode_percent_segment(rec_item)),
        (Ok(a), Ok(b)) if a == b
    )
}

impl WalletQuotePage {
    fn new(attempt: u64) -> Self {
        Self { attempt, evidence: WalletPageEvidence::default() }
    }

    // A successful Community response alone does not prove it came from the
    // requested listing, home, or authenticated inventory page. Keep this check
    // quote-local, before either wallet or listing-book extraction from the body.
    fn require_expected_endpoint(&mut self, requested: &str, received: &reqwest::Url) -> Result<(), String> {
        let path_matches = requested.strip_prefix(COMMUNITY).is_some_and(|path| {
            received.path() == path
                || listing_paths_match(path, received.path())
                || (path == "/market/" && received.path() == "/market")
                || (is_profile_inventory_path(path)
                    && (received.path() == path.trim_end_matches('/')
                        || is_vanity_inventory_path(received.path())))
        });
        if received.scheme() == "https" && received.host_str() == Some("steamcommunity.com")
            && received.port().is_none() && received.username().is_empty() && received.password().is_none()
            && received.query().is_none() && received.fragment().is_none() && path_matches
        {
            return Ok(());
        }
        // Report the class, never a URL, account identifier, or item name.
        self.evidence.validation_code = Some("quote.page_endpoint_mismatch");
        Err("Steam market quote response used a different endpoint".into())
    }

    fn read_rates(&mut self, body: &str) -> Option<WalletRates> {
        self.read_rates_with_fallback(body, None)
    }

    fn read_rates_with_fallback(&mut self, body: &str, fallback_currency: Option<i32>) -> Option<WalletRates> {
        // One outcome per document, never a record per candidate.
        self.evidence.html_structure = None;
        let wallet = match wallet_assignment(body) {
            Ok(wallet) => wallet,
            Err(stage) => {
                self.evidence.extraction = Some(stage);
                self.evidence.html_structure = (stage == WalletExtractStage::NoCandidate)
                    .then(|| wallet_html_structure(body));
                return None;
            }
        };
        let rates = validate_wallet_rates_with_fallback_currency(&wallet, fallback_currency);
        self.evidence.extraction = Some(WalletExtractStage::Extracted);
        self.evidence.types = Some(WalletFieldTypes(WALLET_SHAPE_FIELDS.map(|key| wallet_field_type(wallet.get(key)))));
        self.evidence.validation_code = Some(rates.as_ref().map_or_else(|reject| reject.code(), |_| "wallet.validated"));
        Some(rates)
    }

    fn verified_absence(&self) -> bool {
        self.evidence.extraction == Some(WalletExtractStage::NoCandidate)
            && self.evidence.html_structure.as_ref().is_some_and(|scan| {
                scan.scan_complete
                    && !scan.limit_reached
                    && scan.legacy_candidates == 0
                    && matches!(scan.shape, WalletProbeShape::NoKnownObject | WalletProbeShape::OnlyReferenceOrInert)
            })
    }

    fn observed_for(&self, attempt: u64) -> Option<&WalletPageEvidence> {
        (self.attempt == attempt && self.evidence.http[0].is_some()).then_some(&self.evidence)
    }
}

struct WalletQuoteTrace {
    attempt: u64,
    authenticated: bool,
    listing: WalletQuotePage,
    market_home: WalletQuotePage,
    inventory: WalletQuotePage,
}

impl WalletQuoteTrace {
    fn new(authenticated: bool) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
        Self {
            attempt, authenticated,
            listing: WalletQuotePage::new(attempt),
            market_home: WalletQuotePage::new(attempt),
            inventory: WalletQuotePage::new(attempt),
        }
    }

    // Called only after a successful, endpoint-checked listing response.
    // None permits Market Home; an unrecognized or incomplete scan is not
    // evidence of absence and must not be replaced by another page's wallet.
    #[cfg(test)]
    fn listing_rates(&mut self, body: &str) -> Option<WalletRates> {
        self.listing_rates_with_fallback(body, None)
    }

    fn listing_rates_with_fallback(&mut self, body: &str, fallback_currency: Option<i32>) -> Option<WalletRates> {
        if !self.authenticated {
            return Some(Err(WalletFeeReject::Unauthenticated));
        }
        self.listing.read_rates_with_fallback(body, fallback_currency).or_else(|| {
            (!self.listing.verified_absence()).then_some(Err(WalletFeeReject::WalletAssignmentUnavailable))
        })
    }

    // Called only after a successful, endpoint-checked Market Home response.
    // None permits the same authenticated user's own Community inventory page;
    // an extracted wallet (valid or rejected) or incomplete/ambiguous scan is
    // authoritative and must not be replaced by another page's wallet.
    fn market_home_rates(&mut self, body: &str) -> Option<WalletRates> {
        if !self.authenticated {
            return Some(Err(WalletFeeReject::Unauthenticated));
        }
        self.market_home.read_rates(body).or_else(|| {
            (!self.market_home.verified_absence()).then_some(Err(WalletFeeReject::WalletAssignmentUnavailable))
        })
    }

    fn finish(self, source: WalletQuoteSource, rates: WalletRates, currency: i32) -> Option<model::fees::Rules> {
        let currency_match = rates.as_ref().ok().map(|(wallet_currency, _)| *wallet_currency == currency);
        let rules = quote_wallet_rules(rates, currency, self.authenticated);
        let (message, reason_code) = match &rules {
            Ok(_) => ("market parsed fee rules", "quote.accepted"),
            Err(reject) => ("market fee rules rejected", reject.code()),
        };
        // Bracket this attempt's ordered evidence in one event. Never include its
        // ordinal, even in trace/debug prefixes. Unvisited stages are absent.
        tracing::debug!(authenticated = self.authenticated, source = source.code(),
            listing = ?self.listing.observed_for(self.attempt),
            market_home = ?self.market_home.observed_for(self.attempt),
            inventory = ?self.inventory.observed_for(self.attempt),
            currency_match, reason_code, "{message}");
        rules.ok()
    }
}

/// What an item's market page tells us: order book, price history, fee rules.
struct Page {
    name_id: Option<u64>,
    rules: WalletRates,
    rules_from: WalletQuoteSource,
    book: Option<Value>,
    history: Option<Value>,
}

trait QuotePageFetcher {
    async fn fetch(&mut self, source: WalletQuoteSource, page: &mut WalletQuotePage) -> Result<String, String>;
}

struct CommunityQuoteFetcher<'a> {
    http: &'a reqwest::Client,
    me: SteamId,
}

impl QuotePageFetcher for CommunityQuoteFetcher<'_> {
    async fn fetch(&mut self, source: WalletQuoteSource, page: &mut WalletQuotePage) -> Result<String, String> {
        let url = match source {
            WalletQuoteSource::MarketHome => format!("{COMMUNITY}/market/"),
            WalletQuoteSource::Inventory => profile_inventory_url(self.me),
            WalletQuoteSource::Listing => unreachable!("listing page already fetched"),
        };
        community_page(self.http, &url, true, Some(page)).await
    }
}

fn embedded_object_currency(v: &Value) -> Option<i32> {
    let mut agreed = None;
    for key in ["eCurrency", "ecurrency", "currencyid", "currency"] {
        if let Some(raw) = v.get(key) {
            let current = market_currency_tag(raw)?;
            if !known_currency(current) || agreed.is_some_and(|c| c != current) {
                return None;
            }
            agreed = Some(current);
        }
    }
    agreed
}

fn extract_listing_page_currency(book: Option<&Value>, history: Option<&Value>) -> Option<i32> {
    match (book.and_then(embedded_object_currency), history.and_then(embedded_object_currency)) {
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(_), Some(_)) => None,
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

fn extract_listing_embedded(body: &str) -> (Option<Value>, Option<Value>) {
    let book = embedded(body, r#"{\"amtMaxBuyOrder\""#);
    let history = embedded(body, r#"{\"ecurrency\":"#)
        .or_else(|| embedded(body, r#"{\"eCurrency\":"#))
        .filter(|v| v.get("prices").is_some());
    (book, history)
}

async fn resolve_quote_wallet_with_currency<F: QuotePageFetcher>(
    quote: &mut WalletQuoteTrace,
    listing_body: &str,
    me: Option<SteamId>,
    listing_fallback_currency: Option<i32>,
    fetcher: &mut F,
) -> (WalletQuoteSource, WalletRates) {
    use WalletQuoteSource::*;
    if let Some(rates) = quote.listing_rates_with_fallback(listing_body, listing_fallback_currency) {
        // A wallet or ambiguous listing is authoritative even on rejection.
        return (Listing, rates);
    }
    // Only the authenticated wallet can supply fee rules; never synthesize them.
    match fetcher.fetch(MarketHome, &mut quote.market_home).await {
        Ok(home_body) => {
            if let Some(rates) = quote.market_home_rates(&home_body) {
                (MarketHome, rates)
            } else if me.is_some_and(|id| id != 0) {
                // Steam's React SSR market pages (/market/listings/* and /market/) omit
                // g_rgWalletInfo completely. Only after BOTH pages prove verified benign
                // absence, read the same authenticated user's own Community inventory
                // page with the exact same Web session.
                let rates = match fetcher.fetch(Inventory, &mut quote.inventory).await {
                    Ok(inv_body) => quote
                        .inventory
                        .read_rates_with_fallback(&inv_body, listing_fallback_currency)
                        .unwrap_or(Err(WalletFeeReject::WalletAssignmentUnavailable)),
                    Err(_) => Err(WalletFeeReject::InventoryUnavailable),
                };
                (Inventory, rates)
            } else {
                (MarketHome, Err(WalletFeeReject::Unauthenticated))
            }
        }
        Err(_) => (MarketHome, Err(WalletFeeReject::MarketHomeUnavailable)),
    }
}

#[cfg(test)]
async fn resolve_quote_wallet<F: QuotePageFetcher>(
    quote: &mut WalletQuoteTrace,
    listing_body: &str,
    me: Option<SteamId>,
    fetcher: &mut F,
) -> (WalletQuoteSource, WalletRates) {
    let (book, history) = extract_listing_embedded(listing_body);
    let listing_currency = extract_listing_page_currency(book.as_ref(), history.as_ref());
    resolve_quote_wallet_with_currency(quote, listing_body, me, listing_currency, fetcher).await
}

async fn listing_page(
    http: &reqwest::Client,
    app: AppId,
    hash_name: &str,
    me: Option<SteamId>,
    quote: &mut WalletQuoteTrace,
) -> Page {
    use WalletQuoteSource::*;
    let Ok(body) = community_page(http, &listing_url(app, hash_name), true, Some(&mut quote.listing)).await else {
        return Page { name_id: None, rules: Err(WalletFeeReject::ListingPageUnavailable), rules_from: Listing, book: None, history: None };
    };
    let (book, history) = extract_listing_embedded(&body);
    let listing_currency = extract_listing_page_currency(book.as_ref(), history.as_ref());
    let mut fetcher = CommunityQuoteFetcher { http, me: me.unwrap_or(0) };
    let (rules_from, rules) = resolve_quote_wallet_with_currency(quote, &body, me, listing_currency, &mut fetcher).await;
    Page {
        // Older market pages load the order book with a separate request.
        name_id: body.find("Market_LoadOrderSpread(").and_then(|at| {
            let rest = &body[at + "Market_LoadOrderSpread(".len()..];
            rest.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
        }),
        rules,
        rules_from,
        book,
        history,
    }
}

fn quote_wallet_rules(rules: WalletRates, currency: i32, authenticated: bool) -> Result<model::fees::Rules, WalletFeeReject> {
    let (wallet_currency, rules) = rules?;
    let currency_match = wallet_currency == currency;
    if !authenticated { return Err(WalletFeeReject::Unauthenticated); }
    if !currency_match { return Err(WalletFeeReject::QuoteCurrencyMismatch); }
    Ok(rules)
}

/// Parse the JSON object starting at `marker` inside a JS string literal.
fn embedded(body: &str, marker: &str) -> Option<Value> {
    let at = body.find(marker)?;
    let mut text = String::new();
    let mut chars = body[at..].chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                'n' => text.push('\n'),
                'r' => text.push('\r'),
                't' => text.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() != 4 {
                        return None;
                    }
                    text.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?).unwrap_or('?'));
                }
                other => text.push(other),
            }
        } else if c == '"' {
            break; // end of the JS string
        } else {
            text.push(c);
        }
    }
    serde_json::Deserializer::from_str(&text).into_iter::<Value>().next()?.ok()
}

// Read-only market row quantities use integer values or correctly grouped
// comma thousands. A malformed "1,2" must not silently become twelve.
fn market_row_quantity(v: &Value) -> Option<u64> {
    if let Some(s) = v.as_str() {
        let s = s.trim();
        if s.contains(',') {
            let mut groups = s.split(',');
            let first = groups.next()?;
            if !(1..=3).contains(&first.len()) || !groups.all(|g| g.len() == 3) {
                return None;
            }
        }
    }
    num(v)
}

/// [price, count, price, count, ...] -> pairs, best first as Steam sends them.
/// Pair before validating: removing a single malformed scalar must never
/// shift a quantity into the next price column (or vice versa).
fn ladder(v: Option<&Value>) -> Vec<(u64, u64)> {
    let Some(values) = v.and_then(Value::as_array) else { return Vec::new() };
    values.chunks_exact(2).filter_map(|pair| {
        let price = market_row_quantity(&pair[0])?;
        let quantity = market_row_quantity(&pair[1])?;
        (price > 0 && quantity > 0).then_some((price, quantity))
    }).collect()
}

// The ordered listing/home/inventory lookup already validated fees against this
// quote's currency. Failure to load the optional order book must not discard a
// real price overview and those fees (nor invent an order-book price).
fn optional_histogram<T, E>(quote: &model::MarketPrice, result: Result<T, E>) -> Result<Option<T>, E> {
    match result {
        Ok(response) => Ok(Some(response)),
        Err(_) if known_currency(quote.currency) && quote.fee_rules.is_some()
            && quote.lowest.as_deref().is_some_and(|price| !price.trim().is_empty()) => Ok(None),
        Err(error) => Err(error),
    }
}

fn apply_price_overview(out: &mut model::MarketPrice, v: &Value, currency: i32) {
    if !is_json_success(v.get("success")) {
        return;
    }
    if !matches_request(v, currency) {
        tracing::warn!(
            expected_currency = currency,
            reason = "overview_currency_mismatch",
            "market price overview ignored"
        );
        return;
    }
    // Preserve valid localized server text, but no quote is not a free
    // listing. A malformed or contradictory currency marker is not a price.
    let display_price = |key| {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| parse_market_money(s, currency).is_some_and(|amount| amount > 0))
            .map(String::from)
    };
    out.lowest = display_price("lowest_price");
    out.median = display_price("median_price");
    out.volume = v.get("volume").and_then(market_row_quantity);
}

fn quote_country(country: &str, currency: i32) -> String {
    let trimmed = country.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        trimmed.to_ascii_uppercase()
    } else {
        let fallback = normalized_market_currency(currency)
            .and_then(model::currency_country)
            .unwrap_or("US")
            .to_ascii_uppercase();
        if !trimmed.is_empty() {
            tracing::debug!(
                currency,
                fallback = %fallback,
                reason = "invalid_country_code",
                "market quote country fell back to wallet currency region"
            );
        }
        fallback
    }
}

fn has_market_activity(out: &model::MarketPrice) -> bool {
    out.lowest.is_some()
        || out.lowest_sell.is_some()
        || out.highest_buy.is_some()
        || out.volume.is_some()
}

pub async fn price(web: Option<&Web>, app: AppId, hash_name: &str, currency: i32, country: &str, full: bool) -> Result<model::MarketPrice, String> {
    if !known_currency(currency) {
        tracing::warn!(currency, full, reason = "unknown_currency", "market price request rejected");
        return Err("Wallet currency unavailable.".into());
    }
    let fallback = market_public_http();
    let http = web.map(|w| &w.http).unwrap_or(&fallback);
    let mut out = model::MarketPrice { currency, ..Default::default() };
    let overview_url = format!("{COMMUNITY}/market/priceoverview/");
    let overview_query = [
        ("appid", app.to_string()),
        ("currency", currency.to_string()),
        ("market_hash_name", hash_name.to_string()),
    ];
    let mut retry_overview = true;
    let r = loop {
        match http.get(&overview_url).query(&overview_query).send().await {
            Ok(resp) if retry_overview && transient_http_status(resp.status()) => {
                retry_overview = false;
            }
            Ok(resp) => break resp,
            Err(e) if retry_overview && transient_page_error(&e) => {
                retry_overview = false;
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if r.status().as_u16() == 429 {
        tracing::warn!(app_id = app, currency, status = 429, "market price overview rate limited");
        return Err("Steam is limiting price requests. Try again in a minute.".into());
    }
    let v: Value = r.json().await.unwrap_or(Value::Null);
    apply_price_overview(&mut out, &v, currency);
    if !full {
        return Ok(out);
    }
    let me = web.map(|w| w.me).filter(|&id| id != 0);
    let authenticated = me.is_some();
    let mut quote = WalletQuoteTrace::new(authenticated);
    let page = listing_page(http, app, hash_name, me, &mut quote).await;
    out.fee_rules = quote.finish(page.rules_from, page.rules, currency);
    if let Some(book) = &page.book {
        // The embedded page was fetched without a currency parameter.
        if embedded_object_currency(book) == Some(currency) && matches_request(book, currency) {
            out.highest_buy = book.get("amtMaxBuyOrder").and_then(num).filter(|&v| v > 0);
            out.lowest_sell = book.get("amtMinSellOrder").and_then(num).filter(|&v| v > 0);
            out.buy_count = book.get("cBuyOrders").and_then(market_row_quantity);
            out.sell_count = book.get("cSellOrders").and_then(market_row_quantity);
            out.buy_ladder = ladder(book.get("rgCompactBuyOrders")).into_iter().take(8).collect();
            out.sell_ladder = ladder(book.get("rgCompactSellOrders")).into_iter().take(8).collect();
        } else {
            tracing::debug!(
                expected_currency = currency,
                source = "embedded_book",
                reason = "currency_mismatch",
                "market embedded order book skipped"
            );
        }
    }
    if let Some(h) = &page.history {
        if embedded_object_currency(h) == Some(currency) && matches_request(h, currency) {
            out.history = h
                .get("prices")
                .and_then(|p| p.as_array())
                .map(|p| {
                    p.iter()
                        .filter_map(|x| {
                            let time = num(x.get("time")?)?;
                            let median = x.get("price_median")?.as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
                            let purchases = x.get("purchases").and_then(num).unwrap_or(0) as u32;
                            Some((time, median, purchases))
                        })
                        .collect()
                })
                .unwrap_or_default();
        } else {
            tracing::debug!(
                expected_currency = currency,
                source = "embedded_history",
                reason = "currency_mismatch",
                "market embedded price history skipped"
            );
        }
    }
    if out.lowest_sell.is_none() {
        if let Some(id) = page.name_id {
            let response = http
                .get(format!("{COMMUNITY}/market/itemordershistogram"))
                .query(&[
                    ("country", quote_country(country, currency)),
                    ("language", "english".into()),
                    ("currency", currency.to_string()),
                    ("item_nameid", id.to_string()),
                    ("two_factor", "0".into()),
                ])
                .send()
                .await;
            let h: Value = match optional_histogram(&out, response).map_err(|e| e.to_string())? {
                Some(response) => response.json().await.unwrap_or(Value::Null),
                None => {
                    tracing::debug!("market histogram unavailable; preserving verified quote");
                    Value::Null
                }
            };
            if matches_request(&h, currency) {
                out.highest_buy = h.get("highest_buy_order").and_then(num).filter(|&v| v > 0);
                out.lowest_sell = h.get("lowest_sell_order").and_then(num).filter(|&v| v > 0);
                out.buy_count = h.get("buy_order_count").and_then(market_row_quantity);
                out.sell_count = h.get("sell_order_count").and_then(market_row_quantity);
            } else if !h.is_null() {
                tracing::debug!(
                    expected_currency = currency,
                    source = "histogram",
                    reason = "currency_mismatch",
                    "market histogram ignored"
                );
            }
        }
    }
    if !has_market_activity(&out) {
        tracing::debug!(
            app_id = app,
            currency,
            has_fee_rules = out.fee_rules.is_some(),
            "market quote has no active listings or buy orders"
        );
        return Err("Nobody is selling this item right now".into());
    }
    Ok(out)
}

/// List an item. Returns whether Steam wants a mobile/email confirmation.
/// Send a trade offer: `give` from your inventory, `take` from theirs.
/// `token` is the partner's trade URL token (needed when you aren't friends).
pub async fn send_trade_offer(web: &Web, partner: SteamId, token: Option<&str>, message: &str, give: &[model::TradeAsset], take: &[model::TradeAsset]) -> Result<model::TradeOfferSent, String> {
    let account = partner & 0xFFFF_FFFF;
    let assets = |list: &[model::TradeAsset]| -> Vec<Value> {
        list.iter()
            .map(|a| serde_json::json!({ "appid": a.app_id, "contextid": a.context_id.to_string(), "amount": a.amount.max(1), "assetid": a.asset_id.to_string() }))
            .collect()
    };
    let offer = serde_json::json!({
        "newversion": true,
        "version": give.len() + take.len() + 1,
        "me": { "assets": assets(give), "currency": [], "ready": false },
        "them": { "assets": assets(take), "currency": [], "ready": false },
    });
    let params = match token {
        Some(t) => serde_json::json!({ "trade_offer_access_token": t }),
        None => serde_json::json!({}),
    };
    let referer = match token {
        Some(t) => format!("{COMMUNITY}/tradeoffer/new/?partner={account}&token={}", encode(t)),
        None => format!("{COMMUNITY}/tradeoffer/new/?partner={account}"),
    };
    let resp = web
        .http
        .post(format!("{COMMUNITY}/tradeoffer/new/send"))
        .header("Referer", referer)
        .form(&[
            ("sessionid", web.session_id.clone()),
            ("serverid", "1".to_string()),
            ("partner", partner.to_string()),
            ("tradeoffermessage", message.to_string()),
            ("json_tradeoffer", offer.to_string()),
            ("captcha", String::new()),
            ("trade_offer_create_params", params.to_string()),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    trade_result(&v)
}

/// Steam's answer to a trade offer: its id, or `strError`.
fn trade_result(v: &Value) -> Result<model::TradeOfferSent, String> {
    match v.get("tradeofferid").and_then(num) {
        Some(id) if id > 0 => Ok(model::TradeOfferSent {
            id,
            needs_confirmation: v.get("needs_mobile_confirmation").and_then(|b| b.as_bool()).unwrap_or(false) || v.get("needs_email_confirmation").and_then(|b| b.as_bool()).unwrap_or(false),
        }),
        _ => Err(Some(str_of(v, "strError")).filter(|m| !m.is_empty()).unwrap_or_else(|| "Steam didn't accept the trade offer".into())),
    }
}

pub async fn sell(web: &Web, app: AppId, context: u64, asset: u64, amount: u64, receive: u64) -> Result<bool, String> {
    if web.me == 0 || web.session_id.is_empty() {
        tracing::warn!(app_id = app, reason = "unauthenticated", "market sell rejected");
        return Err("Steam web sign-in required".into());
    }
    if app == 0 || context == 0 || asset == 0 {
        tracing::warn!(app_id = app, reason = "invalid_item_id", "market sell rejected");
        return Err("Invalid listing item".into());
    }
    if amount == 0 {
        tracing::warn!(app_id = app, reason = "invalid_amount", "market sell rejected");
        return Err("Invalid listing amount".into());
    }
    if receive == 0 || receive > i32::MAX as u64 {
        tracing::warn!(app_id = app, reason = "invalid_price", "market sell rejected");
        return Err("Invalid listing price".into());
    }
    let v: Value = web
        .http
        .post(format!("{COMMUNITY}/market/sellitem/"))
        .header("Referer", format!("{COMMUNITY}/profiles/{}/inventory/", web.me))
        .form(&[
            ("sessionid", web.session_id.clone()),
            ("appid", app.to_string()),
            ("contextid", context.to_string()),
            ("assetid", asset.to_string()),
            ("amount", amount.to_string()),
            ("price", receive.to_string()),
        ])
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if v.get("success").and_then(|s| s.as_bool()) == Some(true) {
        Ok(v.get("requires_confirmation").and_then(num).unwrap_or(0) == 1 || v.get("needs_mobile_confirmation").and_then(|b| b.as_bool()).unwrap_or(false))
    } else {
        Err(Some(str_of(&v, "message")).filter(|m| !m.is_empty()).unwrap_or_else(|| "Steam didn't accept the listing".into()))
    }
}

pub async fn cancel_listing(web: &Web, listing: u64) -> Result<(), String> {
    let r = web
        .http
        .post(format!("{COMMUNITY}/market/removelisting/{listing}"))
        .header("Referer", format!("{COMMUNITY}/market/"))
        .form(&[("sessionid", web.session_id.clone())])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if r.status().is_success() { Ok(()) } else { Err(format!("Steam answered {}", r.status())) }
}

pub async fn cancel_buy_order(web: &Web, order: u64) -> Result<(), String> {
    let v: Value = web
        .http
        .post(format!("{COMMUNITY}/market/cancelbuyorder/"))
        .header("Referer", format!("{COMMUNITY}/market/"))
        .form(&[("sessionid", web.session_id.clone()), ("buy_orderid", order.to_string())])
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    if num(v.get("success").unwrap_or(&Value::Null)) == Some(1) { Ok(()) } else { Err("Steam didn't cancel the order".into()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MyListingsError {
    Auth(String),
    RateLimited(String),
    Other(String),
}

impl MyListingsError {
    pub fn into_message(self) -> String {
        match self {
            Self::Auth(m) | Self::RateLimited(m) | Self::Other(m) => m,
        }
    }
}

fn is_json_success(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(true)) => true,
        Some(other) => num(other) == Some(1),
        None => false,
    }
}

fn value_entries<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    match v.get(key) {
        Some(Value::Array(arr)) => arr.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    }
}

struct MyListingsPage {
    active: Vec<model::MyListing>,
    extra: Vec<model::MyListing>,
    buy_orders: Vec<model::BuyOrder>,
    total: u64,
}

fn parse_my_listings_page(v: &Value, include_extra: bool) -> Result<MyListingsPage, MyListingsError> {
    if !is_json_success(v.get("success")) {
        let msg = Some(str_of(v, "message"))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "Steam didn't return your listings".into());
        return Err(MyListingsError::Other(msg));
    }
    let page = |key: &str, status: model::ListingStatus| -> Vec<model::MyListing> {
        value_entries(v, key).into_iter().filter_map(|x| listing(x, status)).collect()
    };
    let active = page("listings", model::ListingStatus::Active);
    let mut extra = Vec::new();
    let mut buy_orders = Vec::new();
    if include_extra {
        extra.extend(page("listings_to_confirm", model::ListingStatus::NeedsConfirmation));
        extra.extend(page("listings_on_hold", model::ListingStatus::OnHold));
        buy_orders = value_entries(v, "buy_orders").into_iter().filter_map(buy_order).collect();
    }
    let total = v
        .get("total_count")
        .or_else(|| v.get("num_active_listings"))
        .and_then(num)
        .unwrap_or(active.len() as u64);
    Ok(MyListingsPage { active, extra, buy_orders, total })
}

const MARKET_PAGE_SIZE: u64 = 100;
const MARKET_MAX_OFFSET: u64 = 2000;

struct SsrPage<T> {
    items: Vec<T>,
    raw_count: u64,
    total: u64,
}

fn query_my_listings_params(start: u64, count: u64, category: &str) -> Value {
    serde_json::json!([start, count, { "category": category, "bGetAllData": true }])
}

fn query_my_buy_orders_params(start: u64, count: u64) -> Value {
    serde_json::json!([start, count, true])
}

fn query_my_history_params(start: u64, count: u64) -> Value {
    // Strictly 2 params — Steam returns HTTP 400 if a 3rd param is passed.
    serde_json::json!([start, count])
}

fn non_empty_str(v: Option<&Value>, key: &str) -> Option<String> {
    let s = str_of(v?, key);
    (!s.is_empty()).then_some(s)
}

fn id_of(v: Option<&Value>) -> String {
    v.and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_u64().map(|n| n.to_string())))
        .unwrap_or_default()
}

fn listing_fee(v: &Value) -> u64 {
    v.get("fee").and_then(num).unwrap_or_else(|| {
        v.get("steam_fee")
            .and_then(num)
            .unwrap_or(0)
            .saturating_add(v.get("publisher_fee").and_then(num).unwrap_or(0))
    })
}

fn unwrap_ssr_data<'a>(v: &'a Value, default_err: &str) -> Result<&'a Value, MyListingsError> {
    let data = v.get("data").ok_or_else(|| MyListingsError::Other(default_err.into()))?;
    if !data.is_object() {
        return Err(MyListingsError::Other(default_err.into()));
    }
    if let Some(eresult) = data.get("eResult").or_else(|| v.get("eResult")).and_then(num) {
        match eresult {
            1 => {}
            21 => return Err(MyListingsError::Auth("Your Steam web session expired. Try again.".into())),
            84 => return Err(MyListingsError::RateLimited("Steam is limiting market requests. Try again in a minute.".into())),
            other => {
                let msg = non_empty_str(Some(data), "strError")
                    .or_else(|| non_empty_str(Some(data), "message"))
                    .or_else(|| non_empty_str(Some(v), "message"))
                    .unwrap_or_else(|| format!("{default_err} (eResult {other})"));
                return Err(MyListingsError::Other(msg));
            }
        }
    }
    Ok(data)
}

fn classify_my_listings_response(status: reqwest::StatusCode, final_url: &str, body: &str) -> Result<Value, MyListingsError> {
    if status.as_u16() == 429 {
        return Err(MyListingsError::RateLimited("Steam is limiting market requests. Try again in a minute.".into()));
    }
    if matches!(status.as_u16(), 401 | 403) || final_url.contains("/login") {
        return Err(MyListingsError::Auth("Your Steam web session expired. Try again.".into()));
    }
    if !status.is_success() {
        return Err(MyListingsError::Other(format!("Steam answered {status}")));
    }
    let trimmed = body.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('<') {
        return Err(MyListingsError::Auth("Your Steam web session expired. Try again.".into()));
    }
    let v = serde_json::from_str::<Value>(trimmed)
        .map_err(|_| MyListingsError::Other("Couldn't read your listings. Is the market available on your account?".into()))?;
    if let Some(eresult) = v.get("data").and_then(|d| d.get("eResult")).or_else(|| v.get("eResult")).and_then(num) {
        if eresult == 21 {
            return Err(MyListingsError::Auth("Your Steam web session expired. Try again.".into()));
        }
        if eresult == 84 {
            return Err(MyListingsError::RateLimited("Steam is limiting market requests. Try again in a minute.".into()));
        }
    }
    Ok(v)
}

async fn market_query_action(web: &Web, action: &str, qp: &Value) -> Result<Value, MyListingsError> {
    let qp_json = qp.to_string();
    let resp = web
        .http
        .get(format!("{COMMUNITY}/market/actions"))
        .header("x-valve-request-type", "queryAction")
        .header("Referer", format!("{COMMUNITY}/market/"))
        .header("Accept", "application/json")
        .query(&[("q", action), ("qp", qp_json.as_str())])
        .send()
        .await
        .map_err(|e| MyListingsError::Other(e.to_string()))?;
    let status = resp.status();
    let final_url = resp.url().as_str().to_string();
    let body = resp.text().await.map_err(|e| MyListingsError::Other(e.to_string()))?;
    classify_my_listings_response(status, &final_url, &body)
}

fn parse_ssr_listings_page(v: &Value, status: model::ListingStatus) -> Result<SsrPage<model::MyListing>, MyListingsError> {
    if v.get("data").is_none() && v.get("success").is_some() {
        let legacy = parse_my_listings_page(v, status != model::ListingStatus::Active)?;
        let items: Vec<model::MyListing> = match status {
            model::ListingStatus::Active => legacy.active,
            other => legacy.extra.into_iter().filter(|l| l.status == other).collect(),
        };
        let raw_count = items.len() as u64;
        let total = if status == model::ListingStatus::Active { legacy.total } else { raw_count };
        return Ok(SsrPage { items, raw_count, total });
    }
    let data = unwrap_ssr_data(v, "Steam didn't return your listings")?;
    let raw = value_entries(data, "rgItems");
    let raw_count = raw.len() as u64;
    let items = raw.into_iter().filter_map(|x| ssr_listing(x, status)).collect();
    let total = data
        .get("cTotal")
        .or_else(|| data.get("total_count"))
        .and_then(num)
        .unwrap_or(raw_count);
    Ok(SsrPage { items, raw_count, total })
}

fn parse_ssr_buy_orders_page(v: &Value) -> Result<SsrPage<model::BuyOrder>, MyListingsError> {
    if v.get("data").is_none() && v.get("success").is_some() {
        let legacy = parse_my_listings_page(v, true)?;
        let raw_count = legacy.buy_orders.len() as u64;
        return Ok(SsrPage { items: legacy.buy_orders, raw_count, total: raw_count });
    }
    let data = unwrap_ssr_data(v, "Steam didn't return your buy orders")?;
    let raw = value_entries(data, "rgItems");
    let raw_count = raw.len() as u64;
    let items = raw.into_iter().filter_map(ssr_buy_order).collect();
    let total = data
        .get("cTotal")
        .or_else(|| data.get("total_count"))
        .and_then(num)
        .unwrap_or(raw_count);
    Ok(SsrPage { items, raw_count, total })
}

async fn fetch_ssr_listings_category(
    web: &Web,
    category: &str,
    status: model::ListingStatus,
) -> Result<Vec<model::MyListing>, MyListingsError> {
    let mut out = Vec::new();
    let mut start = 0u64;
    loop {
        let qp = query_my_listings_params(start, MARKET_PAGE_SIZE, category);
        let v = market_query_action(web, "QueryMyListings", &qp).await?;
        let page = parse_ssr_listings_page(&v, status)?;
        let raw_count = page.raw_count;
        let total = page.total;
        out.extend(page.items);
        start += MARKET_PAGE_SIZE;
        if raw_count < MARKET_PAGE_SIZE || start >= total || start >= MARKET_MAX_OFFSET {
            break;
        }
    }
    Ok(out)
}

async fn fetch_ssr_buy_orders(web: &Web) -> Result<Vec<model::BuyOrder>, MyListingsError> {
    let mut out = Vec::new();
    let mut start = 0u64;
    loop {
        let qp = query_my_buy_orders_params(start, MARKET_PAGE_SIZE);
        let v = market_query_action(web, "QueryMyBuyOrders", &qp).await?;
        let page = parse_ssr_buy_orders_page(&v)?;
        let raw_count = page.raw_count;
        let total = page.total;
        out.extend(page.items);
        start += MARKET_PAGE_SIZE;
        if raw_count < MARKET_PAGE_SIZE || start >= total || start >= MARKET_MAX_OFFSET {
            break;
        }
    }
    Ok(out)
}

/// Strictly read-only preview of Steam Community Market fees for a buyer-facing price.
/// Never initiates or modifies any listing or transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SellerFeePreview {
    pub buyer_pays: u64,
    pub you_receive: u64,
    pub steam_fee: u64,
    pub game_fee: u64,
    pub total_fee: u64,
}

/// Absence is not a zero-percent quote. These errors cannot authorize a sale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeeUnavailable { UnknownCurrency, MissingRules, InvalidRate, InvalidAmount }

fn is_valid_fee_rate(rate: f64) -> bool {
    rate.is_finite() && !rate.is_sign_negative() && rate <= 1.0
}

/// Exact minor-unit floor of `amount * rate` without IEEE-754 binary-float
/// underflow (e.g. `60 * 0.15 == 9`, `100 * 0.29 == 29`, `700 * 0.03 == 21`).
/// Expects `is_valid_fee_rate(rate)`.
fn mul_rate_floor_exact(amount: u64, rate: f64) -> u64 {
    if amount == 0 || rate == 0.0 {
        return 0;
    }
    if rate == 1.0 {
        return amount;
    }
    // Rust's f64 Display emits the shortest round-tripping decimal representation
    // without scientific notation (<= 17 significant digits), so decimal Steam fee
    // rates like 0.05, 0.10, 0.15, 0.03, 0.29 produce exact decimal numerators.
    let text = rate.to_string();
    let Some(frac) = text.strip_prefix("0.") else {
        return ((amount as f64) * rate).floor().clamp(0.0, amount as f64) as u64;
    };
    let trimmed = frac.trim_end_matches('0');
    if trimmed.is_empty() {
        return 0;
    }
    let leading_zeros = trimmed.bytes().take_while(|&b| b == b'0').count();
    let sig_str = &trimmed[leading_zeros..];
    let Ok(sig) = sig_str.parse::<u128>() else {
        return ((amount as f64) * rate).floor().clamp(0.0, amount as f64) as u64;
    };
    let Some(mut val) = (amount as u128).checked_mul(sig) else {
        return ((amount as f64) * rate).floor().clamp(0.0, amount as f64) as u64;
    };
    let mut remaining_scale = leading_zeros + sig_str.len();
    while remaining_scale > 0 && val > 0 {
        let step = remaining_scale.min(18) as u32;
        val /= 10_u128.pow(step);
        remaining_scale -= step as usize;
    }
    u64::try_from(val).unwrap_or(amount).min(amount)
}

/// Exact, overflow-checked `(steam_fee, game_fee)` in minor units when the seller
/// receives `receive` minor units.
///
/// - `receive == 0` returns `Some((0, 0))` (after validating fee rates).
/// - Any positive percentage fee enforces at least a 1 minor-unit fee floor (or
///   `rules.minimum`, whichever is greater) so rounding never collapses an active
///   percentage fee to zero.
/// - Returns `None` on invalid rates (`NaN`, negative, `-0.0`, `> 1.0`, `Infinity`)
///   or `u64` arithmetic overflow.
pub fn split_fees_exact(
    receive: u64,
    game_fee_rate: f64,
    rules: &model::fees::Rules,
) -> Option<(u64, u64)> {
    if !is_valid_fee_rate(rules.percent)
        || !is_valid_fee_rate(rules.game_default)
        || !is_valid_fee_rate(game_fee_rate)
    {
        return None;
    }
    if receive == 0 {
        return Some((0, 0));
    }
    let steam_floor = if rules.percent > 0.0 {
        rules.minimum.max(1)
    } else {
        rules.minimum
    };
    let steam = mul_rate_floor_exact(receive, rules.percent)
        .max(steam_floor)
        .checked_add(rules.base)?;
    let game = if game_fee_rate > 0.0 {
        mul_rate_floor_exact(receive, game_fee_rate).max(rules.minimum.max(1))
    } else {
        0
    };
    Some((steam, game))
}

/// Exact, overflow-checked buyer-facing total in minor units for a seller receiving `receive`.
pub fn buyer_pays_exact(
    receive: u64,
    game_fee_rate: f64,
    rules: &model::fees::Rules,
) -> Option<u64> {
    let (steam, game) = split_fees_exact(receive, game_fee_rate, rules)?;
    if receive == 0 {
        return Some(0);
    }
    receive.checked_add(steam)?.checked_add(game)
}

fn you_receive_exact(
    buyer_pays: u64,
    game_fee_rate: f64,
    rules: &model::fees::Rules,
) -> Option<u64> {
    split_fees_exact(0, game_fee_rate, rules)?;
    if buyer_pays == 0 {
        return Some(0);
    }
    let (mut lo, mut hi) = (0_u64, buyer_pays);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if buyer_pays_exact(mid, game_fee_rate, rules).is_some_and(|total| total <= buyer_pays) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Some(lo)
}

/// Format a signed minor-unit market price, fee, or wallet balance for a known
/// Steam wallet or market currency code (e.g. USD `1`/`2001`, CNY `23`/`2023`).
/// Returns `None` for unknown or invalid currency codes instead of silently
/// falling back to USD.
pub fn format_market_money(minor_units: i64, currency: i32) -> Option<String> {
    let Some(code) = normalized_market_currency(currency).filter(|&c| known_currency(c)) else {
        tracing::debug!(raw_currency = currency, reason = "unknown_or_invalid_currency", "market money formatting rejected");
        return None;
    };
    Some(model::format_money(minor_units, code))
}

/// Format an unsigned minor-unit market amount without lossy `i64` clamping.
/// Accepts known Steam wallet or market currency codes (`1`/`2001`, `23`/`2023`, ...).
pub fn format_market_amount(minor_units: u64, currency: i32) -> Option<String> {
    let Some(code) = normalized_market_currency(currency).filter(|&c| known_currency(c)) else {
        tracing::debug!(raw_currency = currency, reason = "unknown_or_invalid_currency", "market amount formatting rejected");
        return None;
    };
    if let Ok(signed) = i64::try_from(minor_units) {
        return Some(model::format_money(signed, code));
    }
    let (iso, _, _) = model::currency(code);
    let (pre, post, dec, th, whole) = match iso {
        "USD" => ("$", "", '.', ",", false),
        "EUR" => ("", "€", ',', " ", false),
        "GBP" => ("£", "", '.', ",", false),
        "RUB" => ("", " ₽", ',', " ", true),
        "KZT" => ("", "₸", ',', " ", true),
        "UAH" => ("", "₴", ',', " ", true),
        "PLN" => ("", "zł", ',', " ", false),
        "BRL" => ("R$ ", "", ',', ".", false),
        "TRY" => ("₺", "", ',', ".", false),
        "JPY" => ("¥ ", "", '.', ",", true),
        "CNY" => ("¥ ", "", '.', ",", false),
        "INR" => ("₹ ", "", '.', ",", true),
        "CAD" => ("CDN$ ", "", '.', ",", false),
        "AUD" => ("A$ ", "", '.', ",", false),
        "CHF" => ("CHF ", "", '.', "'", false),
        _ => return None,
    };
    let (units, minor) = (minor_units / 100, minor_units % 100);
    let digits = units.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push_str(th);
        }
        grouped.push(ch);
    }
    let frac = if whole && minor == 0 {
        String::new()
    } else {
        format!("{dec}{minor:02}")
    };
    Some(format!("{pre}{grouped}{frac}{post}"))
}

fn strip_market_currency_marker<'a>(s: &'a str, iso: &str) -> Result<&'a str, &'static str> {
    const MARKERS: &[(&str, &[&str])] = &[
        ("CDN$", &["CAD"]),
        ("A$", &["AUD"]),
        ("R$", &["BRL"]),
        ("CHF", &["CHF"]),
        ("USD", &["USD"]),
        ("EUR", &["EUR"]),
        ("GBP", &["GBP"]),
        ("RUB", &["RUB"]),
        ("PLN", &["PLN"]),
        ("BRL", &["BRL"]),
        ("TRY", &["TRY"]),
        ("UAH", &["UAH"]),
        ("JPY", &["JPY"]),
        ("CNY", &["CNY"]),
        ("INR", &["INR"]),
        ("CAD", &["CAD"]),
        ("AUD", &["AUD"]),
        ("KZT", &["KZT"]),
        ("руб.", &["RUB"]),
        ("pуб.", &["RUB"]),
        ("zł", &["PLN"]),
        ("$", &["USD"]),
        ("€", &["EUR"]),
        ("£", &["GBP"]),
        ("₽", &["RUB"]),
        ("₺", &["TRY"]),
        ("₴", &["UAH"]),
        ("¥", &["JPY", "CNY"]),
        ("￥", &["JPY", "CNY"]),
        ("₹", &["INR"]),
        ("₸", &["KZT"]),
    ];

    let mut cur = s;
    let mut stripped_iso = false;
    let mut stripped_symbol = false;
    loop {
        let mut progress = false;
        for &(marker, allowed) in MARKERS {
            let is_iso_code = marker.len() == 3 && marker.bytes().all(|b| b.is_ascii_uppercase());
            if (is_iso_code && stripped_iso) || (!is_iso_code && stripped_symbol) {
                continue;
            }
            let matched = if marker.is_ascii() {
                if cur.len() >= marker.len()
                    && cur.is_char_boundary(marker.len())
                    && cur[..marker.len()].eq_ignore_ascii_case(marker)
                {
                    Some(cur[marker.len()..].trim())
                } else if cur.len() >= marker.len()
                    && cur.is_char_boundary(cur.len() - marker.len())
                    && cur[cur.len() - marker.len()..].eq_ignore_ascii_case(marker)
                {
                    Some(cur[..cur.len() - marker.len()].trim())
                } else {
                    None
                }
            } else if let Some(rest) = cur.strip_prefix(marker) {
                Some(rest.trim())
            } else {
                cur.strip_suffix(marker).map(str::trim)
            };
            if let Some(rest) = matched {
                if !allowed.contains(&iso) {
                    return Err("currency_symbol_mismatch");
                }
                cur = rest;
                if is_iso_code {
                    stripped_iso = true;
                } else {
                    stripped_symbol = true;
                }
                progress = true;
                break;
            }
        }
        if !progress || (stripped_iso && stripped_symbol) {
            break;
        }
    }
    Ok(cur)
}

fn parse_grouped_whole_digits(whole_str: &str, comma_decimal: bool, allow_indian_grouping: bool) -> Result<u64, &'static str> {
    if whole_str.is_empty() {
        return Err("missing_whole_part");
    }
    let is_thousands = |c: char| {
        if comma_decimal {
            matches!(c, '.' | ' ' | '\u{00a0}')
        } else {
            matches!(c, ',' | '\'' | ' ' | '\u{00a0}')
        }
    };
    let mut sep_used: Option<char> = None;
    let mut groups: Vec<&str> = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in whole_str.char_indices() {
        if ch.is_ascii_digit() {
            continue;
        }
        if is_thousands(ch) {
            if let Some(prev) = sep_used
                && prev != ch
            {
                return Err("mixed_thousands_separators");
            }
            sep_used = Some(ch);
            let group = &whole_str[start..idx];
            if group.is_empty() {
                return Err("empty_digit_group");
            }
            groups.push(group);
            start = idx + ch.len_utf8();
        } else {
            return Err("invalid_character");
        }
    }
    let tail = &whole_str[start..];
    if tail.is_empty() {
        return Err("trailing_separator");
    }
    groups.push(tail);

    if groups.len() > 1 {
        if !(1..=3).contains(&groups[0].len()) || groups.last().unwrap().len() != 3 {
            return Err("invalid_thousands_grouping");
        }
        for mid in &groups[1..groups.len() - 1] {
            let ok = mid.len() == 3 || (allow_indian_grouping && mid.len() == 2);
            if !ok {
                return Err("invalid_thousands_grouping");
            }
        }
    }
    let mut value = 0_u64;
    for group in groups {
        for b in group.bytes() {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(b - b'0')))
                .ok_or("amount_overflow")?;
        }
    }
    Ok(value)
}

/// Currency-aware, overflow-checked parser for formatted Steam Community Market
/// price strings (e.g. `"$1,234.56"`, `"¥ 1.15"`, `"1 234,56€"`, `"12,--€"`,
/// `"CHF 1'234.56"`, `"4 480₸"`).
///
/// Rejects unknown/invalid currency codes, mismatched currency symbols, negative
/// values, sub-minor precision (`$1.234`), malformed grouping, and `u64` overflow.
/// Never logs raw input text.
pub fn parse_market_money(raw: &str, currency: i32) -> Option<u64> {
    let Some(code) = normalized_market_currency(currency).filter(|&c| known_currency(c)) else {
        tracing::debug!(raw_currency = currency, reason = "unknown_or_invalid_currency", "market price parse rejected");
        return None;
    };
    let (iso, _, _) = model::currency(code);
    let reject = |reason: &'static str| -> Option<u64> {
        tracing::debug!(currency = code, reason, "market price parse rejected");
        None
    };
    if raw.chars().any(char::is_control) {
        return reject("control_character");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return reject("empty_price");
    }
    if trimmed.starts_with('-') || trimmed.starts_with('\u{2212}') || trimmed.contains('\u{2212}') {
        return reject("negative_amount");
    }
    let num_part = match strip_market_currency_marker(trimmed, iso) {
        Ok(rest) => rest,
        Err(reason) => return reject(reason),
    };
    if num_part.is_empty() {
        return reject("missing_digits");
    }
    if num_part.starts_with('-') || num_part.starts_with('+') {
        return reject("signed_amount");
    }

    let comma_decimal = matches!(iso, "EUR" | "RUB" | "KZT" | "UAH" | "PLN" | "BRL" | "TRY");
    let dec_char = if comma_decimal { ',' } else { '.' };

    let (whole_str, minor) = if comma_decimal && let Some(whole) = num_part.strip_suffix(",--") {
        (whole, 0_u64)
    } else {
        let dec_count = num_part.chars().filter(|&c| c == dec_char).count();
        if dec_count > 1 {
            return reject("multiple_decimal_marks");
        }
        if dec_count == 1 {
            let (whole, frac) = num_part.split_once(dec_char)?;
            if !(1..=2).contains(&frac.len()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return reject("invalid_fractional_digits");
            }
            let parsed_frac = frac.parse::<u64>().ok()?;
            let minor = if frac.len() == 1 { parsed_frac * 10 } else { parsed_frac };
            (whole, minor)
        } else {
            (num_part, 0_u64)
        }
    };

    let whole = match parse_grouped_whole_digits(whole_str, comma_decimal, iso == "INR") {
        Ok(v) => v,
        Err(reason) => return reject(reason),
    };
    match whole.checked_mul(100).and_then(|v| v.checked_add(minor)) {
        Some(total) => Some(total),
        None => reject("amount_overflow"),
    }
}

pub(crate) fn wallet_fee_rate(currency: Option<i32>, rules: Option<&model::fees::Rules>,
    item_rate: Option<f64>) -> Result<f64, FeeUnavailable> {
    if !currency.is_some_and(known_currency) {
        tracing::debug!(currency, reason = "unknown_currency", "market fee rate unavailable");
        return Err(FeeUnavailable::UnknownCurrency);
    }
    let Some(rules) = rules else {
        tracing::debug!(currency, reason = "missing_rules", "market fee rate unavailable");
        return Err(FeeUnavailable::MissingRules);
    };
    let game = item_rate.unwrap_or(rules.game_default);
    if [rules.percent, rules.game_default, game].iter().any(|r| !is_valid_fee_rate(*r)) {
        tracing::debug!(currency, reason = "invalid_rate", "market fee rate unavailable");
        return Err(FeeUnavailable::InvalidRate);
    }
    // Rates come from a Steam page with signed 32-bit minor-unit fields.
    if rules.minimum > i32::MAX as u64 || rules.base > i32::MAX as u64 {
        tracing::debug!(currency, reason = "invalid_rule_amount", "market fee rate unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    Ok(game)
}

pub fn checked_seller_fee_preview(buyer_pays: u64, currency: Option<i32>,
    item_rate: Option<f64>, rules: Option<&model::fees::Rules>) -> Result<SellerFeePreview, FeeUnavailable> {
    let game = wallet_fee_rate(currency, rules, item_rate)?;
    let rules = rules.ok_or(FeeUnavailable::MissingRules)?;
    if buyer_pays == 0 || buyer_pays > i32::MAX as u64 {
        tracing::debug!(currency, reason = "buyer_amount_out_of_range", "market seller fee preview unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    let you_receive = you_receive_exact(buyer_pays, game, rules)
        .ok_or(FeeUnavailable::InvalidRate)?;
    if you_receive == 0 {
        tracing::debug!(currency, reason = "below_minimum_fee", "market seller fee preview unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    let (steam_fee, game_fee) = split_fees_exact(you_receive, game, rules)
        .ok_or(FeeUnavailable::InvalidAmount)?;
    let total_fee = steam_fee.checked_add(game_fee).ok_or(FeeUnavailable::InvalidAmount)?;
    let actual_buyer_pays = you_receive.checked_add(total_fee).ok_or(FeeUnavailable::InvalidAmount)?;
    if actual_buyer_pays > buyer_pays || actual_buyer_pays > i32::MAX as u64 {
        tracing::debug!(currency, reason = "buyer_total_overflow", "market seller fee preview unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    Ok(SellerFeePreview {
        buyer_pays: actual_buyer_pays,
        you_receive,
        steam_fee,
        game_fee,
        total_fee,
    })
}

/// Strictly read-only forward fee preview from the seller-receives amount in minor units.
/// Guarantees exact round-trip consistency with `checked_seller_fee_preview`.
pub fn checked_buyer_fee_preview(
    you_receive: u64,
    currency: Option<i32>,
    item_rate: Option<f64>,
    rules: Option<&model::fees::Rules>,
) -> Result<SellerFeePreview, FeeUnavailable> {
    let game = wallet_fee_rate(currency, rules, item_rate)?;
    let rules = rules.ok_or(FeeUnavailable::MissingRules)?;
    if you_receive == 0 || you_receive > i32::MAX as u64 {
        tracing::debug!(currency, reason = "receive_amount_out_of_range", "market buyer fee preview unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    let (steam_fee, game_fee) = split_fees_exact(you_receive, game, rules)
        .ok_or(FeeUnavailable::InvalidAmount)?;
    let total_fee = steam_fee.checked_add(game_fee).ok_or(FeeUnavailable::InvalidAmount)?;
    let buyer_pays = you_receive.checked_add(total_fee).ok_or(FeeUnavailable::InvalidAmount)?;
    if buyer_pays > i32::MAX as u64 {
        tracing::debug!(currency, reason = "buyer_total_exceeds_wire_max", "market buyer fee preview unavailable");
        return Err(FeeUnavailable::InvalidAmount);
    }
    Ok(SellerFeePreview {
        buyer_pays,
        you_receive,
        steam_fee,
        game_fee,
        total_fee,
    })
}

/// Compute a read-only seller fee breakdown from a buyer-facing price in minor units (cents).
pub fn preview_seller_fees(
    buyer_pays: u64,
    game_fee_rate: f64,
    rules: &model::fees::Rules,
) -> SellerFeePreview {
    let zero = SellerFeePreview {
        buyer_pays: 0,
        you_receive: 0,
        steam_fee: 0,
        game_fee: 0,
        total_fee: 0,
    };
    if buyer_pays == 0 {
        return zero;
    }
    let Some(you_receive) = you_receive_exact(buyer_pays, game_fee_rate, rules) else {
        return zero;
    };
    if you_receive == 0 {
        return SellerFeePreview { buyer_pays, ..zero };
    }
    let Some((steam_fee, game_fee)) = split_fees_exact(you_receive, game_fee_rate, rules) else {
        return zero;
    };
    let Some(total_fee) = steam_fee.checked_add(game_fee) else {
        return zero;
    };
    let Some(actual_buyer_pays) = you_receive.checked_add(total_fee) else {
        return zero;
    };
    SellerFeePreview {
        buyer_pays: actual_buyer_pays,
        you_receive,
        steam_fee,
        game_fee,
        total_fee,
    }
}

/// Merge the 4 independent Market SSR section results with partial-failure tolerance:
/// - Any `Auth` failure propagates immediately so callers can refresh the expired web session.
/// - If at least one section succeeds, healthy listings and buy orders are preserved and the
///   failed section names are returned for diagnostics instead of blanking the whole page.
/// - Only returns `Err` when all 4 sections fail (preferring `RateLimited` over `Other`).
pub(crate) fn merge_ssr_my_listings_sections(
    active: Result<Vec<model::MyListing>, MyListingsError>,
    pending: Result<Vec<model::MyListing>, MyListingsError>,
    on_hold: Result<Vec<model::MyListing>, MyListingsError>,
    buy_orders: Result<Vec<model::BuyOrder>, MyListingsError>,
) -> Result<(model::MyListings, Vec<&'static str>), MyListingsError> {
    let mut out = model::MyListings::default();
    let mut succeeded = 0usize;
    let mut failed_sections: Vec<&'static str> = Vec::new();
    let mut first_err: Option<MyListingsError> = None;

    let mut record_err = |section: &'static str, err: MyListingsError| -> Result<(), MyListingsError> {
        if matches!(err, MyListingsError::Auth(_)) {
            return Err(err);
        }
        failed_sections.push(section);
        match (&first_err, &err) {
            (None, _) | (Some(MyListingsError::Other(_)), MyListingsError::RateLimited(_)) => {
                first_err = Some(err);
            }
            _ => {}
        }
        Ok(())
    };

    for (section, res) in [
        ("active", active),
        ("pendingconfirmation", pending),
        ("onhold", on_hold),
    ] {
        match res {
            Ok(items) => {
                out.listings.extend(items);
                succeeded += 1;
            }
            Err(err) => record_err(section, err)?,
        }
    }
    match buy_orders {
        Ok(orders) => {
            out.buy_orders = orders;
            succeeded += 1;
        }
        Err(err) => record_err("buy_orders", err)?,
    }

    if succeeded > 0 {
        Ok((out, failed_sections))
    } else {
        Err(first_err.unwrap_or_else(|| {
            MyListingsError::Other("Couldn't load your listings.".into())
        }))
    }
}

/// Your active listings, ones waiting for confirmation, and buy orders (with classified errors).
pub async fn my_listings_checked(web: &Web) -> Result<model::MyListings, MyListingsError> {
    let active = fetch_ssr_listings_category(web, "active", model::ListingStatus::Active).await;
    let pending = fetch_ssr_listings_category(web, "pendingconfirmation", model::ListingStatus::NeedsConfirmation).await;
    let on_hold = fetch_ssr_listings_category(web, "onhold", model::ListingStatus::OnHold).await;
    let buy_orders = fetch_ssr_buy_orders(web).await;
    let (out, failed_sections) = merge_ssr_my_listings_sections(active, pending, on_hold, buy_orders)?;
    if !failed_sections.is_empty() {
        tracing::warn!(
            sections = ?failed_sections,
            listings = out.listings.len(),
            buy_orders = out.buy_orders.len(),
            "market SSR returned partial listings; keeping healthy sections"
        );
    }
    Ok(out)
}

/// Your active listings, ones waiting for confirmation, and buy orders.
pub async fn my_listings(web: &Web) -> Result<model::MyListings, String> {
    my_listings_checked(web).await.map_err(MyListingsError::into_message)
}

fn listing(x: &Value, status: model::ListingStatus) -> Option<model::MyListing> {
    let a = x.get("asset")?;
    if tracing::enabled!(tracing::Level::DEBUG) {
        let keys = ["price", "original_price", "fee", "steam_fee", "publisher_fee", "publisher_fee_percent", "converted_price", "converted_fee", "currencyid", "converted_currencyid", "original_amount_listed"];
        tracing::debug!("listing fields: {:?}", keys.iter().map(|k| (*k, x.get(*k))).collect::<Vec<_>>());
    }
    let receive = x.get("original_price").or_else(|| x.get("price")).and_then(num).unwrap_or(0);
    let fee = listing_fee(x);
    Some(model::MyListing {
        listing_id: num(x.get("listingid")?)?,
        app_id: a.get("appid").and_then(num).unwrap_or(0) as AppId,
        name: str_of(a, "name"),
        game: str_of(a, "type"),
        icon: str_of(a, "icon_url"),
        name_color: Some(str_of(a, "name_color")).filter(|c| !c.is_empty()),
        you_receive: receive,
        buyer_pays: receive.saturating_add(fee),
        currency: record_market_currency(x).unwrap_or(0),
        amount: a.get("amount").and_then(num).unwrap_or(1).max(1),
        created: x.get("time_created").and_then(num).unwrap_or(0),
        status,
        market_hash_name: str_of(a, "market_hash_name"),
    })
}

fn buy_order(x: &Value) -> Option<model::BuyOrder> {
    let d = x.get("description");
    let name = d
        .map(|d| str_of(d, "market_name"))
        .filter(|n| !n.is_empty())
        .or_else(|| d.map(|d| str_of(d, "name")).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| str_of(x, "hash_name"));
    let currency = record_market_currency(x).unwrap_or(0);
    Some(model::BuyOrder {
        order_id: num(x.get("buy_orderid")?)?,
        app_id: x.get("appid").and_then(num).unwrap_or(0) as AppId,
        name,
        icon: d.map(|d| str_of(d, "icon_url")).unwrap_or_default(),
        price: x.get("price").and_then(num).unwrap_or(0),
        currency,
        quantity: x.get("quantity").and_then(num).unwrap_or(0),
        remaining: x.get("quantity_remaining").and_then(num).unwrap_or(0),
        market_hash_name: str_of(x, "hash_name"),
    })
}

fn ssr_listing(x: &Value, status: model::ListingStatus) -> Option<model::MyListing> {
    let l = x.get("listing").unwrap_or(x);
    let d = x.get("description");
    let a = x.get("asset").or_else(|| l.get("asset"));
    let listing_id = num(l.get("listingid")?)?;
    let app_id = d
        .and_then(|v| v.get("appid"))
        .or_else(|| a.and_then(|v| v.get("appid")))
        .or_else(|| l.get("appid"))
        .and_then(num)
        .unwrap_or(0) as AppId;
    let market_hash_name = non_empty_str(d, "market_hash_name")
        .or_else(|| non_empty_str(a, "market_hash_name"))
        .unwrap_or_default();
    let name = non_empty_str(d, "market_name")
        .or_else(|| non_empty_str(d, "name"))
        .or_else(|| non_empty_str(a, "market_name"))
        .or_else(|| non_empty_str(a, "name"))
        .unwrap_or_else(|| market_hash_name.clone());
    let game = non_empty_str(d, "type")
        .or_else(|| non_empty_str(a, "type"))
        .unwrap_or_default();
    let icon = non_empty_str(d, "icon_url")
        .or_else(|| non_empty_str(d, "icon_url_large"))
        .or_else(|| non_empty_str(a, "icon_url"))
        .unwrap_or_default();
    let name_color = non_empty_str(d, "name_color").or_else(|| non_empty_str(a, "name_color"));
    let receive = l
        .get("original_price")
        .or_else(|| l.get("price"))
        .and_then(num)
        .unwrap_or(0);
    let fee = listing_fee(l);
    let currency = record_market_currency(l).unwrap_or(0);
    let amount = a
        .and_then(|v| v.get("amount"))
        .or_else(|| l.get("original_amount_listed"))
        .or_else(|| l.get("amount"))
        .and_then(num)
        .unwrap_or(1)
        .max(1);
    let created = l.get("time_created").and_then(num).unwrap_or(0);
    Some(model::MyListing {
        listing_id,
        app_id,
        name,
        game,
        icon,
        name_color,
        you_receive: receive,
        buyer_pays: receive.saturating_add(fee),
        currency,
        amount,
        created,
        status,
        market_hash_name,
    })
}

fn ssr_buy_order(x: &Value) -> Option<model::BuyOrder> {
    let o = x.get("order").unwrap_or(x);
    let d = x.get("description").or_else(|| o.get("description"));
    let order_id = num(o.get("buy_orderid")?)?;
    let app_id = o
        .get("appid")
        .or_else(|| d.and_then(|v| v.get("appid")))
        .and_then(num)
        .unwrap_or(0) as AppId;
    let market_hash_name = non_empty_str(Some(o), "hash_name")
        .or_else(|| non_empty_str(Some(o), "market_hash_name"))
        .or_else(|| non_empty_str(d, "market_hash_name"))
        .unwrap_or_default();
    let name = non_empty_str(d, "market_name")
        .or_else(|| non_empty_str(d, "name"))
        .unwrap_or_else(|| market_hash_name.clone());
    let icon = non_empty_str(d, "icon_url")
        .or_else(|| non_empty_str(d, "icon_url_large"))
        .unwrap_or_default();
    let currency = record_market_currency(o).unwrap_or(0);
    Some(model::BuyOrder {
        order_id,
        app_id,
        name,
        icon,
        price: o.get("price").and_then(num).unwrap_or(0),
        currency,
        quantity: o.get("quantity").and_then(num).unwrap_or(0),
        remaining: o.get("quantity_remaining").and_then(num).unwrap_or(0),
        market_hash_name,
    })
}

// Steam returns both wallet codes and market codes (2000 + wallet code).
// Reject the bare offset, double offsets, malformed tags and contradictory pairs.
fn market_currency_tag(v: &Value) -> Option<i32> {
    normalized_market_currency(code(v)?)
}

fn normalized_market_currency(raw: i32) -> Option<i32> {
    let currency = if raw > 2000 { raw - 2000 } else { raw };
    (1..2000).contains(&currency).then_some(currency)
}

fn record_market_currency(v: &Value) -> Option<i32> {
    match checked_record_market_currency(v) {
        Ok(code) => Some(code),
        Err(WalletFeeReject::MissingCurrency) => None,
        Err(reject) => {
            tracing::debug!(reason = reject.code(), "market record currency invalid or conflicting; falling back to 0");
            None
        }
    }
}

fn checked_record_market_currency(v: &Value) -> Result<i32, WalletFeeReject> {
    let mut agreed = None;
    for value in [v.get("wallet_currency"), v.get("currencyid")].into_iter().flatten() {
        let current = market_currency_tag(value).ok_or(WalletFeeReject::InvalidCurrency)?;
        if agreed.is_some_and(|c| c != current) { return Err(WalletFeeReject::ConflictingCurrency); }
        agreed = Some(current);
    }
    if agreed.is_none() {
        for value in [v.get("eCurrency"), v.get("ecurrency")].into_iter().flatten() {
            let current = market_currency_tag(value).ok_or(WalletFeeReject::InvalidCurrency)?;
            if agreed.is_some_and(|c| c != current) { return Err(WalletFeeReject::ConflictingCurrency); }
            agreed = Some(current);
        }
    }
    agreed.ok_or(WalletFeeReject::MissingCurrency)
}

fn decode_market_currency(v: Option<&Value>) -> i32 {
    let Some(raw) = v else { return 0 };
    if raw.is_null() {
        return 0;
    }
    match market_currency_tag(raw) {
        Some(code) => code,
        None => {
            tracing::debug!(reason = "invalid_currency_tag", "market history currency tag rejected; defaulting to 0");
            0
        }
    }
}

fn lookup_history_asset<'a>(assets: Option<&'a Value>, app_id: AppId, context_id: &str, asset_id: &str) -> Option<&'a Value> {
    let root = assets?.as_object()?;
    let app = root.get(&app_id.to_string())?.as_object()?;
    let ctx = app.get(context_id)?.as_object()?;
    ctx.get(asset_id)
}

fn parse_ssr_market_history_page(v: &Value) -> Result<model::MarketHistory, MyListingsError> {
    let data = unwrap_ssr_data(v, "Steam didn't return your market history")?;
    let mut entries = Vec::new();

    for (idx, item) in value_entries(data, "rgItems").into_iter().enumerate() {
        let ev = item.get("event").unwrap_or(item);
        let purchase = item.get("purchase");
        let listing_obj = item.get("listing");
        let desc = item.get("description");
        let asset = item
            .get("asset")
            .or_else(|| purchase.and_then(|p| p.get("asset")))
            .or_else(|| listing_obj.and_then(|l| l.get("asset")));

        let event_type = ev
            .get("event_type")
            .or_else(|| item.get("event_type"))
            .and_then(num)
            .unwrap_or(0) as u32;
        let kind = match event_type {
            1 => model::MarketHistoryKind::Listed,
            2 => model::MarketHistoryKind::Cancelled,
            3 => model::MarketHistoryKind::Sold,
            4 => model::MarketHistoryKind::Purchased,
            other => model::MarketHistoryKind::Other(other),
        };
        let listing_id = id_of(
            ev.get("listingid")
                .or_else(|| item.get("listingid"))
                .or_else(|| listing_obj.and_then(|l| l.get("listingid")))
                .or_else(|| purchase.and_then(|p| p.get("listingid"))),
        );
        let purchase_id = id_of(
            ev.get("purchaseid")
                .or_else(|| item.get("purchaseid"))
                .or_else(|| purchase.and_then(|p| p.get("purchaseid"))),
        );
        let purchase_key = if !listing_id.is_empty() && !purchase_id.is_empty() {
            format!("{listing_id}_{purchase_id}")
        } else {
            purchase_id.clone()
        };
        let app_id = desc
            .and_then(|d| d.get("appid"))
            .or_else(|| asset.and_then(|a| a.get("appid")))
            .or_else(|| listing_obj.and_then(|l| l.get("appid")))
            .or_else(|| item.get("appid"))
            .and_then(num)
            .unwrap_or(0) as AppId;
        let amount = asset
            .and_then(|a| a.get("amount"))
            .or_else(|| listing_obj.and_then(|l| l.get("original_amount_listed")))
            .or_else(|| item.get("amount"))
            .and_then(num)
            .unwrap_or(1)
            .max(1);
        let market_hash_name = non_empty_str(desc, "market_hash_name")
            .or_else(|| non_empty_str(asset, "market_hash_name"))
            .or_else(|| non_empty_str(Some(item), "market_hash_name"))
            .unwrap_or_default();
        let name = non_empty_str(desc, "market_name")
            .or_else(|| non_empty_str(desc, "name"))
            .or_else(|| non_empty_str(asset, "market_name"))
            .or_else(|| non_empty_str(asset, "name"))
            .or_else(|| (!market_hash_name.is_empty()).then(|| market_hash_name.clone()))
            .unwrap_or_else(|| format!("#{listing_id}"));
        let icon = non_empty_str(desc, "icon_url")
            .or_else(|| non_empty_str(desc, "icon_url_large"))
            .or_else(|| non_empty_str(asset, "icon_url"))
            .unwrap_or_default();

        let (price, currency) = match kind {
            model::MarketHistoryKind::Sold => {
                let amt = purchase
                    .and_then(|p| p.get("received_amount").or_else(|| p.get("paid_amount")))
                    .or_else(|| listing_obj.and_then(|l| l.get("original_price").or_else(|| l.get("price"))))
                    .or_else(|| item.get("received_amount").or_else(|| item.get("price")))
                    .and_then(num)
                    .unwrap_or(0);
                let cur = decode_market_currency(
                    purchase
                        .and_then(|p| p.get("received_currencyid").or_else(|| p.get("currencyid")))
                        .or_else(|| listing_obj.and_then(|l| l.get("currencyid")))
                        .or_else(|| item.get("currencyid")),
                );
                (amt, cur)
            }
            model::MarketHistoryKind::Purchased => {
                let paid = purchase
                    .and_then(|p| p.get("paid_amount"))
                    .or_else(|| listing_obj.and_then(|l| l.get("price")))
                    .or_else(|| item.get("paid_amount").or_else(|| item.get("price")))
                    .and_then(num)
                    .unwrap_or(0);
                let fee = purchase
                    .and_then(|p| p.get("paid_fee").and_then(num).or_else(|| Some(listing_fee(p))))
                    .unwrap_or(0);
                let cur = decode_market_currency(
                    purchase
                        .and_then(|p| p.get("currencyid"))
                        .or_else(|| listing_obj.and_then(|l| l.get("currencyid")))
                        .or_else(|| item.get("currencyid")),
                );
                (paid.saturating_add(fee), cur)
            }
            _ => {
                let base = listing_obj
                    .and_then(|l| l.get("original_price").or_else(|| l.get("price")))
                    .or_else(|| purchase.and_then(|p| p.get("paid_amount")))
                    .or_else(|| item.get("original_price").or_else(|| item.get("price")))
                    .and_then(num)
                    .unwrap_or(0);
                let fee = listing_obj.map(listing_fee).unwrap_or(0);
                let cur = decode_market_currency(
                    listing_obj
                        .and_then(|l| l.get("currencyid"))
                        .or_else(|| purchase.and_then(|p| p.get("currencyid")))
                        .or_else(|| item.get("currencyid")),
                );
                (base.saturating_add(fee), cur)
            }
        };
        let time = ev
            .get("time_event")
            .or_else(|| item.get("time_event"))
            .and_then(num)
            .or_else(|| purchase.and_then(|p| p.get("time_sold")).and_then(num))
            .or_else(|| listing_obj.and_then(|l| l.get("time_created")).and_then(num))
            .unwrap_or(0);
        let event_id = if !purchase_key.is_empty() {
            format!("{event_type}:{purchase_key}")
        } else if !listing_id.is_empty() {
            format!("{event_type}:{listing_id}:{time}")
        } else {
            format!("{event_type}:{idx}:{time}")
        };
        entries.push(model::MarketHistoryEntry {
            event_id,
            kind,
            app_id,
            name,
            icon,
            price,
            currency,
            amount,
            time,
            market_hash_name,
        });
    }

    let total = data
        .get("cTotal")
        .or_else(|| data.get("total_count"))
        .and_then(num)
        .unwrap_or(entries.len() as u64);
    Ok(model::MarketHistory { entries, total })
}

fn parse_market_history_page(v: &Value) -> Result<model::MarketHistory, MyListingsError> {
    if v.get("data").is_some() {
        return parse_ssr_market_history_page(v);
    }
    if !is_json_success(v.get("success")) {
        let msg = Some(str_of(v, "message"))
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "Steam didn't return your market history".into());
        return Err(MyListingsError::Other(msg));
    }
    let assets = v.get("assets");
    let purchases = v.get("purchases").and_then(Value::as_object);
    let listings = v.get("listings").and_then(Value::as_object);
    let mut entries = Vec::new();

    for (idx, ev) in value_entries(v, "events").into_iter().enumerate() {
        let event_type = ev.get("event_type").and_then(num).unwrap_or(0) as u32;
        let kind = match event_type {
            1 => model::MarketHistoryKind::Listed,
            2 => model::MarketHistoryKind::Cancelled,
            3 => model::MarketHistoryKind::Sold,
            4 => model::MarketHistoryKind::Purchased,
            other => model::MarketHistoryKind::Other(other),
        };
        let listing_id = ev
            .get("listingid")
            .and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_u64().map(|n| n.to_string())))
            .unwrap_or_default();
        let purchase_id = ev
            .get("purchaseid")
            .and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_u64().map(|n| n.to_string())))
            .unwrap_or_default();
        let purchase_key = if !listing_id.is_empty() && !purchase_id.is_empty() {
            format!("{listing_id}_{purchase_id}")
        } else {
            purchase_id.clone()
        };
        let purchase = purchases.and_then(|map| {
            map.get(&purchase_key)
                .or_else(|| (!purchase_id.is_empty()).then(|| map.get(&purchase_id)).flatten())
        });
        let listing_obj = listings.and_then(|map| (!listing_id.is_empty()).then(|| map.get(&listing_id)).flatten());
        let asset_ref = purchase
            .and_then(|p| p.get("asset"))
            .or_else(|| listing_obj.and_then(|l| l.get("asset")));
        let app_id = asset_ref
            .and_then(|a| a.get("appid"))
            .and_then(num)
            .unwrap_or(0) as AppId;
        let context_id = asset_ref
            .and_then(|a| a.get("contextid"))
            .and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_u64().map(|n| n.to_string())))
            .unwrap_or_default();
        let asset_id = asset_ref
            .and_then(|a| a.get("id").or_else(|| a.get("assetid")))
            .and_then(|x| x.as_str().map(str::to_owned).or_else(|| x.as_u64().map(|n| n.to_string())))
            .unwrap_or_default();
        let amount = asset_ref
            .and_then(|a| a.get("amount"))
            .and_then(num)
            .unwrap_or(1)
            .max(1);
        let asset_desc = lookup_history_asset(assets, app_id, &context_id, &asset_id);
        let market_hash_name = asset_desc
            .map(|d| str_of(d, "market_hash_name"))
            .filter(|s| !s.is_empty())
            .unwrap_or_default();
        let name = asset_desc
            .map(|d| str_of(d, "market_name"))
            .filter(|s| !s.is_empty())
            .or_else(|| asset_desc.map(|d| str_of(d, "name")).filter(|s| !s.is_empty()))
            .or_else(|| (!market_hash_name.is_empty()).then(|| market_hash_name.clone()))
            .unwrap_or_else(|| format!("#{listing_id}"));
        let icon = asset_desc.map(|d| str_of(d, "icon_url")).unwrap_or_default();

        let (price, currency) = match kind {
            model::MarketHistoryKind::Sold => {
                let amt = purchase
                    .and_then(|p| p.get("received_amount").or_else(|| p.get("paid_amount")))
                    .and_then(num)
                    .unwrap_or(0);
                let cur = decode_market_currency(
                    purchase.and_then(|p| p.get("received_currencyid").or_else(|| p.get("currencyid"))),
                );
                (amt, cur)
            }
            model::MarketHistoryKind::Purchased => {
                let paid = purchase.and_then(|p| p.get("paid_amount")).and_then(num).unwrap_or(0);
                let fee = purchase
                    .and_then(|p| p.get("paid_fee").and_then(num).or_else(|| Some(listing_fee(p))))
                    .unwrap_or(0);
                let cur = decode_market_currency(purchase.and_then(|p| p.get("currencyid")));
                (paid.saturating_add(fee), cur)
            }
            _ => {
                let base = listing_obj
                    .and_then(|l| l.get("original_price").or_else(|| l.get("price")))
                    .and_then(num)
                    .unwrap_or(0);
                let fee = listing_obj.map(listing_fee).unwrap_or(0);
                let cur = decode_market_currency(listing_obj.and_then(|l| l.get("currencyid")));
                (base.saturating_add(fee), cur)
            }
        };
        let time = ev
            .get("time_event")
            .and_then(num)
            .or_else(|| purchase.and_then(|p| p.get("time_sold")).and_then(num))
            .unwrap_or(0);
        let event_id = if !purchase_key.is_empty() {
            format!("{event_type}:{purchase_key}")
        } else if !listing_id.is_empty() {
            format!("{event_type}:{listing_id}:{time}")
        } else {
            format!("{event_type}:{idx}:{time}")
        };
        entries.push(model::MarketHistoryEntry {
            event_id,
            kind,
            app_id,
            name,
            icon,
            price,
            currency,
            amount,
            time,
            market_hash_name,
        });
    }

    let total = v.get("total_count").and_then(num).unwrap_or(entries.len() as u64);
    Ok(model::MarketHistory { entries, total })
}

/// Read-only Community Market transaction history (with classified errors).
pub async fn market_history_checked(web: &Web, count: u64) -> Result<model::MarketHistory, MyListingsError> {
    let count = count.clamp(1, MARKET_PAGE_SIZE);
    let qp = query_my_history_params(0, count);
    let v = market_query_action(web, "QueryMyHistory", &qp).await?;
    parse_market_history_page(&v)
}

/// Read-only Community Market transaction history.
pub async fn market_history(web: &Web, count: u64) -> Result<model::MarketHistory, String> {
    market_history_checked(web, count).await.map_err(MyListingsError::into_message)
}

#[cfg(test)]
mod tests {
    #[test]
    fn w42f_wallet_extraction_distinguishes_legacy_scan_outcomes() {
        use super::WalletExtractStage::*;
        for (body, stage) in [
            ("<p>no marker</p><script>const x = {};</script>", NoCandidate),
            ("<script>var g_rgWalletInfo = {};", ScriptBoundary),
            ("<scripture>var g_rgWalletInfo = {};</script>", ScriptBoundary),
            ("<script>other.g_rgWalletInfo = {};</script>", UnrecognizedAssignment),
            ("/* ; var g_rgWalletInfo = {}; */", UnrecognizedAssignment),
            ("var g_rgWalletInfo = null;", NonObjectRhs),
            ("var g_rgWalletInfo = {invalid};", InvalidJson),
            ("var g_rgWalletInfo = {} + 1;", TailBoundary),
        ] {
            assert_eq!(super::wallet_assignment(body).err(), Some(stage));
            assert_eq!(super::checked_wallet_rates(body).err(), Some(super::WalletFeeReject::WalletAssignmentUnavailable));
        }
        let first_fails = "<script>var g_rgWalletInfo = {not_json};</script>";
        let second_extracts = r#"<script>var g_rgWalletInfo = {"wallet_fee":false}; var g_rgWalletInfo = {};</script>"#;
        let body = format!("{first_fails}{second_extracts}");
        assert_eq!(super::wallet_assignment(&body).unwrap(), serde_json::json!({"wallet_fee":false}));
        assert_eq!(super::checked_wallet_rates(&body).err(), Some(super::WalletFeeReject::FeesDisabled));
        // JSON/tail failure stops this script, just as it did before diagnostics.
        assert_eq!(super::wallet_assignment("var g_rgWalletInfo = {} + 1; var g_rgWalletInfo = {};").err(), Some(TailBoundary));
    }

    #[test]
    fn w42h_wallet_html_probe_distinguishes_shape_without_supplying_rates() {
        use super::{WalletExtractStage::NoCandidate, WalletProbeShape::*};
        let object = r#"{"wallet_currency":"CURRENCY-PRIVATE","wallet_fee_percent":"RATE-SECRET","unrelated":"COOKIE-TOKEN-ACCOUNT"}"#;
        let named = format!(r#"<SCRIPT data-label="x > y">var g_rgWalletInfo = {object};</ScRiPt >"#);
        let json = format!(r#"<ScRiPt TYPE='application/json'>{{"nested":{object}}}</SCRIPT>"#);
        let renamed = format!(r#"<script>let another = {object};</script>"#);
        let inert = format!(r#"<!-- <SCRIPT>var g_rgWalletInfo = {object};</SCRIPT> -->
            <div data-a='g_rgWalletInfo = {object}; >'>no object</div>
            <SCRIPT>/* var g_rgWalletInfo = {object}; */
            const note = 'var g_rgWalletInfo = {object}';</SCRIPT>
            <textarea><SCRIPT>var g_rgWalletInfo = {object};</SCRIPT></textarea>"#);
        let separate_keys = r#"<script type="application/json">[{"wallet_currency":1},{"wallet_fee_percent":0.05}]</script>"#;
        let truncated = format!("<SCRIPT>var g_rgWalletInfo = {object};");
        let limited = format!("<p>{}你</p><SCRIPT>var g_rgWalletInfo = {object};</SCRIPT>",
            "x".repeat(super::WALLET_PROBE_BODY_LIMIT - 4));
        for (body, shape, complete, limit, tags, marker, script_marker, keys) in [
            (&*named, ExactNameStaticObject, true, false, 1, true, true, true),
            (&*json, OtherDataShape, true, false, 1, false, false, true),
            (&*renamed, OtherDataShape, true, false, 1, false, false, true),
            (&*inert, OnlyReferenceOrInert, true, false, 1, true, true, false),
            (separate_keys, NoKnownObject, true, false, 1, false, false, false),
            ("<html><p>empty shell</p></html>", NoKnownObject, true, false, 0, false, false, false),
            (&*truncated, Uncertain, false, false, 1, true, false, false),
            (&*limited, Uncertain, false, true, 0, false, false, false),
        ] {
            assert_eq!(super::wallet_assignment(body).err(), Some(NoCandidate));
            assert_eq!(super::checked_wallet_rates(body).err(), Some(super::WalletFeeReject::WalletAssignmentUnavailable));
            let mut page = super::WalletQuotePage::new(7);
            assert!(page.read_rates(body).is_none());
            assert_eq!(page.evidence.extraction, Some(NoCandidate));
            let scan = page.evidence.html_structure.unwrap();
            assert_eq!((scan.shape, scan.scan_complete, scan.limit_reached, scan.script_tags),
                (shape, complete, limit, tags));
            assert_eq!((scan.marker_in_body, scan.marker_in_script, scan.wallet_keys_same_object),
                (marker, script_marker, keys));
            assert_eq!(scan.legacy_candidates, 0);
            let output = format!("{scan:?}");
            for private in ["CURRENCY-PRIVATE", "RATE-SECRET", "COOKIE-TOKEN-ACCOUNT", "g_rgWalletInfo", "<SCRIPT>"] {
                assert!(!output.contains(private));
            }
        }
        // A different legacy rejection remains outside the shadow scan.
        let mut page = super::WalletQuotePage::new(8);
        assert!(page.read_rates("<script>g_rgWalletInfo = null;</script>").is_none());
        assert_eq!(page.evidence.extraction, Some(super::WalletExtractStage::NonObjectRhs));
        assert!(page.evidence.html_structure.is_none());
    }

    #[test]
    fn w42f_wallet_quote_events_correlate_pages_without_raw_data() {
        use std::{fmt, sync::{Arc, Mutex}};
        use tracing::{Event, Metadata, Subscriber, field::{Field, Visit}, span::{Attributes, Id, Record}};

        struct DiagnosticEvents(Arc<Mutex<Vec<String>>>);
        struct Fields(String);
        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
                use fmt::Write;
                write!(self.0, "{}={value:?};", field.name()).unwrap();
            }
        }
        impl Subscriber for DiagnosticEvents {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn new_span(&self, _: &Attributes<'_>) -> Id { Id::from_u64(1) }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut fields = Fields(String::new());
                event.record(&mut fields);
                self.0.lock().unwrap().push(fields.0);
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }

        use super::{WalletHttpEvidence::*, WalletQuoteSource::*, WalletQuoteTrace};
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut first = WalletQuoteTrace::new(true);
        let mut second = WalletQuoteTrace::new(true);
        let mut third = WalletQuoteTrace::new(true);
        assert_ne!(first.attempt, second.attempt);
        assert_ne!(second.attempt, third.attempt);
        assert_eq!(first.listing.attempt, first.market_home.attempt);
        assert_eq!(first.attempt, first.listing.attempt);
        assert!(first.listing.observed_for(second.attempt).is_none());
        tracing::subscriber::with_default(DiagnosticEvents(events.clone()), || {
            let ok = Some(Response { http_status: 200, login_redirect: false });
            first.listing.evidence.http = [Some(NoResponse), ok];
            assert!(first.listing.read_rates("<p>BODY-PRIVATE</p>").is_none());
            first.market_home.evidence.http[0] = ok;
            let mut wallet = w42d_wallet_fixture();
            wallet["wallet_fee"] = serde_json::json!(true);
            wallet["wallet_fee_base"] = serde_json::json!("1234567.89");
            wallet["wallet_currency"] = serde_json::json!("2023");
            wallet["private"] = serde_json::json!("COOKIE-TOKEN-ACCOUNT");
            let body = format!("<script>var g_rgWalletInfo = {wallet};</script>");
            let rates = first.market_home.read_rates(&body).unwrap();
            assert!(first.finish(MarketHome, rates, 23).is_some());

            second.listing.evidence.http[0] = ok;
            let rates = second.listing.read_rates(&body).unwrap();
            assert!(second.finish(Listing, rates, 1).is_none());

            third.listing.evidence.http[0] = ok;
            wallet["wallet_publisher_fee_percent_default"] = serde_json::json!(["RATE-PRIVATE"]);
            let body = format!("<script>var g_rgWalletInfo = {wallet};</script>");
            let rejected = third.listing.read_rates(&body).unwrap();
            assert_eq!(rejected.as_ref().err(), Some(&super::WalletFeeReject::InvalidPublisherDefault));
            assert!(third.finish(Listing, rejected, 23).is_none());
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 3); // One bounded aggregate per full quote.
        let home = &events[0];
        assert!(home.contains("source=\"market_home\""));
        let (listing, fallback) = home.split_once(";market_home=").unwrap();
        assert!(listing.contains("no_response"));
        assert!(listing.contains("login_redirect: false"));
        assert!(listing.contains("extraction_stage: \"no_candidate\""));
        assert!(listing.contains("html_structure: WalletHtmlStructure"));
        assert!(listing.contains("shape: NoKnownObject"));
        assert!(!fallback.contains("html_structure:"));
        assert!(!listing.contains("wallet_currency: "));
        for field in [
            "extraction_stage: \"extracted\"", "wallet_fee: \"bool\"", "wallet_currency: \"string\"",
            "currencyid: \"missing\"", "wallet_fee_minimum: \"string\"", "wallet_fee_base: \"string\"",
            "wallet_fee_percent: \"string\"", "wallet_publisher_fee_percent_default: \"string\"",
            "validation_code: \"wallet.validated\"", "currency_match=true",
        ] {
            assert!(fallback.contains(field), "{field}");
        }
        assert!(home.contains("authenticated=true"));
        assert!(events[1].contains("market_home=None"));
        assert!(events[1].contains("currency_match=false"));
        assert!(events[1].contains("quote.currency_mismatch"));
        assert!(events[2].contains("validation_code: \"wallet.publisher_default_invalid\""));
        assert!(events[2].contains("wallet_publisher_fee_percent_default: \"array\""));
        let output = events.join("\n");
        for private in ["attempt=", "BODY-PRIVATE", "COOKIE-TOKEN-ACCOUNT", "RATE-PRIVATE",
            "1234567.89", "2023", "<script>", "g_rgWalletInfo"] {
            assert!(!output.contains(private));
        }
    }

    #[test]
    fn w40_wallet_assignment_skips_references_but_never_invents_rates() {
        let obj = r#"{"wallet_currency":23,"wallet_fee_minimum":1,"wallet_fee_base":0,"wallet_fee_percent":"0.05","wallet_publisher_fee_percent_default":"0.1"}"#;
        let refs = "<script>if (typeof g_rgWalletInfo !== 'undefined') { read(g_rgWalletInfo); } var g_rgWalletInfo = false;";
        assert_eq!(super::wallet_rates(&format!("{refs} var g_rgWalletInfo = {obj};</script>")).unwrap().0, 23);
        assert!(super::wallet_rates(&format!("{refs} other.g_rgWalletInfo = {obj}; other = {obj};</script>")).is_none());
        assert!(super::wallet_rates(&format!("<p>g_rgWalletInfo = {obj};</p>")).is_none());
        assert!(super::wallet_rates(&format!("/* ; var g_rgWalletInfo = {obj}; */")).is_none());
        assert!(super::wallet_rates(&format!("const sample = '; var g_rgWalletInfo = {obj};';")).is_none());
        let wrong = obj.replace("\"wallet_currency\":23", "\"wallet_currency\":23,\"currencyid\":1");
        assert!(super::wallet_rates(&format!("g_rgWalletInfo = {wrong}; g_rgWalletInfo = {obj};")).is_none());
    }

    #[test]
    fn w42a_decimal_wallet_fee_uses_minor_units_only_for_authenticated_matching_wallet() {
        for currency in [23, 24] {
            let body = format!(r#"<script>var g_rgWalletInfo = {{"wallet_fee":1,"wallet_currency":"{currency}","wallet_fee_minimum":"0.01","wallet_fee_base":"0.00","wallet_fee_percent":"0.05","wallet_publisher_fee_percent_default":"0.10"}};</script>"#);
            let evidence = super::checked_wallet_rates(&body);
            let rates = super::quote_wallet_rules(evidence, currency, true).unwrap();
            assert_eq!((rates.minimum, rates.base), (1, 0));
            assert!(super::quote_wallet_rules(evidence, if currency == 23 {24} else {23}, true).is_err());
            assert!(super::quote_wallet_rules(evidence, currency, false).is_err());
            assert!(super::wallet_rates(&body.replace("\"wallet_fee\":1", "\"wallet_fee\":0")).is_none());
            assert!(super::wallet_rates(&body.replace("\"0.00\"", "\"0.009\"")).is_none());
        }
    }

    #[test]
    fn w42a_legacy_minor_values_and_checked_decimal_grammar() {
        use serde_json::json;
        for (v, units) in [(json!(2), 2), (json!("2"), 2), (json!("2.0"), 200),
            (json!("0.9"), 90), (json!("12.34"), 1234), (json!("21474836.47"), 2147483647)] {
            assert_eq!(super::wallet_fee_units(&v), Some(units));
        }
        for v in [json!(-1), json!(0.01), json!(""), json!(".1"), json!("1."),
            json!("0.001"), json!("1.2.3"), json!("-0.01"), json!("+1.00"),
            json!("1e-2"), json!("1,000.00"), json!("NaN"), json!(" 0.01"),
            json!("21474836.48"), json!("999999999999999999999.00"), json!(2147483648u64)] {
            assert_eq!(super::wallet_fee_units(&v), None);
        }
    }

    #[test]
    fn w35_currency_offset_applied_once_without_wraparound() {
        for (raw, expected) in [(23, Some(23)), (2023, Some(23)), (2001, Some(1)),
            (0,None), (-1,None), (2000,None), (4000,None), (4023,None), (i32::MAX,None)] {
            assert_eq!(super::normalized_market_currency(raw), expected);
        }
    }

    #[test]
    fn w35_currency_envelopes_agree_for_wallet_overview_and_market_rows() {
        use serde_json::json;
        let wallet = |tag: &str| format!(r#"g_rgWalletInfo = {{{tag},"wallet_fee_minimum":1,"wallet_fee_base":0,"wallet_fee_percent":0.05,"wallet_publisher_fee_percent_default":0.10}};"#);
        for tag in [r#""wallet_currency":"2023""#, r#""currencyid":2023"#, r#""wallet_currency":23,"currencyid":"2023""#] {
            assert_eq!(super::wallet_rates(&wallet(tag)).unwrap().0, 23);
        }
        for tag in [r#""wallet_currency":23,"currencyid":2001"#, r#""wallet_currency":null,"currencyid":2023"#,
                r#""wallet_currency":2000"#, r#""currencyid":4023"#, r#""wallet_currency":2999"#] {
            assert!(super::wallet_rates(&wallet(tag)).is_none());
        }
        for raw in [json!(23), json!("2023")] {
            let x = json!({"asset":{},"listingid":1,"buy_orderid":2,"currencyid":raw});
            assert_eq!(super::listing(&x, model::ListingStatus::Active).unwrap().currency, 23);
            assert_eq!(super::buy_order(&x).unwrap().currency, 23);
            assert_eq!(super::ssr_buy_order(&x).unwrap().currency, 23);
            assert!(super::matches_request(&json!({"eCurrency":23,"currencyid":raw}), 23));
        }
        for bad in [json!(0), json!(2000), json!("4023"), json!(-1), json!(23.5), json!("23x")] {
            assert_eq!(super::decode_market_currency(Some(&bad)), 0);
            assert!(!super::matches_request(&json!({"eCurrency":23,"currencyid":bad}), 23));
        }
        assert!(!super::matches_request(&json!({"eCurrency":23,"currencyid":2001}), 23));
    }

    #[test]
    fn market_quote_wallet_metadata_requires_currency_and_complete_rates() {
        let raw = r#"var g_rgWalletInfo = {"wallet_currency":"23","wallet_fee_minimum":1,"wallet_fee_base":0,"wallet_fee_percent":"0.05","wallet_publisher_fee_percent_default":"0.10"};"#;
        assert_eq!(super::wallet_rates(raw).unwrap().0, 23);
        for broken in ["wallet_currency", "wallet_fee_base", "wallet_fee_percent"] {
            assert!(super::wallet_rates(&raw.replace(broken, "absent")).is_none());
        }
        assert!(super::wallet_rates(&raw.replace("0.05", "NaN")).is_none());
        assert!(super::wallet_rates("g_rgWalletInfo = null; const more = {};").is_none());
        assert!(!super::matches_request(&serde_json::json!({"eCurrency":1}), 23));
        assert!(!super::matches_request(&serde_json::json!({"currency":4294967319u64}), 23));
        assert!(super::matches_request(&serde_json::json!({"ecurrency":"23"}), 23));
        let x = serde_json::json!({"listingid":1, "asset":{}, "buy_orderid":2});
        assert_eq!(super::buy_order(&x).unwrap().currency, 0);
    }

    fn w42d_wallet_fixture() -> serde_json::Value {
        serde_json::json!({
            "wallet_currency": 23,
            "wallet_fee_minimum": "0.01",
            "wallet_fee_percent": "0.05",
            "wallet_fee_base": "0.02",
            "wallet_publisher_fee_percent_default": "0.10"
        })
    }

    #[test]
    fn w42d_fee_diagnostic_accepts_decimal_and_legacy_shapes() {
        use serde_json::json;
        let decimal = w42d_wallet_fixture();
        let mut legacy = decimal.clone();
        legacy["wallet_fee_minimum"] = json!(1);
        legacy["wallet_fee_base"] = json!("2");
        legacy["wallet_fee_percent"] = json!(0.05);
        legacy["wallet_publisher_fee_percent_default"] = json!(0.10);
        legacy["currencyid"] = json!("2023");
        for wallet in [decimal, legacy] {
            let (currency, rules) = super::validate_wallet_rates(&wallet).unwrap();
            assert_eq!(currency, 23);
            assert_eq!((rules.minimum, rules.base, rules.percent, rules.game_default), (1, 2, 0.05, 0.10));
        }
        let mut explicit_zero = w42d_wallet_fixture();
        explicit_zero["wallet_publisher_fee_percent_default"] = json!(0);
        assert_eq!(super::validate_wallet_rates(&explicit_zero).unwrap().1.game_default, 0.0);
    }

    #[test]
    fn w42d_fee_diagnostic_distinguishes_missing_and_invalid_fields() {
        use super::WalletFeeReject::*;
        use serde_json::json;
        for (key, missing, invalid, values) in [
            ("wallet_fee_minimum", MissingMinimum, InvalidMinimum, vec![json!(null), json!(0.01), json!("0.001")]),
            ("wallet_fee_percent", MissingPercent, InvalidPercent, vec![json!(null), json!("NaN"), json!(-0.01), json!("1.01")]),
            ("wallet_fee_base", MissingBase, InvalidBase, vec![json!(null), json!("21474836.48"), json!("1e-2")]),
            ("wallet_publisher_fee_percent_default", MissingPublisherDefault, InvalidPublisherDefault,
                vec![json!(null), json!(false), json!("NaN"), json!("inf"), json!(1.01), json!("-0.1")]),
        ] {
            let mut wallet = w42d_wallet_fixture();
            wallet.as_object_mut().unwrap().remove(key);
            assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(missing), "{key}");
            for value in values {
                wallet[key] = value;
                assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(invalid), "{key}");
            }
        }
        assert_eq!(MissingPublisherDefault.code(), "wallet.publisher_default_missing");
        assert_eq!(InvalidPublisherDefault.code(), "wallet.publisher_default_invalid");
    }

    #[test]
    fn w42d_fee_diagnostic_preserves_flag_currency_and_first_rejection_order() {
        use super::WalletFeeReject::*;
        use serde_json::json;
        let mut wallet = w42d_wallet_fixture();
        for flag in [json!(true), json!(1), json!("1")] {
            wallet["wallet_fee"] = flag;
            assert!(super::validate_wallet_rates(&wallet).is_ok());
        }
        for (flag, reject) in [
            (json!(false), FeesDisabled), (json!(0), FeesDisabled), (json!("0"), FeesDisabled),
            (json!(null), InvalidFeeFlag), (json!(2), InvalidFeeFlag), (json!("true"), InvalidFeeFlag),
        ] {
            wallet["wallet_fee"] = flag;
            assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(reject));
        }
        wallet["wallet_fee"] = json!(0);
        wallet["currencyid"] = json!(2001);
        wallet["wallet_fee_minimum"] = json!("0.001");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(FeesDisabled));
        wallet.as_object_mut().unwrap().remove("wallet_fee");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(ConflictingCurrency));
        wallet["currencyid"] = json!("2023");
        wallet["wallet_fee_percent"] = json!("NaN");
        wallet["wallet_fee_base"] = json!(-1);
        wallet.as_object_mut().unwrap().remove("wallet_publisher_fee_percent_default");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(InvalidMinimum));
        wallet["wallet_fee_minimum"] = json!("0.01");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(InvalidPercent));
        wallet["wallet_fee_percent"] = json!("0.05");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(InvalidBase));
        wallet["wallet_fee_base"] = json!(0);
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(MissingPublisherDefault));
        for (currency, reject) in [(json!(null), InvalidCurrency), (json!(2000), InvalidCurrency),
            (json!(4023), InvalidCurrency), (json!(999), UnsupportedCurrency)] {
            let mut wallet = w42d_wallet_fixture();
            wallet["wallet_currency"] = currency;
            assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(reject));
        }
        let mut wallet = w42d_wallet_fixture();
        wallet.as_object_mut().unwrap().remove("wallet_currency");
        assert_eq!(super::validate_wallet_rates(&wallet).err(), Some(MissingCurrency));
        wallet["currencyid"] = json!("2023");
        assert_eq!(super::validate_wallet_rates(&wallet).unwrap().0, 23);
    }

    fn n0708_fixture_web() -> std::sync::Arc<super::Web> {
        // No real credentials or requests: the client is never used to send.
        std::sync::Arc::new(super::Web {
            http: crate::http(), me: 42, session_id: "synthetic-session".into(), group_http: None,
        })
    }

    #[test]
    fn n0708_optional_histogram_failure_preserves_only_verified_quote() {
        let rules = model::fees::Rules { minimum: 1, base: 0, percent: 0.05, game_default: 0.1 };
        let verified = super::quote_wallet_rules(Ok((23, rules)), 23, true).unwrap();
        let mut quote = model::MarketPrice { currency: 23, lowest: Some("synthetic-price".into()),
            fee_rules: Some(verified), ..Default::default() };
        let unavailable = || Err::<u32, _>("transport failed");
        assert_eq!(super::optional_histogram(&quote, unavailable()), Ok(None));
        assert_eq!(super::optional_histogram(&quote, Ok::<_, &str>(7)), Ok(Some(7)));
        assert_eq!(quote.fee_rules, Some(rules));
        assert!(quote.lowest_sell.is_none() && quote.highest_buy.is_none());

        // Price only is not a verified fee quote; a fee-only result must
        // still fail rather than inventing a price or enabling a shortcut.
        quote.fee_rules = None;
        assert_eq!(super::optional_histogram(&quote, unavailable()), Err("transport failed"));
        quote.fee_rules = Some(rules);
        quote.lowest = None;
        quote.volume = Some(10);
        assert_eq!(super::optional_histogram(&quote, unavailable()), Err("transport failed"));
        quote.lowest = Some("  ".into());
        assert_eq!(super::optional_histogram(&quote, unavailable()), Err("transport failed"));
        quote.lowest = Some("synthetic-price".into());
        quote.currency = 0;
        assert_eq!(super::optional_histogram(&quote, unavailable()), Err("transport failed"));
    }

    #[tokio::test]
    async fn n0708_one_preview_keeps_first_rejection_and_next_explicit_quote_is_fresh() {
        use std::cell::Cell;
        let cache = super::WebCache::default();
        let old = n0708_fixture_web();
        cache.state.lock().unwrap().cached = Some((old.clone(), std::time::Instant::now()));
        let acquisitions = Cell::new(0);
        let quotes = Cell::new(0);
        let quote_count = &quotes;
        let old_ref = &old;
        let result = super::one_market_price_attempt(
            &cache, Ok(old.clone()), true, false, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                Ok(n0708_fixture_web())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), old_ref));
                Ok(model::MarketPrice { currency: 23, lowest_sell: Some(101), fee_rules: None, ..Default::default() })
            },
        ).await.unwrap();
        assert_eq!(acquisitions.get(), 0);
        assert_eq!(quotes.get(), 1);
        assert_eq!(result.lowest_sell, Some(101));
        assert!(result.fee_rules.is_none());
        {
            let slot = cache.state.lock().unwrap();
            assert!(std::sync::Arc::ptr_eq(&slot.cached.as_ref().unwrap().0, &old));
            assert!(slot.retry_after_quote.as_ref().unwrap().ptr_eq(&std::sync::Arc::downgrade(&old)));
        }

        // Painting/selecting another item and doing its automatic full
        // read does not retire the marked Web or retry the previous quote.
        let automatic = super::one_market_price_attempt(
            &cache, Ok(old.clone()), true, false, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                Err("automatic read must not renew".into())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), old_ref));
                Ok(model::MarketPrice { currency: 23, lowest_sell: Some(150), ..Default::default() })
            },
        ).await.unwrap();
        assert_eq!((acquisitions.get(), quotes.get()), (0, 2));
        assert!(automatic.fee_rules.is_none());
        assert!(std::sync::Arc::ptr_eq(&cache.state.lock().unwrap().cached.as_ref().unwrap().0, &old));

        // Only an independent explicit UI Retry may consume the marker before
        // one quote. No part of the old buyer price survives in the new result.
        let fresh = n0708_fixture_web();
        let rules = model::fees::Rules::default();
        let fresh_ref = &fresh;
        let next = super::one_market_price_attempt(
            &cache, Ok(old.clone()), true, true, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                let mut slot = cache.state.lock().unwrap();
                assert!(slot.cached.is_none() && slot.retry_after_quote.is_none());
                slot.cached = Some((fresh.clone(), std::time::Instant::now()));
                Ok(fresh.clone())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), fresh_ref));
                Ok(model::MarketPrice { currency: 23, lowest_sell: Some(205), fee_rules: Some(rules), ..Default::default() })
            },
        ).await.unwrap();
        assert_eq!((acquisitions.get(), quotes.get()), (1, 3));
        assert_eq!(next.lowest_sell, Some(205));
        assert_eq!(next.fee_rules, Some(rules));
        assert!(result.fee_rules.is_none());
        assert!(std::sync::Arc::ptr_eq(&cache.state.lock().unwrap().cached.as_ref().unwrap().0, &fresh));
    }

    #[tokio::test]
    async fn n0708_session_is_retried_before_quote_and_stale_result_cannot_clear_newer_web() {
        use std::cell::Cell;
        let cache = super::WebCache::default();
        let acquired = n0708_fixture_web();
        let newer = n0708_fixture_web();
        let acquisitions = Cell::new(0);
        let quotes = Cell::new(0);
        let quote_count = &quotes;
        let acquired_ref = &acquired;
        let newer_ref = &newer;
        let cache_ref = &cache;
        let result = super::one_market_price_attempt(
            &cache, Err("synthetic acquisition failed".into()), true, false, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                cache.state.lock().unwrap().cached = Some((acquired.clone(), std::time::Instant::now()));
                Ok(acquired.clone())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), acquired_ref));
                // Interleave a different Web generation, with no network.
                cache_ref.state.lock().unwrap().cached = Some(((*newer_ref).clone(), std::time::Instant::now()));
                Ok(model::MarketPrice { currency: 23, ..Default::default() })
            },
        ).await.unwrap();
        assert!(result.fee_rules.is_none());
        assert_eq!((acquisitions.get(), quotes.get()), (1, 1));
        {
            let slot = cache.state.lock().unwrap();
            assert!(std::sync::Arc::ptr_eq(&slot.cached.as_ref().unwrap().0, &newer));
            assert!(slot.retry_after_quote.is_none());
        }
        // Defense in depth: even a stale old marker cannot retire a newer
        // generation when a user clicks Retry. Rate limiting creates no marker.
        cache.state.lock().unwrap().retry_after_quote = Some(std::sync::Arc::downgrade(&acquired));
        let limited = super::one_market_price_attempt(
            &cache, Ok(newer.clone()), true, true, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                Err("unexpected acquisition".into())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), newer_ref));
                Err("Steam is limiting price requests. Try again in a minute.".into())
            },
        ).await;
        assert!(limited.is_err());
        assert_eq!((acquisitions.get(), quotes.get()), (1, 2));
        assert!(std::sync::Arc::ptr_eq(&cache.state.lock().unwrap().cached.as_ref().unwrap().0, &newer));

        // An accidental Retry bit on a non-full public read cannot consume
        // even a current mark.
        super::mark_web_for_quote_retry(&cache, &newer);
        let public = super::one_market_price_attempt(
            &cache, Ok(newer.clone()), false, true, None,
            || async {
                acquisitions.set(acquisitions.get() + 1);
                Err("unexpected acquisition".into())
            },
            |seen| async move {
                quote_count.set(quote_count.get() + 1);
                assert!(std::sync::Arc::ptr_eq(seen.as_ref().unwrap(), newer_ref));
                Ok(model::MarketPrice { currency: 23, ..Default::default() })
            },
        ).await.unwrap();
        assert!(public.fee_rules.is_none());
        assert_eq!((acquisitions.get(), quotes.get()), (1, 3));
        let slot = cache.state.lock().unwrap();
        assert!(std::sync::Arc::ptr_eq(&slot.cached.as_ref().unwrap().0, &newer));
        assert!(slot.retry_after_quote.as_ref().unwrap().ptr_eq(&std::sync::Arc::downgrade(&newer)));
    }

    #[test]
    fn n0708_synthetic_cookie_success_without_wallet_assignment_keeps_fees_unavailable() {
        use reqwest::cookie::CookieStore;
        use super::{
            WalletExtractStage::NoCandidate, WalletFeeReject::*,
            WalletHttpEvidence::Response, WalletQuoteSource::MarketHome, WalletQuoteTrace,
        };

        // Inspect a fake jar only. No HTTP request, account or live cookie is used.
        let jar = super::build_cookie_jar(42, "fixture-access", "fixture-session");
        let listing = super::listing_url(440, "fixture-item");
        let home = format!("{}/market/", super::COMMUNITY);
        for url in [listing, home] {
            let url = reqwest::Url::parse(&url).unwrap();
            let header = jar.cookies(&url).expect("fixture cookies on Community");
            let names: Vec<_> = header.to_str().unwrap().split(';')
                .filter_map(|pair| pair.trim().split_once('=').map(|(name, _)| name))
                .collect();
            assert_eq!(names.len(), 2);
            assert!(names.contains(&"steamLoginSecure"));
            assert!(names.contains(&"sessionid"));
        }

        // Bind each page to its own route even when Community returns 200.
        // The same official home route may canonicalize its trailing slash.
        let listing = super::listing_url(440, "fixture item + \u{661f}");
        let home = format!("{}/market/", super::COMMUNITY);
        let mut page = super::WalletQuotePage::new(1);
        for (requested, received) in [
            (listing.as_str(), listing.clone()),
            (home.as_str(), home.clone()),
            (home.as_str(), format!("{}/market", super::COMMUNITY)),
        ] {
            assert!(page.require_expected_endpoint(requested, &reqwest::Url::parse(&received).unwrap()).is_ok());
        }
        for (requested, received) in [
            (listing.as_str(), home.clone()),
            (home.as_str(), listing.clone()),
            (listing.as_str(), super::listing_url(570, "fixture item + \u{661f}")),
            (listing.as_str(), super::listing_url(440, "other fixture item")),
            (listing.as_str(), format!("{listing}?currency=1")),
            (home.as_str(), home.replace("https:", "http:")),
            (home.as_str(), home.replace("steamcommunity.com", "store.steampowered.com")),
        ] {
            assert!(page.require_expected_endpoint(requested, &reqwest::Url::parse(&received).unwrap()).is_err());
            assert_eq!(page.evidence.validation_code, Some("quote.page_endpoint_mismatch"));
        }

        // A web context and two successful, non-login responses aren't fee evidence.
        let http_ok = Some(Response { http_status: 200, login_redirect: false });
        let mut quote = WalletQuoteTrace::new(true);
        quote.listing.evidence.http[0] = http_ok;
        assert!(quote.listing.read_rates("<script>const listing = {eCurrency: 23};</script>").is_none());
        assert_eq!(quote.listing.evidence.extraction, Some(NoCandidate));
        quote.market_home.evidence.http[0] = http_ok;
        let rates = quote.market_home.read_rates("<script>const marketReady = true;</script>")
            .unwrap_or(Err(WalletAssignmentUnavailable));
        assert_eq!(quote.market_home.evidence.extraction, Some(NoCandidate));
        assert_eq!(rates.as_ref().err(), Some(&WalletAssignmentUnavailable));
        assert!(quote.finish(MarketHome, rates, 23).is_none());

        // A complete assignment is a positive control, but never crosses the quote currency.
        let mut wallet = w42d_wallet_fixture();
        wallet["currencyid"] = serde_json::json!("2023");
        let valid = format!("<script>var g_rgWalletInfo = {wallet};</script>");
        assert!(super::quote_wallet_rules(super::checked_wallet_rates(&valid), 23, true).is_ok());
        assert_eq!(super::quote_wallet_rules(super::checked_wallet_rates(&valid), 1, true).err(),
            Some(QuoteCurrencyMismatch));
        wallet["currencyid"] = serde_json::json!("2001");
        let conflict = format!("<script>var g_rgWalletInfo = {wallet};</script>");
        assert_eq!(super::checked_wallet_rates(&conflict).err(), Some(ConflictingCurrency));
    }

    #[test]
    fn n0708_listing_fallback_requires_complete_benign_absence() {
        use super::{WalletFeeReject::*, WalletQuoteTrace};
        for body in ["<p>ordinary listing</p>", "<p>inert g_rgWalletInfo text</p>"] {
            assert!(WalletQuoteTrace::new(true).listing_rates(body).is_none());
        }

        let oversized = format!("<p>{}</p>", "x".repeat(super::WALLET_PROBE_BODY_LIMIT));
        let unrecognized = format!(
            r#"<script type="application/json">{{"other":{}}}</script>"#,
            w42d_wallet_fixture()
        );
        for body in [
            "<SCRIPT>const incomplete = true;",
            "<script>var g_rgWalletInfo = {invalid};</script>",
            unrecognized.as_str(),
            oversized.as_str(),
        ] {
            assert_eq!(
                WalletQuoteTrace::new(true).listing_rates(body).and_then(Result::err),
                Some(WalletAssignmentUnavailable)
            );
        }
        assert_eq!(
            WalletQuoteTrace::new(false).listing_rates("<p>ordinary listing</p>").and_then(Result::err),
            Some(Unauthenticated)
        );

        let mut wallet = w42d_wallet_fixture();
        wallet["wallet_fee"] = serde_json::json!(false);
        let disabled = format!("<script>var g_rgWalletInfo = {wallet};</script>");
        assert_eq!(
            WalletQuoteTrace::new(true).listing_rates(&disabled).and_then(Result::err),
            Some(FeesDisabled)
        );
        wallet["wallet_fee"] = serde_json::json!(true);
        let valid = format!("<script>var g_rgWalletInfo = {wallet};</script>");
        let rates = WalletQuoteTrace::new(true).listing_rates(&valid).expect("use the listing wallet");
        assert_eq!(super::quote_wallet_rules(rates, 1, true).err(), Some(QuoteCurrencyMismatch));
    }

    #[test]
    fn w42d_fee_diagnostic_preserves_quote_gates_and_wallet_rejection() {
        use super::WalletFeeReject::*;
        use serde_json::json;
        let wallet = w42d_wallet_fixture();
        let evidence = super::validate_wallet_rates(&wallet);
        assert!(super::quote_wallet_rules(evidence, 23, true).is_ok());
        assert_eq!(super::quote_wallet_rules(evidence, 1, true).err(), Some(QuoteCurrencyMismatch));
        assert_eq!(super::quote_wallet_rules(evidence, 23, false).err(), Some(Unauthenticated));
        assert_eq!(super::checked_wallet_rates("<p>no wallet assignment</p>").err(), Some(WalletAssignmentUnavailable));

        let mut invalid = wallet.clone();
        invalid["wallet_publisher_fee_percent_default"] = json!(null);
        let body = format!("g_rgWalletInfo = {invalid}; g_rgWalletInfo = {wallet};");
        assert_eq!(super::checked_wallet_rates(&body).err(), Some(InvalidPublisherDefault));
        assert!(super::wallet_rates(&body).is_none());
        assert_eq!(super::quote_wallet_rules(super::checked_wallet_rates(&body), 23, true).err(),
            Some(InvalidPublisherDefault));
        assert_eq!(QuoteCurrencyMismatch.code(), "quote.currency_mismatch");
    }

    #[test]
    fn parses_realistic_my_listings_payloads_and_classifies_errors() {
        // 1. Numeric success = 1 with empty listings and empty buy orders.
        let empty = serde_json::json!({
            "success": 1,
            "pagesize": 100,
            "total_count": 0,
            "num_active_listings": 0,
            "listings": [],
            "listings_on_hold": [],
            "listings_to_confirm": [],
            "buy_orders": []
        });
        let p = super::parse_my_listings_page(&empty, true).unwrap();
        assert!(p.active.is_empty() && p.extra.is_empty() && p.buy_orders.is_empty());
        assert_eq!(p.total, 0);

        // 2. Boolean success = true with active listing, confirmation listing, object-map on-hold, and buy order.
        let full = serde_json::json!({
            "success": true,
            "total_count": 1,
            "listings": [{
                "listingid": "445566778899",
                "original_price": 1200,
                "fee": 180,
                "currencyid": 2024,
                "time_created": 1700000000,
                "asset": {
                    "appid": 730,
                    "amount": "1",
                    "name": "AK-47 | Redline (Field-Tested)",
                    "type": "Classified Rifle",
                    "icon_url": "icon1",
                    "name_color": "D2D2D2",
                    "market_hash_name": "AK-47 | Redline (Field-Tested)"
                }
            }],
            "listings_to_confirm": [{
                "listingid": "99887766",
                "price": 500,
                "fee": 75,
                "currencyid": "2024",
                "asset": {
                    "appid": 753,
                    "name": "Trading Card",
                    "market_hash_name": "753-Card"
                }
            }],
            "listings_on_hold": {
                "112233": {
                    "listingid": "112233",
                    "price": 300,
                    "fee": 45,
                    "currencyid": 2001,
                    "asset": {
                        "appid": 440,
                        "name": "Mann Co. Key",
                        "market_hash_name": "Mann Co. Supply Crate Key"
                    }
                }
            },
            "buy_orders": [{
                "buy_orderid": "777001",
                "appid": 730,
                "hash_name": "Operation Bravo Case",
                "price": "4500",
                "wallet_currency": 24,
                "quantity": "2",
                "quantity_remaining": "1",
                "description": {
                    "name": "Operation Bravo Case",
                    "icon_url": "case_icon"
                }
            }]
        });
        let p = super::parse_my_listings_page(&full, true).unwrap();
        assert_eq!(p.active.len(), 1);
        assert_eq!(p.active[0].listing_id, 445566778899);
        assert_eq!(p.active[0].you_receive, 1200);
        assert_eq!(p.active[0].buyer_pays, 1380);
        assert_eq!(p.active[0].currency, 24);
        assert_eq!(p.extra.len(), 2);
        assert_eq!(p.extra[0].status, model::ListingStatus::NeedsConfirmation);
        assert_eq!(p.extra[1].status, model::ListingStatus::OnHold);
        assert_eq!(p.buy_orders.len(), 1);
        assert_eq!(p.buy_orders[0].order_id, 777001);
        assert_eq!(p.buy_orders[0].price, 4500);
        assert_eq!(p.buy_orders[0].remaining, 1);

        // 3. Error classification: HTML login page, 401, 429, and success=false.
        assert!(matches!(
            super::classify_my_listings_response(reqwest::StatusCode::OK, "https://steamcommunity.com/market/mylistings/", "<!DOCTYPE html><html>Sign In</html>"),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::classify_my_listings_response(reqwest::StatusCode::UNAUTHORIZED, "https://steamcommunity.com/market/mylistings/", ""),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::classify_my_listings_response(reqwest::StatusCode::TOO_MANY_REQUESTS, "https://steamcommunity.com/market/mylistings/", ""),
            Err(super::MyListingsError::RateLimited(_))
        ));
        assert!(matches!(
            super::parse_my_listings_page(&serde_json::json!({"success": false, "message": "Market disabled"}), true),
            Err(super::MyListingsError::Other(m)) if m == "Market disabled"
        ));
    }

    #[test]
    fn parses_buy_order_fallbacks_and_market_transaction_history() {
        // Buy order with market_name + currencyid (> 2000) fallback when wallet_currency is omitted.
        let order_json = serde_json::json!({
            "buy_orderid": "888001",
            "appid": 730,
            "hash_name": "AK-47 | Slate (Minimal Wear)",
            "price": "3250",
            "currencyid": "2023",
            "quantity": "3",
            "quantity_remaining": "2",
            "description": {
                "market_name": "AK-47 | 黑曜石 (略有磨损)",
                "icon_url": "slate_icon"
            }
        });
        let order = super::buy_order(&order_json).unwrap();
        assert_eq!(order.order_id, 888001);
        assert_eq!(order.name, "AK-47 | 黑曜石 (略有磨损)");
        assert_eq!(order.currency, 23);
        assert_eq!(order.price, 3250);
        assert_eq!(order.quantity, 3);
        assert_eq!(order.remaining, 2);

        // Market transaction history with Sold, Purchased, Listed, and Cancelled events.
        let history_json = serde_json::json!({
            "success": true,
            "total_count": 4,
            "assets": {
                "730": {
                    "2": {
                        "1001": {
                            "appid": 730,
                            "contextid": "2",
                            "id": "1001",
                            "market_name": "AK-47 | Redline (Field-Tested)",
                            "market_hash_name": "AK-47 | Redline (Field-Tested)",
                            "icon_url": "redline_icon"
                        },
                        "1002": {
                            "appid": 730,
                            "contextid": "2",
                            "id": "1002",
                            "name": "Kilowatt Case",
                            "market_hash_name": "Kilowatt Case",
                            "icon_url": "case_icon"
                        }
                    }
                }
            },
            "events": [
                { "listingid": "501", "purchaseid": "901", "event_type": 3, "time_event": 1700000300 },
                { "listingid": "502", "purchaseid": "902", "event_type": 4, "time_event": 1700000200 },
                { "listingid": "503", "event_type": 1, "time_event": 1700000100 },
                { "listingid": "503", "event_type": 2, "time_event": 1700000150 }
            ],
            "purchases": {
                "501_901": {
                    "listingid": "501",
                    "purchaseid": "901",
                    "paid_amount": 1200,
                    "paid_fee": 180,
                    "currencyid": "2023",
                    "received_amount": 1200,
                    "received_currencyid": "2023",
                    "asset": { "appid": 730, "contextid": "2", "id": "1001", "amount": "1" }
                },
                "502_902": {
                    "listingid": "502",
                    "purchaseid": "902",
                    "paid_amount": 500,
                    "paid_fee": 75,
                    "currencyid": "2023",
                    "asset": { "appid": 730, "contextid": "2", "id": "1002", "amount": "2" }
                }
            },
            "listings": {
                "503": {
                    "listingid": "503",
                    "original_price": 400,
                    "fee": 60,
                    "currencyid": 2001,
                    "asset": { "appid": 730, "contextid": "2", "id": "1002", "amount": "1" }
                }
            }
        });
        let hist = super::parse_market_history_page(&history_json).unwrap();
        assert_eq!(hist.total, 4);
        assert_eq!(hist.entries.len(), 4);
        assert_eq!(hist.entries[0].kind, model::MarketHistoryKind::Sold);
        assert_eq!(hist.entries[0].name, "AK-47 | Redline (Field-Tested)");
        assert_eq!(hist.entries[0].price, 1200);
        assert_eq!(hist.entries[0].currency, 23);

        assert_eq!(hist.entries[1].kind, model::MarketHistoryKind::Purchased);
        assert_eq!(hist.entries[1].name, "Kilowatt Case");
        assert_eq!(hist.entries[1].price, 575);
        assert_eq!(hist.entries[1].amount, 2);
        assert_eq!(hist.entries[1].currency, 23);

        assert_eq!(hist.entries[2].kind, model::MarketHistoryKind::Listed);
        assert_eq!(hist.entries[2].price, 460);
        assert_eq!(hist.entries[2].currency, 1);

        assert_eq!(hist.entries[3].kind, model::MarketHistoryKind::Cancelled);
        assert_eq!(hist.entries[3].price, 460);

        assert!(matches!(
            super::parse_market_history_page(&serde_json::json!({"success": false, "message": "History unavailable"})),
            Err(super::MyListingsError::Other(m)) if m == "History unavailable"
        ));
    }

    #[test]
    fn query_action_params_match_steam_ssr_contract() {
        let active = super::query_my_listings_params(0, 100, "active");
        assert_eq!(active, serde_json::json!([0, 100, { "category": "active", "bGetAllData": true }]));

        let pending = super::query_my_listings_params(100, 100, "pendingconfirmation");
        assert_eq!(pending, serde_json::json!([100, 100, { "category": "pendingconfirmation", "bGetAllData": true }]));

        let onhold = super::query_my_listings_params(0, 100, "onhold");
        assert_eq!(onhold, serde_json::json!([0, 100, { "category": "onhold", "bGetAllData": true }]));

        let orders = super::query_my_buy_orders_params(0, 100);
        assert_eq!(orders, serde_json::json!([0, 100, true]));

        let history = super::query_my_history_params(0, 50);
        assert_eq!(history.as_array().unwrap().len(), 2);
        assert_eq!(history, serde_json::json!([0, 50]));
    }

    #[test]
    fn parses_ssr_my_listings_and_buy_orders_and_classifies_eresult() {
        let active_ssr = serde_json::json!({
            "data": {
                "eResult": 1,
                "cTotal": 2,
                "rgItems": [
                    {
                        "listing": {
                            "listingid": "5566778899",
                            "price": 1000,
                            "steam_fee": 50,
                            "publisher_fee": 100,
                            "currencyid": 2023,
                            "status": 2,
                            "time_created": 1710000000
                        },
                        "description": {
                            "appid": 730,
                            "name": "AK-47 | Slate",
                            "market_name": "AK-47 | 黑曜石 (久经沙场)",
                            "market_hash_name": "AK-47 | Slate (Field-Tested)",
                            "type": "Restricted Rifle",
                            "icon_url": "slate_small",
                            "icon_url_large": "slate_large",
                            "name_color": "D2D2D2"
                        },
                        "asset": {
                            "amount": "2"
                        }
                    },
                    {
                        "listing": {
                            "listingid": "5566778900",
                            "price": 250,
                            "steam_fee": 12,
                            "publisher_fee": 25,
                            "currencyid": "2001",
                            "time_created": 1710000500,
                            "time_finish_hold": 1711200000
                        },
                        "description": {
                            "appid": 753,
                            "name": "Foil Card",
                            "market_hash_name": "753-Foil Card",
                            "icon_url": "",
                            "icon_url_large": "foil_large"
                        }
                    }
                ]
            }
        });
        let page = super::parse_ssr_listings_page(&active_ssr, model::ListingStatus::Active).unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.raw_count, 2);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].listing_id, 5566778899);
        assert_eq!(page.items[0].app_id, 730);
        assert_eq!(page.items[0].name, "AK-47 | 黑曜石 (久经沙场)");
        assert_eq!(page.items[0].game, "Restricted Rifle");
        assert_eq!(page.items[0].icon, "slate_small");
        assert_eq!(page.items[0].name_color.as_deref(), Some("D2D2D2"));
        assert_eq!(page.items[0].you_receive, 1000);
        assert_eq!(page.items[0].buyer_pays, 1150);
        assert_eq!(page.items[0].currency, 23);
        assert_eq!(page.items[0].amount, 2);
        assert_eq!(page.items[0].created, 1710000000);
        assert_eq!(page.items[0].status, model::ListingStatus::Active);
        assert_eq!(page.items[0].market_hash_name, "AK-47 | Slate (Field-Tested)");

        assert_eq!(page.items[1].listing_id, 5566778900);
        assert_eq!(page.items[1].icon, "foil_large");
        assert_eq!(page.items[1].you_receive, 250);
        assert_eq!(page.items[1].buyer_pays, 287);
        assert_eq!(page.items[1].currency, 1);
        assert_eq!(page.items[1].amount, 1);

        // Currency 2000 (invalid offset) decodes to 0 rather than 2000.
        assert_eq!(super::decode_market_currency(Some(&serde_json::json!(2000))), 0);

        let orders_ssr = serde_json::json!({
            "data": {
                "eResult": 1,
                "cTotal": 1,
                "rgItems": [
                    {
                        "order": {
                            "buy_orderid": "9001122",
                            "price": "4200",
                            "currencyid": 2023,
                            "quantity": 3,
                            "quantity_remaining": 2
                        },
                        "description": {
                            "appid": 730,
                            "name": "Kilowatt Case",
                            "market_name": "千瓦武器箱",
                            "market_hash_name": "Kilowatt Case",
                            "icon_url": "kilowatt_icon"
                        }
                    }
                ]
            }
        });
        let bo_page = super::parse_ssr_buy_orders_page(&orders_ssr).unwrap();
        assert_eq!(bo_page.total, 1);
        assert_eq!(bo_page.items.len(), 1);
        assert_eq!(bo_page.items[0].order_id, 9001122);
        assert_eq!(bo_page.items[0].app_id, 730);
        assert_eq!(bo_page.items[0].name, "千瓦武器箱");
        assert_eq!(bo_page.items[0].market_hash_name, "Kilowatt Case");
        assert_eq!(bo_page.items[0].icon, "kilowatt_icon");
        assert_eq!(bo_page.items[0].price, 4200);
        assert_eq!(bo_page.items[0].currency, 23);
        assert_eq!(bo_page.items[0].quantity, 3);
        assert_eq!(bo_page.items[0].remaining, 2);

        // HTTP 401/403 and data.eResult == 21 all classify as Auth so session refreshes & retries.
        let not_logged_on = r#"{"data":{"eResult":21}}"#;
        assert!(matches!(
            super::classify_my_listings_response(
                reqwest::StatusCode::UNAUTHORIZED,
                "https://steamcommunity.com/market/actions?q=QueryMyListings",
                not_logged_on,
            ),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::classify_my_listings_response(
                reqwest::StatusCode::FORBIDDEN,
                "https://steamcommunity.com/market/actions?q=QueryMyListings",
                "{}",
            ),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::classify_my_listings_response(
                reqwest::StatusCode::OK,
                "https://steamcommunity.com/market/actions?q=QueryMyListings",
                not_logged_on,
            ),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::parse_ssr_listings_page(&serde_json::json!({"data": {"eResult": 21}}), model::ListingStatus::Active),
            Err(super::MyListingsError::Auth(_))
        ));
        assert!(matches!(
            super::parse_ssr_buy_orders_page(&serde_json::json!({"data": {"eResult": 84}})),
            Err(super::MyListingsError::RateLimited(_))
        ));
        assert!(matches!(
            super::parse_ssr_listings_page(
                &serde_json::json!({"data": {"eResult": 2, "strError": "Unavailable"}}),
                model::ListingStatus::OnHold,
            ),
            Err(super::MyListingsError::Other(m)) if m == "Unavailable"
        ));
    }

    #[test]
    fn parses_ssr_market_history_envelope() {
        let ssr_history = serde_json::json!({
            "data": {
                "eResult": 1,
                "cTotal": 4,
                "rgItems": [
                    {
                        "event_type": 3,
                        "time_event": 1710000400,
                        "listingid": "601",
                        "purchaseid": "901",
                        "description": {
                            "appid": 730,
                            "market_name": "AK-47 | Redline (Field-Tested)",
                            "market_hash_name": "AK-47 | Redline (Field-Tested)",
                            "icon_url": "redline_icon"
                        },
                        "asset": { "appid": 730, "amount": "1" },
                        "purchase": {
                            "received_amount": 1500,
                            "received_currencyid": 2023,
                            "paid_amount": 1500,
                            "paid_fee": 225,
                            "currencyid": 2023
                        }
                    },
                    {
                        "event": {
                            "event_type": 4,
                            "time_event": 1710000300,
                            "listingid": "602",
                            "purchaseid": "902"
                        },
                        "description": {
                            "appid": 730,
                            "name": "Kilowatt Case",
                            "market_hash_name": "Kilowatt Case",
                            "icon_url": "case_icon"
                        },
                        "asset": { "amount": "3" },
                        "purchase": {
                            "paid_amount": 600,
                            "steam_fee": 30,
                            "publisher_fee": 60,
                            "currencyid": "2023"
                        }
                    },
                    {
                        "event_type": 1,
                        "time_event": 1710000200,
                        "listingid": "603",
                        "description": {
                            "appid": 440,
                            "market_name": "Mann Co. Supply Crate Key",
                            "market_hash_name": "Mann Co. Supply Crate Key",
                            "icon_url_large": "key_large"
                        },
                        "listing": {
                            "listingid": "603",
                            "price": 1700,
                            "steam_fee": 85,
                            "publisher_fee": 170,
                            "currencyid": 2001
                        }
                    },
                    {
                        "event_type": 2,
                        "time_event": 1710000100,
                        "listingid": "603",
                        "description": {
                            "appid": 440,
                            "name": "Mann Co. Supply Crate Key",
                            "market_hash_name": "Mann Co. Supply Crate Key",
                            "icon_url": "key_small"
                        },
                        "listing": {
                            "listingid": "603",
                            "price": 1700,
                            "fee": 255,
                            "currencyid": 2001
                        }
                    }
                ]
            }
        });
        let hist = super::parse_market_history_page(&ssr_history).unwrap();
        assert_eq!(hist.total, 4);
        assert_eq!(hist.entries.len(), 4);

        assert_eq!(hist.entries[0].kind, model::MarketHistoryKind::Sold);
        assert_eq!(hist.entries[0].event_id, "3:601_901");
        assert_eq!(hist.entries[0].name, "AK-47 | Redline (Field-Tested)");
        assert_eq!(hist.entries[0].price, 1500);
        assert_eq!(hist.entries[0].currency, 23);
        assert_eq!(hist.entries[0].time, 1710000400);

        assert_eq!(hist.entries[1].kind, model::MarketHistoryKind::Purchased);
        assert_eq!(hist.entries[1].event_id, "4:602_902");
        assert_eq!(hist.entries[1].price, 690);
        assert_eq!(hist.entries[1].amount, 3);
        assert_eq!(hist.entries[1].currency, 23);

        assert_eq!(hist.entries[2].kind, model::MarketHistoryKind::Listed);
        assert_eq!(hist.entries[2].icon, "key_large");
        assert_eq!(hist.entries[2].price, 1955);
        assert_eq!(hist.entries[2].currency, 1);

        assert_eq!(hist.entries[3].kind, model::MarketHistoryKind::Cancelled);
        assert_eq!(hist.entries[3].price, 1955);
        assert_eq!(hist.entries[3].currency, 1);

        assert!(matches!(
            super::parse_market_history_page(&serde_json::json!({"data": {"eResult": 21}})),
            Err(super::MyListingsError::Auth(_))
        ));
    }

    #[test]
    fn reads_trade_offer_results() {
        let ok = super::trade_result(&serde_json::json!({"tradeofferid": "123456", "needs_mobile_confirmation": true})).unwrap();
        assert_eq!((ok.id, ok.needs_confirmation), (123456, true));
        assert_eq!(super::trade_result(&serde_json::json!({"strError": "You cannot trade with this user (15)"})), Err("You cannot trade with this user (15)".to_string()));
    }

    #[test]
    fn reads_embedded_order_book() {
        let page = r#"<script>x = JSON.parse("{\"queries\":[{\"state\":{\"data\":{\"amtMaxBuyOrder\":null,\"amtMinSellOrder\":3,\"eCurrency\":1,\"cBuyOrders\":0,\"cSellOrders\":51830,\"rgCompactBuyOrders\":[],\"rgCompactSellOrders\":[3,11059,4,25755]},\"x\":1}]}");</script>"#;
        let book = super::embedded(page, r#"{\"amtMaxBuyOrder\""#).unwrap();
        assert_eq!(book["cSellOrders"], 51830);
        assert_eq!(super::ladder(book.get("rgCompactSellOrders")), vec![(3, 11059), (4, 25755)]);
    }


    #[test]
    fn m50q_price_rows_keep_original_pairs_and_reject_phantom_free_rows() {
        use serde_json::json;
        assert_eq!(super::ladder(Some(&json!([1,4, 2,null, 3,7, 9]))), vec![(1,4),(3,7)]);
        assert_eq!(super::ladder(Some(&json!([null,2, 3,4, 0,99, 5,0, "6","1,234", 7,"1,2"]))), vec![(3,4),(6,1234)]);
        assert!(super::ladder(None).is_empty());
        assert!(super::ladder(Some(&json!({}))).is_empty());
        assert!(super::ladder(Some(&json!([0,1,null,3,4]))).is_empty());
        assert_eq!(super::ladder(Some(&json!([1,"18446744073709551615", 2,"18446744073709551616"]))),vec![(1,u64::MAX)]);
    }

    #[test]
    fn m50q_market_overview_uses_only_real_localized_price_and_quantity() {
        use serde_json::json;
        for (currency, raw, formatted) in [
            (1, "$0.01", "$0.01"),
            (23, "\u{00a5} 0.01", "\u{00a5} 0.01"),
            (3, "0,01\u{20ac}", "0,01\u{20ac}"),
            (4, "CHF 0.01", "CHF 0.01"),
        ] {
            let mut out=model::MarketPrice {currency, ..Default::default()};
            super::apply_price_overview(&mut out,&json!({"success":true,"lowest_price":raw,"median_price":raw,"volume":"1,234"}),currency);
            assert_eq!(out.lowest.as_deref(),Some(raw));
            assert_eq!(out.median.as_deref(),Some(raw));
            assert_eq!(out.volume,Some(1234));
            assert_eq!(super::format_market_amount(1,currency).as_deref(),Some(formatted));
            for malformed in ["", "not quoted", "$0.00", "0", "1.234.567?", "NaN", "1\n2"] {
                let mut missing=model::MarketPrice {currency,..Default::default()};
                super::apply_price_overview(&mut missing,&json!({"success":true,"lowest_price":malformed,"median_price":malformed,"volume":"1,2"}),currency);
                assert!(missing.lowest.is_none() && missing.median.is_none() && missing.volume.is_none(), "{currency} {malformed}");
            }
        }
        let mut cny=model::MarketPrice {currency:23,..Default::default()};
        super::apply_price_overview(&mut cny,&json!({"success":1,"lowest_price":"$1.00","median_price":"USD 1.00","volume":0}),23);
        assert!(cny.lowest.is_none() && cny.median.is_none());
        assert_eq!(cny.volume,Some(0)); // known zero quantity is not an absent price
        let mut mismatch=model::MarketPrice {currency:23,..Default::default()};
        super::apply_price_overview(&mut mismatch,&json!({"success":true,"currency":1,"lowest_price":"\u{00a5} 1.00","volume":5}),23);
        assert!(mismatch.lowest.is_none() && mismatch.volume.is_none());
        let mut absent=model::MarketPrice {currency:1,..Default::default()};
        super::apply_price_overview(&mut absent,&json!({"success":true}),1);
        assert!(absent.lowest.is_none() && absent.median.is_none() && absent.volume.is_none());
    }

    #[test]
    fn reads_app_contexts() {
        let page = r#"<script>var g_rgAppContextData = {"753":{"appid":753,"name":"Steam","icon":"https://x/753.jpg","asset_count":12,"rgContexts":{"6":{"asset_count":12,"id":"6","name":"Community"}}},"730":{"appid":730,"name":"Counter-Strike 2","asset_count":40,"rgContexts":{"2":{"asset_count":40,"id":"2","name":"Backpack"}}}};
var g_strInventoryLoadURL = "x";</script>"#;
        let apps = super::parse_app_contexts(page).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].app_id, 730);
        assert_eq!(apps[0].contexts, vec![(2, "Backpack".to_string(), 40)]);
        assert_eq!(apps[1].contexts[0].0, 6);
    }

    #[tokio::test]
    async fn cookies_are_host_only_and_redirects_stay_on_steam() {
        use reqwest::cookie::CookieStore;
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let jar = super::build_cookie_jar(76561198000000001, "tok", "deadbeef");
        for host in super::STEAM_WEB_HOSTS.into_iter().chain([crate::chat_attachments::HOST]) {
            let root: reqwest::Url = format!("https://{host}/market/").parse().unwrap();
            let sub: reqwest::Url = format!("https://evil.{host}/market/").parse().unwrap();
            assert!(jar.cookies(&root).is_some(), "expected cookie on {host}");
            assert!(jar.cookies(&sub).is_none(), "cookie must be host-only, leaked to {sub}");
        }

        for bad in [
            "https://steamcommunity.com.evil.tld/discussions/",
            "https://user@steamcommunity.com/discussions/",
            "http://steamcommunity.com/discussions/",
            "https://steamcommunity.com/app/440/../secret",
            "https://steamcommunity.com/app/440/%2e%2e/secret",
            "https://steamcommunity.com/app/440/%2E./secret",
        ] {
            assert!(super::validate_steam_url(bad, "steamcommunity.com").is_err(), "must reject {bad}");
        }
        assert!(super::validate_steam_url("https://steamcommunity.com/app/440/discussions/", "steamcommunity.com").is_ok());

        // Off-origin redirect from a local server must be blocked by Web.http redirect policy.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: https://steamcommunity.com.evil.tld/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let http = super::build_web_http(jar).unwrap();
        let err = http.get(format!("http://{addr}/start")).send().await.unwrap_err();
        assert!(err.is_redirect(), "expected redirect policy error, got {err}");
        srv.join().unwrap();
    }

    #[test]
    fn merge_ssr_my_listings_survives_partial_section_failures() {
        let active_item = model::MyListing {
            listing_id: 1,
            app_id: 730,
            name: "AK-47 | Redline".into(),
            game: "CS2".into(),
            icon: String::new(),
            name_color: None,
            buyer_pays: 1150,
            you_receive: 1000,
            currency: 1,
            amount: 1,
            created: 1700000000,
            status: model::ListingStatus::Active,
            market_hash_name: "AK-47 | Redline".into(),
        };
        let order = model::BuyOrder {
            order_id: 2,
            app_id: 440,
            name: "Key".into(),
            icon: String::new(),
            price: 200,
            currency: 1,
            quantity: 1,
            remaining: 1,
            market_hash_name: "Key".into(),
        };

        // One failing section (onhold 429) must not blank healthy Active Listings or Buy Orders.
        let (merged, failed) = super::merge_ssr_my_listings_sections(
            Ok(vec![active_item.clone()]),
            Ok(Vec::new()),
            Err(super::MyListingsError::RateLimited("429".into())),
            Ok(vec![order.clone()]),
        )
        .expect("partial success must preserve healthy sections");
        assert_eq!(merged.listings.len(), 1);
        assert_eq!(merged.buy_orders.len(), 1);
        assert_eq!(failed, vec!["onhold"]);

        // Auth failure must still propagate immediately for session refresh.
        let auth_err = super::merge_ssr_my_listings_sections(
            Ok(vec![active_item]),
            Err(super::MyListingsError::Auth("expired".into())),
            Ok(Vec::new()),
            Ok(vec![order]),
        )
        .unwrap_err();
        assert!(matches!(auth_err, super::MyListingsError::Auth(_)));

        // All 4 failing returns an error, prioritizing RateLimited over Other.
        let all_err = super::merge_ssr_my_listings_sections(
            Err(super::MyListingsError::Other("err1".into())),
            Err(super::MyListingsError::RateLimited("429".into())),
            Err(super::MyListingsError::Other("err3".into())),
            Err(super::MyListingsError::Other("err4".into())),
        )
        .unwrap_err();
        assert!(matches!(all_err, super::MyListingsError::RateLimited(_)));
    }

    #[test]
    fn n07_08_market_fee_preview_fails_closed_when_wallet_or_rules_unavailable() {
        use super::{checked_seller_fee_preview as quote, FeeUnavailable::*};
        let r = model::fees::Rules::default();
        assert_eq!(quote(115, None, None, Some(&r)), Err(UnknownCurrency));
        assert_eq!(quote(115, Some(999), None, Some(&r)), Err(UnknownCurrency));
        assert_eq!(quote(115, Some(1), None, None), Err(MissingRules));
        assert_eq!(quote(115, Some(1), Some(f64::NAN), Some(&r)), Err(InvalidRate));
        assert_eq!(quote(115, Some(1), None, Some(&model::fees::Rules { percent: -1.0, ..r })), Err(InvalidRate));
        assert_eq!(quote(115, Some(1), None, Some(&r)).unwrap().total_fee, 15);
        let cache = super::OwnedWebCache::default();
        let worker = cache.0.clone();
        let quote_web = n0708_fixture_web();
        worker.state.lock().unwrap().cached = Some((quote_web.clone(), std::time::Instant::now()));
        super::mark_web_for_quote_retry(&worker, &quote_web);
        drop(cache);
        assert!(!super::retire_web_for_quote_retry(&worker, &quote_web));
        super::mark_web_for_quote_retry(&worker, &quote_web);
        let state = worker.state.lock().unwrap();
        assert!(state.retired && state.cached.is_none() && state.retry_after_quote.is_none());
    }

    #[test]
    fn preview_seller_fees_computes_readonly_steam_and_game_fees() {
        let rules = model::fees::Rules::default();
        let preview = super::preview_seller_fees(115, model::fees::DEFAULT_GAME, &rules);
        assert_eq!(preview.buyer_pays, 115);
        assert_eq!(preview.you_receive, 100);
        assert_eq!(preview.steam_fee, 5);
        assert_eq!(preview.game_fee, 10);
        assert_eq!(preview.total_fee, 15);

        let zero = super::preview_seller_fees(0, model::fees::DEFAULT_GAME, &rules);
        assert_eq!(zero.you_receive, 0);
        assert_eq!(zero.total_fee, 0);

        let below_min = super::preview_seller_fees(2, model::fees::DEFAULT_GAME, &rules);
        assert_eq!(below_min.you_receive, 0);
        assert_eq!(below_min.total_fee, 0);
    }

    #[tokio::test]
    async fn n0708_ssr_no_known_object_recovers_authenticated_inventory_wallet_with_redacted_trace() {
        use std::{fmt, sync::{Arc, Mutex}};
        use tracing::{Event, Metadata, Subscriber, field::{Field, Visit}, span::{Attributes, Id, Record}};
        use super::{WalletHttpEvidence::Response, WalletQuoteSource::*, WalletQuoteTrace};

        struct TraceSink(Arc<Mutex<Vec<String>>>);
        struct Line(String);
        impl Visit for Line {
            fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
                use fmt::Write;
                write!(self.0, "{}={value:?};", field.name()).unwrap();
            }
        }
        impl Subscriber for TraceSink {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn new_span(&self, _: &Attributes<'_>) -> Id { Id::from_u64(1) }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut line = Line(String::new());
                event.record(&mut line);
                self.0.lock().unwrap().push(line.0);
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }

        // Exact QA-AGY002 / QA-DSH104 live Steam React SSR signature:
        // listing (10 scripts) and market_home (9 scripts) both omit g_rgWalletInfo completely.
        let ssr_listing = format!(
            "<!DOCTYPE html><html><head>{}</head><body><div id=\"root\"></div></body></html>",
            "<script>window.__ssr_chunk = 1;</script>".repeat(10)
        );
        let ssr_home = format!(
            "<!DOCTYPE html><html><head>{}</head><body><div id=\"root\"></div></body></html>",
            "<script>window.__market_ssr = 1;</script>".repeat(9)
        );
        // Live /profiles/{me}/inventory/ shape observed in QA-AGY002 & QA-DSH104:
        // currency=number(23), minimum/base/percent/publisher_default=string.
        let inventory_html = concat!(
            "<!DOCTYPE html><html><body><script>",
            "var g_rgWalletInfo = {",
            "\"wallet_currency\":23,",
            "\"wallet_fee\":\"1\",",
            "\"wallet_fee_minimum\":\"1\",",
            "\"wallet_fee_base\":\"0\",",
            "\"wallet_fee_percent\":\"0.05\",",
            "\"wallet_publisher_fee_percent_default\":\"0.10\",",
            "\"wallet_balance\":\"999999-PRIVATE-BAL\",",
            "\"private_cookie\":\"COOKIE-SECRET-TOKEN\"",
            "};",
            "</script></body></html>"
        );

        struct MockFetcher<F>(F);
        impl<F> super::QuotePageFetcher for MockFetcher<F>
        where
            F: FnMut(super::WalletQuoteSource, &mut super::WalletQuotePage) -> Result<String, String>,
        {
            async fn fetch(&mut self, source: super::WalletQuoteSource, page: &mut super::WalletQuotePage) -> Result<String, String> {
                (self.0)(source, page)
            }
        }

        let http_ok = Some(Response { http_status: 200, login_redirect: false });
        let mut quote = WalletQuoteTrace::new(true);
        quote.listing.evidence.http[0] = http_ok;
        let mut visited = Vec::new();
        let mut fetcher = MockFetcher(|src, page: &mut super::WalletQuotePage| {
            visited.push(src);
            page.evidence.http[0] = http_ok;
            Ok(match src {
                MarketHome => ssr_home.clone(),
                Inventory => inventory_html.to_string(),
                Listing => unreachable!(),
            })
        });
        let (source, rates) = super::resolve_quote_wallet(
            &mut quote,
            &ssr_listing,
            Some(76561198000000042),
            &mut fetcher,
        )
        .await;

        assert_eq!(visited, vec![MarketHome, Inventory]);
        assert_eq!(source, Inventory);
        assert_eq!(quote.listing.evidence.html_structure.as_ref().map(|s| s.script_tags), Some(10));
        assert_eq!(quote.market_home.evidence.html_structure.as_ref().map(|s| s.script_tags), Some(9));
        assert_eq!(quote.inventory.evidence.validation_code, Some("wallet.validated"));

        let events = Arc::new(Mutex::new(Vec::new()));
        let rules = tracing::subscriber::with_default(TraceSink(events.clone()), || {
            quote.finish(source, rates, 23)
        })
        .expect("verified inventory wallet must supply CNY fee rules");
        assert_eq!(rules, model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 });

        // Read-only seller fee confirmation preview matches Steam CNY breakdown with zero writes.
        let preview = super::checked_seller_fee_preview(115, Some(23), None, Some(&rules)).unwrap();
        assert_eq!(
            preview,
            super::SellerFeePreview {
                buyer_pays: 115,
                you_receive: 100,
                steam_fee: 5,
                game_fee: 10,
                total_fee: 15,
            }
        );

        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        let log = &events[0];
        assert!(log.contains("source=\"inventory\""));
        assert!(log.contains("currency_match=Some(true)") || log.contains("currency_match=true"));
        assert!(log.contains("reason_code=\"quote.accepted\""));
        assert!(log.contains("inventory=Some(page"));
        assert!(log.contains("validation_code: \"wallet.validated\""));
        for secret in [
            "76561198000000042",
            "999999-PRIVATE-BAL",
            "COOKIE-SECRET-TOKEN",
            "g_rgWalletInfo",
            "__ssr_chunk",
        ] {
            assert!(!log.contains(secret), "redaction violated for {secret}: {log}");
        }
    }

    #[tokio::test]
    async fn n0708_inventory_fallback_is_strictly_gated_and_fails_closed() {
        use super::{WalletFeeReject::*, WalletQuotePage, WalletQuoteSource, WalletQuoteSource::*, WalletQuoteTrace};
        struct MockFetcher<F>(F);
        impl<F> super::QuotePageFetcher for MockFetcher<F>
        where
            F: FnMut(WalletQuoteSource, &mut WalletQuotePage) -> Result<String, String>,
        {
            async fn fetch(&mut self, source: WalletQuoteSource, page: &mut WalletQuotePage) -> Result<String, String> {
                (self.0)(source, page)
            }
        }
        fn mock_fetcher<F: FnMut(WalletQuoteSource, &mut WalletQuotePage) -> Result<String, String>>(f: F) -> MockFetcher<F> {
            MockFetcher(f)
        }
        let benign = "<p>ordinary react ssr page</p><script>const x = 1;</script>";
        let valid_cny = format!("<script>var g_rgWalletInfo = {};</script>", w42d_wallet_fixture());

        // 1. Authoritative listing wallet rejection or ambiguity must NOT touch market_home or inventory.
        let mut disabled_wallet = w42d_wallet_fixture();
        disabled_wallet["wallet_fee"] = serde_json::json!(false);
        let disabled_html = format!("<script>var g_rgWalletInfo = {disabled_wallet};</script>");
        for (listing_body, expected_err) in [
            (disabled_html.as_str(), FeesDisabled),
            ("<script>var g_rgWalletInfo = {bad};</script>", WalletAssignmentUnavailable),
            ("<SCRIPT>const truncated = 1;", WalletAssignmentUnavailable),
        ] {
            let mut quote = WalletQuoteTrace::new(true);
            let mut called = 0usize;
            let mut fetcher = mock_fetcher(|_, _| {
                called += 1;
                Ok(valid_cny.clone())
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, listing_body, Some(42), &mut fetcher).await;
            assert_eq!((src, res.err(), called), (Listing, Some(expected_err), 0));
        }

        // 2. Authoritative or ambiguous Market Home must NOT fall back to inventory.
        let unrecognized_home = format!(
            r#"<script type="application/json">{{"nested":{}}}</script>"#,
            w42d_wallet_fixture()
        );
        let oversized_home = format!("<p>{}</p>", "x".repeat(super::WALLET_PROBE_BODY_LIMIT));
        for (home_body, expected_err) in [
            (disabled_html.as_str(), FeesDisabled),
            ("<script>var g_rgWalletInfo = {bad};</script>", WalletAssignmentUnavailable),
            ("<SCRIPT>const incomplete = true;", WalletAssignmentUnavailable),
            (unrecognized_home.as_str(), WalletAssignmentUnavailable),
            (oversized_home.as_str(), WalletAssignmentUnavailable),
        ] {
            let mut quote = WalletQuoteTrace::new(true);
            let mut visited = Vec::new();
            let mut fetcher = mock_fetcher(|s, _| {
                visited.push(s);
                Ok(home_body.to_string())
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, Some(42), &mut fetcher).await;
            assert_eq!(visited, vec![MarketHome]);
            assert_eq!((src, res.err()), (MarketHome, Some(expected_err)));
        }

        // 3. Market Home transport/HTTP failure must NOT fall back to inventory.
        {
            let mut quote = WalletQuoteTrace::new(true);
            let mut visited = Vec::new();
            let mut fetcher = mock_fetcher(|s, _| {
                visited.push(s);
                Err("Steam answered 503".into())
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, Some(42), &mut fetcher).await;
            assert_eq!(visited, vec![MarketHome]);
            assert_eq!((src, res.err()), (MarketHome, Some(MarketHomeUnavailable)));
        }

        // 4. Unauthenticated session or missing SteamID must NEVER touch inventory.
        {
            let mut quote = WalletQuoteTrace::new(false);
            let mut visited = Vec::new();
            let mut fetcher = mock_fetcher(|s, _| {
                visited.push(s);
                Ok(valid_cny.clone())
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, None, &mut fetcher).await;
            assert!(visited.is_empty());
            assert_eq!((src, res.err()), (Listing, Some(Unauthenticated)));
        }
        {
            let mut quote = WalletQuoteTrace::new(true);
            let mut visited = Vec::new();
            let mut fetcher = mock_fetcher(|s, _| {
                visited.push(s);
                Ok(benign.to_string())
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, None, &mut fetcher).await;
            assert_eq!(visited, vec![MarketHome]);
            assert_eq!((src, res.err()), (MarketHome, Some(Unauthenticated)));
        }

        // 5. Inventory HTTP error, absence, or currency mismatch all fail closed.
        {
            let mut quote = WalletQuoteTrace::new(true);
            let mut fetcher = mock_fetcher(|s, _| match s {
                MarketHome => Ok(benign.to_string()),
                Inventory => Err("Steam answered 429".into()),
                Listing => unreachable!(),
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, Some(42), &mut fetcher).await;
            assert_eq!((src, res.err()), (Inventory, Some(InventoryUnavailable)));
            assert!(quote.finish(src, res, 23).is_none());
        }
        {
            let mut quote = WalletQuoteTrace::new(true);
            let mut fetcher = mock_fetcher(|_, _| Ok(benign.to_string()));
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, Some(42), &mut fetcher).await;
            assert_eq!((src, res.err()), (Inventory, Some(WalletAssignmentUnavailable)));
            assert!(quote.finish(src, res, 23).is_none());
        }
        {
            let mut quote = WalletQuoteTrace::new(true);
            let mut fetcher = mock_fetcher(|s, _| match s {
                MarketHome => Ok(benign.to_string()),
                Inventory => Ok(valid_cny.clone()),
                Listing => unreachable!(),
            });
            let (src, res) = super::resolve_quote_wallet(&mut quote, benign, Some(42), &mut fetcher).await;
            assert_eq!(src, Inventory);
            // CNY wallet from inventory must NEVER authorize a USD (1) quote.
            assert_eq!(super::quote_wallet_rules(res, 1, true).err(), Some(QuoteCurrencyMismatch));
            assert!(quote.finish(src, res, 1).is_none());
        }
    }

    #[test]
    fn n0708_inventory_endpoint_binding_allows_canonical_and_vanity_and_rejects_mismatches() {
        let inv = super::profile_inventory_url(76561198000000042);
        let mut page = super::WalletQuotePage::new(9);

        for accepted in [
            inv.clone(),
            format!("{}/profiles/76561198000000042/inventory", super::COMMUNITY),
            format!("{}/id/alice_test-01/inventory/", super::COMMUNITY),
            format!("{}/id/alice_test-01/inventory", super::COMMUNITY),
        ] {
            let url = reqwest::Url::parse(&accepted).unwrap();
            assert!(page.require_expected_endpoint(&inv, &url).is_ok(), "must accept {accepted}");
        }

        for rejected in [
            format!("{}/profiles/76561198000000099/inventory/", super::COMMUNITY),
            format!("{}/market/", super::COMMUNITY),
            format!("{}/id/alice_test-01/", super::COMMUNITY),
            format!("{}/id//inventory/", super::COMMUNITY),
            format!("{}/id/a/b/inventory/", super::COMMUNITY),
            format!("{}/id/alice_test-01/inventory//", super::COMMUNITY),
            format!("{}/id/login/inventory/", super::COMMUNITY),
            format!("{}/id/Login/inventory/", super::COMMUNITY),
            format!("{}/id/%2e%2e/inventory/", super::COMMUNITY),
            format!("{}/id/alice_test-01/inventory/?tab=730", super::COMMUNITY),
            format!("{}/id/alice_test-01/inventory/#753", super::COMMUNITY),
            format!("{inv}?l=schinese"),
            inv.replace("https:", "http:"),
            inv.replace("steamcommunity.com", "store.steampowered.com"),
        ] {
            let url = reqwest::Url::parse(&rejected).unwrap();
            assert!(page.require_expected_endpoint(&inv, &url).is_err(), "must reject {rejected}");
            assert_eq!(page.evidence.validation_code, Some("quote.page_endpoint_mismatch"));
        }

        // Listing and Market Home requests must still reject inventory vanity paths.
        let listing = super::listing_url(753, "424840-Little Nightmares Booster Pack");
        let home = format!("{}/market/", super::COMMUNITY);
        let vanity_inv = reqwest::Url::parse(&format!("{}/id/alice/inventory/", super::COMMUNITY)).unwrap();
        assert!(page.require_expected_endpoint(&listing, &vanity_inv).is_err());
        assert!(page.require_expected_endpoint(&home, &vanity_inv).is_err());
    }

    #[test]
    fn n0708_quote_hardening_covers_block_assignment_overview_bid_only_country_and_multi_currency_fees() {
        use serde_json::json;

        // 1. Block-terminated assignment `{ var g_rgWalletInfo = {...} }` is accepted, while expressions fail.
        let obj = w42d_wallet_fixture();
        let in_block = format!("<script>if (true) {{ var g_rgWalletInfo = {obj} }}</script>");
        assert_eq!(super::wallet_rates(&in_block).unwrap().0, 23);
        assert_eq!(
            super::wallet_assignment("var g_rgWalletInfo = {} + 1;").err(),
            Some(super::WalletExtractStage::TailBoundary)
        );

        // 2. priceoverview accepts numeric success=1 as well as bool success=true and ignores blank strings.
        let mut out = model::MarketPrice { currency: 23, ..Default::default() };
        super::apply_price_overview(
            &mut out,
            &json!({"success": 1, "lowest_price": "¥ 1.15", "median_price": "   ", "volume": "1,234"}),
            23,
        );
        assert_eq!(out.lowest.as_deref(), Some("¥ 1.15"));
        assert_eq!(out.median, None);
        assert_eq!(out.volume, Some(1234));

        // Contradictory currency in priceoverview is ignored.
        let mut mismatch = model::MarketPrice { currency: 23, ..Default::default() };
        super::apply_price_overview(
            &mut mismatch,
            &json!({"success": true, "currency": 1, "lowest_price": "$1.00", "volume": "5"}),
            23,
        );
        assert!(mismatch.lowest.is_none() && mismatch.volume.is_none());

        // 3. Bid-only verified items count as active market quotes, while empty/fee-only quotes do not.
        let rules = model::fees::Rules::default();
        let fee_only = model::MarketPrice { currency: 23, fee_rules: Some(rules), ..Default::default() };
        assert!(!super::has_market_activity(&fee_only));
        let bid_only = model::MarketPrice {
            currency: 23,
            highest_buy: Some(120),
            fee_rules: Some(rules),
            ..Default::default()
        };
        assert!(super::has_market_activity(&bid_only));

        // 4. Blank country falls back to currency country rather than sending empty query value.
        assert_eq!(super::quote_country("cn", 23), "CN");
        assert_eq!(super::quote_country("  ", 23), "CN");
        assert_eq!(super::quote_country("", 37), "KZ");
        assert_eq!(super::quote_country("", 999), "US");

        // 5. embedded() handles \r whitespace, \\r inside JSON strings, and rejects truncated \u escape.
        let with_cr = r#"<script>x = JSON.parse("{\"amtMaxBuyOrder\":100,\r\n\"note\":\"a\\rb\"}");</script>"#;
        let parsed = super::embedded(with_cr, r#"{\"amtMaxBuyOrder\""#).unwrap();
        assert_eq!(parsed["amtMaxBuyOrder"], 100);
        assert_eq!(parsed["note"], "a\rb");
        let bad_u = r#"<script>x = JSON.parse("{\"amtMaxBuyOrder\":1,\"bad\":\"\u12");</script>"#;
        assert!(super::embedded(bad_u, r#"{\"amtMaxBuyOrder\""#).is_none());

        // 6. Multi-currency fee confirmation preview (USD, CNY, INR, KZT min=400, 0% game fee, gap cent).
        let kzt = model::fees::Rules { minimum: 400, percent: 0.05, base: 0, game_default: 0.10 };
        let kzt_q = super::checked_seller_fee_preview(2900, Some(37), None, Some(&kzt)).unwrap();
        assert_eq!((kzt_q.buyer_pays, kzt_q.you_receive, kzt_q.steam_fee, kzt_q.game_fee), (2900, 2100, 400, 400));

        let zero_game = super::checked_seller_fee_preview(105, Some(24), Some(0.0), Some(&rules)).unwrap();
        assert_eq!((zero_game.buyer_pays, zero_game.you_receive, zero_game.steam_fee, zero_game.game_fee), (105, 100, 5, 0));

        // Gap cent (buyer_pays=22 -> max receive=19 with buyer_pays=21, steam=1, game=1).
        let gap = super::checked_seller_fee_preview(22, Some(1), None, Some(&rules)).unwrap();
        assert_eq!((gap.buyer_pays, gap.you_receive, gap.steam_fee, gap.game_fee), (21, 19, 1, 1));
        assert_eq!(super::checked_seller_fee_preview(0, Some(23), None, Some(&rules)), Err(super::FeeUnavailable::InvalidAmount));
        assert_eq!(super::checked_seller_fee_preview(i32::MAX as u64 + 1, Some(23), None, Some(&rules)), Err(super::FeeUnavailable::InvalidAmount));
    }

    #[test]
    fn n0708_cny_usd_currency_formatting_and_zero_balance_boundaries() {
        // USD (wallet 1 & market 2001) and CNY (wallet 23 & market 2023) formatting.
        for usd in [1, 2001] {
            assert_eq!(super::format_market_money(0, usd).as_deref(), Some("$0.00"));
            assert_eq!(super::format_market_money(1, usd).as_deref(), Some("$0.01"));
            assert_eq!(super::format_market_money(3, usd).as_deref(), Some("$0.03"));
            assert_eq!(super::format_market_money(115, usd).as_deref(), Some("$1.15"));
            assert_eq!(super::format_market_money(123_456, usd).as_deref(), Some("$1,234.56"));
            assert_eq!(super::format_market_money(-1, usd).as_deref(), Some("-$0.01"));
            assert_eq!(super::format_market_money(-123_456, usd).as_deref(), Some("-$1,234.56"));
            assert_eq!(super::format_market_money(i64::MIN, usd).as_deref(), Some("-$92,233,720,368,547,758.08"));
            assert_eq!(super::format_market_amount(0, usd).as_deref(), Some("$0.00"));
            assert_eq!(super::format_market_amount(u64::MAX, usd).as_deref(), Some("$184,467,440,737,095,516.15"));
        }
        for cny in [23, 2023] {
            assert_eq!(super::format_market_money(0, cny).as_deref(), Some("¥ 0.00"));
            assert_eq!(super::format_market_money(1, cny).as_deref(), Some("¥ 0.01"));
            assert_eq!(super::format_market_money(3, cny).as_deref(), Some("¥ 0.03"));
            assert_eq!(super::format_market_money(115, cny).as_deref(), Some("¥ 1.15"));
            assert_eq!(super::format_market_money(123_456, cny).as_deref(), Some("¥ 1,234.56"));
            assert_eq!(super::format_market_money(-1, cny).as_deref(), Some("-¥ 0.01"));
            assert_eq!(super::format_market_money(-123_456, cny).as_deref(), Some("-¥ 1,234.56"));
            assert_eq!(super::format_market_amount(0, cny).as_deref(), Some("¥ 0.00"));
            assert_eq!(super::format_market_amount(u64::MAX, cny).as_deref(), Some("¥ 184,467,440,737,095,516.15"));
        }

        // Unknown / malformed / double-offset currency codes MUST NOT silently format as USD.
        for bad in [0, -1, 999, 2000, 4001, 4023, i32::MIN, i32::MAX] {
            assert_eq!(super::format_market_money(0, bad), None, "bad currency {bad}");
            assert_eq!(super::format_market_money(115, bad), None, "bad currency {bad}");
            assert_eq!(super::format_market_amount(115, bad), None, "bad currency {bad}");
        }

        // Zero-balance active CNY & USD wallets still yield valid market fee rules for selling.
        for (currency, balance) in [
            (23, serde_json::json!(0)),
            (23, serde_json::json!("0")),
            (23, serde_json::json!("0.00")),
            (1, serde_json::json!(0)),
            (1, serde_json::json!("0.00")),
        ] {
            let wallet = serde_json::json!({
                "wallet_currency": currency,
                "wallet_balance": balance,
                "wallet_delayed_balance": "0",
                "wallet_fee": 1,
                "wallet_fee_minimum": "0.01",
                "wallet_fee_base": "0.00",
                "wallet_fee_percent": "0.05",
                "wallet_publisher_fee_percent_default": "0.10"
            });
            let (parsed_cur, rules) = super::validate_wallet_rates(&wallet).unwrap();
            assert_eq!(parsed_cur, currency);
            assert_eq!(rules, model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 });
            let preview = super::checked_seller_fee_preview(3, Some(parsed_cur), None, Some(&rules)).unwrap();
            assert_eq!((preview.buyer_pays, preview.you_receive, preview.steam_fee, preview.game_fee), (3, 1, 1, 1));
        }

        // Unactivated zero-balance wallet (wallet_fee: 0 or currency: 0) fails closed.
        let unactivated = serde_json::json!({
            "wallet_currency": 0,
            "wallet_balance": 0,
            "wallet_fee": 0,
            "wallet_fee_minimum": 1,
            "wallet_fee_base": 0,
            "wallet_fee_percent": "0.05",
            "wallet_publisher_fee_percent_default": "0.10"
        });
        assert_eq!(super::validate_wallet_rates(&unactivated).err(), Some(super::WalletFeeReject::FeesDisabled));
        let mut zero_cur = unactivated.clone();
        zero_cur["wallet_fee"] = serde_json::json!(1);
        assert_eq!(super::validate_wallet_rates(&zero_cur).err(), Some(super::WalletFeeReject::InvalidCurrency));
    }

    #[test]
    fn n0708_exact_minor_unit_fee_rounding_minimum_floors_and_overflow_guards() {
        use super::{
            buyer_pays_exact, checked_buyer_fee_preview, checked_seller_fee_preview,
            preview_seller_fees, split_fees_exact, FeeUnavailable::*, SellerFeePreview,
        };

        // 1. Exact decimal minor-unit rounding fixes IEEE-754 binary-float underflow cases
        //    where (amount as f64 * rate).floor() loses 1 minor unit:
        //    60 * 0.15 = 8.999999999999998 (f64) vs 9 (exact)
        //    120 * 0.15 = 17.999999999999996 (f64) vs 18 (exact)
        //    100 * 0.29 = 28.999999999999996 (f64) vs 29 (exact)
        //    700 * 0.03 = 20.999999999999996 (f64) vs 21 (exact)
        //    100 * 0.58 = 57.99999999999999  (f64) vs 58 (exact)
        let r15 = model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.15 };
        assert_eq!(split_fees_exact(60, 0.15, &r15), Some((3, 9)));
        assert_eq!(buyer_pays_exact(60, 0.15, &r15), Some(72));
        assert_eq!(
            checked_seller_fee_preview(72, Some(23), Some(0.15), Some(&r15)).unwrap(),
            SellerFeePreview { buyer_pays: 72, you_receive: 60, steam_fee: 3, game_fee: 9, total_fee: 12 }
        );
        assert_eq!(split_fees_exact(120, 0.15, &r15), Some((6, 18)));
        assert_eq!(buyer_pays_exact(120, 0.15, &r15), Some(144));

        let r29 = model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.29 };
        assert_eq!(split_fees_exact(100, 0.29, &r29), Some((5, 29)));
        assert_eq!(buyer_pays_exact(100, 0.29, &r29), Some(134));

        let r03 = model::fees::Rules { minimum: 1, percent: 0.03, base: 0, game_default: 0.10 };
        assert_eq!(split_fees_exact(700, 0.10, &r03), Some((21, 70)));
        assert_eq!(buyer_pays_exact(700, 0.10, &r03), Some(791));

        let r58 = model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.58 };
        assert_eq!(split_fees_exact(100, 0.58, &r58), Some((5, 58)));

        // Large values beyond f64 53-bit significand remain exact without precision drift.
        let std_rules = model::fees::Rules::default();
        assert_eq!(split_fees_exact(u64::MAX, 0.10, &std_rules), Some((922_337_203_685_477_580, 1_844_674_407_370_955_161)));
        assert_eq!(buyer_pays_exact(u64::MAX, 0.10, &std_rules), None);

        // 2. Minimum 1-unit fee floor even if rules.minimum == 0 when percentage rates are positive.
        let zero_min = model::fees::Rules { minimum: 0, percent: 0.05, base: 0, game_default: 0.10 };
        assert_eq!(split_fees_exact(1, 0.10, &zero_min), Some((1, 1)));
        assert_eq!(buyer_pays_exact(1, 0.10, &zero_min), Some(3));
        assert_eq!(checked_seller_fee_preview(2, Some(1), None, Some(&zero_min)), Err(InvalidAmount));
        assert_eq!(
            checked_seller_fee_preview(3, Some(1), None, Some(&zero_min)).unwrap(),
            SellerFeePreview { buyer_pays: 3, you_receive: 1, steam_fee: 1, game_fee: 1, total_fee: 2 }
        );
        // Zero fee rates with zero minimum produce zero fees.
        let truly_zero = model::fees::Rules { minimum: 0, percent: 0.0, base: 0, game_default: 0.0 };
        assert_eq!(split_fees_exact(1, 0.0, &truly_zero), Some((0, 0)));
        assert_eq!(
            checked_seller_fee_preview(1, Some(1), Some(0.0), Some(&truly_zero)).unwrap(),
            SellerFeePreview { buyer_pays: 1, you_receive: 1, steam_fee: 0, game_fee: 0, total_fee: 0 }
        );

        // 3. Negative, -0.0, NaN, Infinity, >1.0, and overflow guards never panic or hang.
        for bad_rate in [-0.0, -0.01, -1.0, 1.0001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(split_fees_exact(100, bad_rate, &std_rules), None);
            assert_eq!(checked_seller_fee_preview(115, Some(1), Some(bad_rate), Some(&std_rules)), Err(InvalidRate));
            assert_eq!(checked_buyer_fee_preview(100, Some(1), Some(bad_rate), Some(&std_rules)), Err(InvalidRate));
            let p = preview_seller_fees(115, bad_rate, &std_rules);
            assert_eq!(p, SellerFeePreview { buyer_pays: 0, you_receive: 0, steam_fee: 0, game_fee: 0, total_fee: 0 });
            let mut bad_wallet = w42d_wallet_fixture();
            bad_wallet["wallet_fee_percent"] = serde_json::json!(format!("{bad_rate}"));
            assert_eq!(super::validate_wallet_rates(&bad_wallet).err(), Some(super::WalletFeeReject::InvalidPercent));
        }

        // u64::MAX / i32::MAX overflow guards in preview_seller_fees and checked_* previews.
        let huge_base = model::fees::Rules { minimum: 1, percent: 0.05, base: u64::MAX, game_default: 0.10 };
        assert_eq!(split_fees_exact(1, 0.10, &huge_base), None);
        assert_eq!(buyer_pays_exact(1, 0.10, &huge_base), None);
        let p_huge = preview_seller_fees(u64::MAX, 0.10, &huge_base);
        assert_eq!(p_huge.you_receive, 0);
        assert_eq!(p_huge.total_fee, 0);

        let p_max = preview_seller_fees(u64::MAX, 0.10, &std_rules);
        assert!(p_max.you_receive > 0);
        assert_eq!(p_max.buyer_pays, p_max.you_receive + p_max.total_fee);
        assert_eq!(p_max.total_fee, p_max.steam_fee + p_max.game_fee);
        assert!(buyer_pays_exact(p_max.you_receive + 1, 0.10, &std_rules).is_none());

        // Wire i32::MAX ceiling enforced on both forward and inverse checked previews.
        assert_eq!(checked_buyer_fee_preview(0, Some(23), None, Some(&std_rules)), Err(InvalidAmount));
        assert_eq!(checked_buyer_fee_preview(i32::MAX as u64, Some(23), None, Some(&std_rules)), Err(InvalidAmount));
        let max_valid_seller = checked_seller_fee_preview(i32::MAX as u64, Some(23), None, Some(&std_rules)).unwrap();
        assert!(max_valid_seller.buyer_pays <= i32::MAX as u64);
        assert_eq!(
            checked_buyer_fee_preview(max_valid_seller.you_receive, Some(23), None, Some(&std_rules)),
            Ok(max_valid_seller)
        );
        assert_eq!(
            checked_buyer_fee_preview(max_valid_seller.you_receive + 1, Some(23), None, Some(&std_rules)),
            Err(InvalidAmount)
        );
    }

    #[test]
    fn n0708_buyer_pays_and_seller_receives_inverse_consistency_across_currencies() {
        use super::{
            buyer_pays_exact, checked_buyer_fee_preview, checked_seller_fee_preview,
            preview_seller_fees,
        };
        let configs = [
            (1, model::fees::Rules::default(), None), // USD 5% + 10%, min 1
            (23, model::fees::Rules::default(), None), // CNY 5% + 10%, min 1
            (23, model::fees::Rules { minimum: 1, percent: 0.05, base: 2, game_default: 0.15 }, Some(0.15)), // CNY 5% + 15% + base 2
            (24, model::fees::Rules::default(), Some(0.0)), // INR 5% + 0% game fee
            (37, model::fees::Rules { minimum: 400, percent: 0.05, base: 0, game_default: 0.10 }, None), // KZT min 400
        ];

        for (currency, rules, item_rate) in configs {
            let game = item_rate.unwrap_or(rules.game_default);
            // 1. Forward -> Inverse round-trip: strictly injective for every seller receive amount.
            for receive in 1_u64..=1_500 {
                let fwd = checked_buyer_fee_preview(receive, Some(currency), item_rate, Some(&rules)).unwrap();
                assert_eq!(fwd.you_receive, receive);
                assert_eq!(fwd.total_fee, fwd.steam_fee + fwd.game_fee);
                assert_eq!(fwd.buyer_pays, fwd.you_receive + fwd.total_fee);

                let inv = checked_seller_fee_preview(fwd.buyer_pays, Some(currency), item_rate, Some(&rules)).unwrap();
                assert_eq!(inv, fwd, "round-trip mismatch currency={currency} receive={receive}");

                let unchecked = preview_seller_fees(fwd.buyer_pays, game, &rules);
                assert_eq!(unchecked, fwd, "preview_seller_fees mismatch currency={currency} receive={receive}");
            }

            // 2. Inverse -> Forward maximality & idempotence across all buyer amounts (including gap cents).
            let min_buyer = buyer_pays_exact(1, game, &rules).unwrap();
            for target_buyer in 1_u64..=min_buyer.saturating_add(800) {
                let checked = checked_seller_fee_preview(target_buyer, Some(currency), item_rate, Some(&rules));
                let unchecked = preview_seller_fees(target_buyer, game, &rules);
                if target_buyer < min_buyer {
                    assert_eq!(checked, Err(super::FeeUnavailable::InvalidAmount));
                    assert_eq!(unchecked.you_receive, 0);
                    assert_eq!(unchecked.total_fee, 0);
                } else {
                    let p = checked.unwrap();
                    assert_eq!(unchecked, p);
                    assert!(p.you_receive >= 1);
                    assert!(p.buyer_pays <= target_buyer);
                    assert_eq!(p.total_fee, p.steam_fee + p.game_fee);
                    assert_eq!(p.buyer_pays, p.you_receive + p.total_fee);
                    let next_buyer = buyer_pays_exact(p.you_receive + 1, game, &rules).unwrap();
                    assert!(next_buyer > target_buyer, "not maximal at target={target_buyer}");
                    // Re-running inverse on the snapped buyer_pays is idempotent.
                    assert_eq!(
                        checked_seller_fee_preview(p.buyer_pays, Some(currency), item_rate, Some(&rules)).unwrap(),
                        p
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn n0708_sell_guards_and_legacy_fee_fallbacks() {
        let web = n0708_fixture_web();
        // Zero price, overflow price, zero amount, and anonymous session fail closed before HTTP.
        assert!(super::sell(&web, 440, 2, 1, 1, 0).await.is_err());
        assert!(super::sell(&web, 440, 2, 1, 1, i32::MAX as u64 + 1).await.is_err());
        assert!(super::sell(&web, 440, 2, 1, 0, 100).await.is_err());
        assert!(super::sell(&super::Web::anonymous(), 440, 2, 1, 1, 100).await.is_err());

        // Legacy listing without `fee` sums `steam_fee` + `publisher_fee` and trims comma numbers.
        let legacy = serde_json::json!({
            "listingid": " 12345 ",
            "original_price": "1,000",
            "steam_fee": "50",
            "publisher_fee": "100",
            "currencyid": "2023",
            "asset": { "appid": 730, "name": "Key", "market_hash_name": "Key" }
        });
        let row = super::listing(&legacy, model::ListingStatus::Active).unwrap();
        assert_eq!(row.listing_id, 12345);
        assert_eq!(row.you_receive, 1000);
        assert_eq!(row.buyer_pays, 1150);
        assert_eq!(row.currency, 23);

        // Legacy history purchase falls back to steam_fee + publisher_fee when paid_fee is absent.
        let hist = super::parse_market_history_page(&serde_json::json!({
            "success": true,
            "total_count": 1,
            "events": [{ "listingid": "10", "purchaseid": "20", "event_type": 4, "time_event": 1700000000 }],
            "purchases": {
                "10_20": {
                    "paid_amount": 1000,
                    "steam_fee": 50,
                    "publisher_fee": 100,
                    "currencyid": 2023,
                    "asset": { "appid": 730, "contextid": "2", "id": "1", "amount": "1" }
                }
            }
        }))
        .unwrap();
        assert_eq!(hist.entries.len(), 1);
        assert_eq!(hist.entries[0].price, 1150);
        assert_eq!(hist.entries[0].currency, 23);

        // Zero app / context / asset identifiers fail closed before HTTP.
        assert!(super::sell(&web, 0, 2, 1, 1, 100).await.is_err());
        assert!(super::sell(&web, 440, 0, 1, 1, 100).await.is_err());
        assert!(super::sell(&web, 440, 2, 0, 1, 100).await.is_err());
    }

    #[test]
    fn n07_08_parse_market_money_round_trips_all_currencies_and_rejects_anomalies() {
        let known_codes = [1, 2, 3, 4, 5, 6, 7, 8, 17, 18, 20, 21, 23, 24, 37];
        let samples = [0_u64, 1, 3, 10, 99, 100, 115, 1_000, 123_456, 100_000_000, u64::MAX];

        // 1. Exact round-trip across all 15 known Steam currencies (both wallet and 2000+ market codes) up to u64::MAX.
        for code in known_codes {
            for &amount in &samples {
                let formatted = super::format_market_amount(amount, code).unwrap();
                assert_eq!(
                    super::parse_market_money(&formatted, code),
                    Some(amount),
                    "round-trip failed for currency={code} amount={amount} formatted={formatted:?}"
                );
                assert_eq!(
                    super::parse_market_money(&formatted, code + 2000),
                    Some(amount),
                    "market-code round-trip failed for currency={} formatted={formatted:?}",
                    code + 2000
                );
            }
        }

        // 2. Real-world Steam formatting variants (1-digit fraction, whole-unit `--`, Indian grouping, bare numeric).
        assert_eq!(super::parse_market_money("$1.5", 1), Some(150));
        assert_eq!(super::parse_market_money("¥ 0.5", 23), Some(50));
        assert_eq!(super::parse_market_money("12,--€", 3), Some(1200));
        assert_eq!(super::parse_market_money("1 234,--€", 3), Some(123_400));
        assert_eq!(super::parse_market_money("1.234€", 3), Some(123_400)); // dot is thousands mark in EUR
        assert_eq!(super::parse_market_money("₹ 1,23,456.50", 24), Some(12_345_650)); // Indian grouping
        assert_eq!(super::parse_market_money("CHF 1'234.56", 4), Some(123_456));
        assert_eq!(super::parse_market_money("R$ 1.234,56", 7), Some(123_456));
        assert_eq!(super::parse_market_money("12.50 руб.", 5), None); // RUB uses comma decimal
        assert_eq!(super::parse_market_money("12,50 руб.", 5), Some(1250));
        assert_eq!(super::parse_market_money("12.34", 1), Some(1234));
        assert_eq!(super::parse_market_money("12,34", 3), Some(1234));

        // 3. Mismatched currency symbols, unknown currency codes, and malformed anomalies fail closed.
        assert_eq!(super::parse_market_money("$1.15", 23), None); // USD symbol under CNY
        assert_eq!(super::parse_market_money("1,15€", 1), None); // EUR symbol under USD
        assert_eq!(super::parse_market_money("CDN$ 1.00", 1), None); // CAD symbol under USD
        assert_eq!(super::parse_market_money("R$ 1,00", 1), None); // BRL symbol under USD
        assert_eq!(super::parse_market_money("£1.00", 3), None); // GBP symbol under EUR
        for bad_cur in [0, -1, 9, 16, 999, 2000, 4001, 4023, i32::MAX] {
            assert_eq!(super::parse_market_money("$1.00", bad_cur), None);
        }
        for anomaly in [
            "",
            "   ",
            "N/A",
            "-$1.00",
            "$-1.00",
            "+$1.00",
            "$.50",
            "$1.",
            "$1.234",
            "$1,23",
            "$1,,000.00",
            "$1.2.3",
            "$1.00 $2.00",
            "$1,234 567.00",
            "$1.00\n",
            "$184,467,440,737,095,516.16", // u64::MAX + 1 minor unit overflow
            "$999,999,999,999,999,999,999.99",
        ] {
            assert_eq!(super::parse_market_money(anomaly, 1), None, "must reject USD anomaly {anomaly:?}");
        }
        for eur_anomaly in [",50€", "1,€", "1,234€", "1.23€", "-1,00€", "1,--$", "1,2,3€"] {
            assert_eq!(super::parse_market_money(eur_anomaly, 3), None, "must reject EUR anomaly {eur_anomaly:?}");
        }
    }

    #[test]
    fn n07_08_fee_rate_clamping_extremes_num_and_country_diagnostics() {
        use std::sync::{Arc, Mutex};
        use tracing::{
            Event, Metadata, Subscriber,
            field::{Field, Visit},
            span::{Attributes, Id, Record},
        };
        use super::{
            checked_buyer_fee_preview, checked_seller_fee_preview, preview_seller_fees,
            split_fees_exact, FeeUnavailable::*, SellerFeePreview,
        };

        // 1. Flat base fee only (0% Steam + 0% game + min 0 + base 5).
        let flat_base = model::fees::Rules { minimum: 0, percent: 0.0, base: 5, game_default: 0.0 };
        assert_eq!(split_fees_exact(1, 0.0, &flat_base), Some((5, 0)));
        assert_eq!(checked_seller_fee_preview(5, Some(1), Some(0.0), Some(&flat_base)), Err(InvalidAmount));
        assert_eq!(
            checked_seller_fee_preview(6, Some(1), Some(0.0), Some(&flat_base)).unwrap(),
            SellerFeePreview { buyer_pays: 6, you_receive: 1, steam_fee: 5, game_fee: 0, total_fee: 5 }
        );

        // 2. Minimum fee without percentage (0% Steam + 0% game + min 10 + base 0).
        let min_only = model::fees::Rules { minimum: 10, percent: 0.0, base: 0, game_default: 0.0 };
        assert_eq!(split_fees_exact(1, 0.0, &min_only), Some((10, 0)));
        assert_eq!(checked_seller_fee_preview(10, Some(23), Some(0.0), Some(&min_only)), Err(InvalidAmount));
        assert_eq!(
            checked_seller_fee_preview(11, Some(23), Some(0.0), Some(&min_only)).unwrap(),
            SellerFeePreview { buyer_pays: 11, you_receive: 1, steam_fee: 10, game_fee: 0, total_fee: 10 }
        );

        // 3. Tiny positive percentage with minimum == 0 clamps to 1 minor unit floor; large amount scales accurately.
        let tiny_pct = model::fees::Rules { minimum: 0, percent: 1e-9, base: 0, game_default: 0.0 };
        assert_eq!(split_fees_exact(1, 0.0, &tiny_pct), Some((1, 0)));
        assert_eq!(split_fees_exact(2_000_000_000, 0.0, &tiny_pct), Some((2, 0)));

        // 4. Maximum valid rates (100% + 100%) obey exact checked arithmetic without overflow up to u64::MAX / 3.
        let max_rates = model::fees::Rules { minimum: 0, percent: 1.0, base: 0, game_default: 1.0 };
        assert_eq!(
            checked_buyer_fee_preview(100, Some(1), Some(1.0), Some(&max_rates)).unwrap(),
            SellerFeePreview { buyer_pays: 300, you_receive: 100, steam_fee: 100, game_fee: 100, total_fee: 200 }
        );
        let max_unchecked = preview_seller_fees(u64::MAX, 1.0, &max_rates);
        assert_eq!(max_unchecked.you_receive, u64::MAX / 3);
        assert_eq!(max_unchecked.buyer_pays, max_unchecked.you_receive + max_unchecked.total_fee);

        // 5. Rule minimum/base exceeding i32::MAX or raw market code (2023) fails closed with classified errors.
        let std_rules = model::fees::Rules::default();
        assert_eq!(checked_seller_fee_preview(115, Some(2023), None, Some(&std_rules)), Err(UnknownCurrency));
        assert_eq!(checked_seller_fee_preview(115, Some(9), None, Some(&std_rules)), Err(UnknownCurrency));
        let bad_min = model::fees::Rules { minimum: i32::MAX as u64 + 1, ..std_rules };
        let bad_base = model::fees::Rules { base: i32::MAX as u64 + 1, ..std_rules };
        assert_eq!(checked_seller_fee_preview(115, Some(1), None, Some(&bad_min)), Err(InvalidAmount));
        assert_eq!(checked_buyer_fee_preview(100, Some(1), None, Some(&bad_base)), Err(InvalidAmount));
        let max_sum = model::fees::Rules { minimum: i32::MAX as u64, base: i32::MAX as u64, ..std_rules };
        assert_eq!(checked_buyer_fee_preview(1, Some(1), None, Some(&max_sum)), Err(InvalidAmount));

        // 6. Malformed country codes fall back to normalized currency region; num() rejects malformed comma/sign strings.
        assert_eq!(super::quote_country("USA", 23), "CN");
        assert_eq!(super::quote_country("??", 2023), "CN");
        assert_eq!(super::quote_country("c1", 37), "KZ");
        assert_eq!(super::quote_country("us\n", 1), "US");
        assert_eq!(super::num(&serde_json::json!("1,234")), Some(1234));
        for bad_num in ["", "+100", "-5", "1,,2", ",100", "100,", "10.5"] {
            assert_eq!(super::num(&serde_json::json!(bad_num)), None, "must reject {bad_num:?}");
        }

        // 7. Diagnostic events for currency/fee/parse rejections emit fixed reason codes and never leak raw text.
        struct Sink(Arc<Mutex<Vec<String>>>);
        struct Fields(String);
        impl Visit for Fields {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                let _ = write!(self.0, "{}={value:?};", field.name());
            }
        }
        impl Subscriber for Sink {
            fn enabled(&self, _: &Metadata<'_>) -> bool { true }
            fn new_span(&self, _: &Attributes<'_>) -> Id { Id::from_u64(1) }
            fn record(&self, _: &Id, _: &Record<'_>) {}
            fn record_follows_from(&self, _: &Id, _: &Id) {}
            fn event(&self, event: &Event<'_>) {
                let mut f = Fields(String::new());
                event.record(&mut f);
                self.0.lock().unwrap().push(f.0);
            }
            fn enter(&self, _: &Id) {}
            fn exit(&self, _: &Id) {}
        }
        let captured = Arc::new(Mutex::new(Vec::new()));
        tracing::subscriber::with_default(Sink(captured.clone()), || {
            assert!(super::parse_market_money("$1.00-SECRET-TEXT", 23).is_none());
            assert!(super::format_market_money(100, 999).is_none());
            assert_eq!(checked_seller_fee_preview(115, Some(999), None, Some(&std_rules)), Err(UnknownCurrency));
            let mut out = model::MarketPrice { currency: 23, ..Default::default() };
            super::apply_price_overview(
                &mut out,
                &serde_json::json!({"success": true, "currency": 1, "lowest_price": "$9.99-SECRET"}),
                23,
            );
        });
        let logs = captured.lock().unwrap().join("\n");
        assert!(logs.contains("currency_symbol_mismatch"), "missing symbol mismatch diagnostic: {logs}");
        assert!(logs.contains("unknown_or_invalid_currency"), "missing format currency diagnostic: {logs}");
        assert!(logs.contains("unknown_currency"), "missing fee preview currency diagnostic: {logs}");
        assert!(logs.contains("overview_currency_mismatch"), "missing overview mismatch diagnostic: {logs}");
        assert!(!logs.contains("SECRET"), "raw input leaked into market diagnostics: {logs}");
    }

    #[test]
    fn w94_n0708_wallet_assignment_supports_window_json_parse_asi_and_regex_prefix() {
        let obj = w42d_wallet_fixture();
        let json_str = obj.to_string();
        let escaped_dq = json_str.replace('\\', "\\\\").replace('"', "\\\"");

        // 1. window.g_rgWalletInfo assignment succeeds while arbitrary object properties still fail.
        let win = format!("<script>window.g_rgWalletInfo = {json_str};</script>");
        assert_eq!(super::wallet_rates(&win).unwrap().0, 23);
        let win_asi = format!("<script>var a = 1\nwindow.g_rgWalletInfo = {json_str}\nvar b = 2;</script>");
        assert_eq!(super::wallet_rates(&win_asi).unwrap().0, 23);
        for bad_prop in [
            format!("<script>other.g_rgWalletInfo = {json_str};</script>"),
            format!("<script>foo_window.g_rgWalletInfo = {json_str};</script>"),
        ] {
            assert_eq!(
                super::wallet_assignment(&bad_prop).err(),
                Some(super::WalletExtractStage::UnrecognizedAssignment)
            );
        }

        // 2. JSON.parse("...") and JSON.parse('...') hydration assignments succeed; non-object/invalid fail closed.
        let jp_dq = format!(r#"<script>var g_rgWalletInfo = JSON.parse("{escaped_dq}");</script>"#);
        assert_eq!(super::wallet_rates(&jp_dq).unwrap().0, 23);
        let jp_sq = format!("<script>const g_rgWalletInfo = JSON.parse('{json_str}');</script>");
        assert_eq!(super::wallet_rates(&jp_sq).unwrap().0, 23);
        assert_eq!(
            super::wallet_assignment(r#"<script>var g_rgWalletInfo = JSON.parse("null");</script>"#).err(),
            Some(super::WalletExtractStage::NonObjectRhs)
        );
        assert_eq!(
            super::wallet_assignment(r#"<script>var g_rgWalletInfo = JSON.parse("{bad");</script>"#).err(),
            Some(super::WalletExtractStage::InvalidJson)
        );

        // 3. ASI newline & comment termination succeed; binary continuation expression still fails TailBoundary.
        let asi = format!("<script>var g_rgWalletInfo = {json_str}\nvar g_strInventoryLoadURL = \"x\";</script>");
        assert_eq!(super::wallet_rates(&asi).unwrap().0, 23);
        let commented = format!("<script>var g_rgWalletInfo = {json_str} // wallet\n</script>");
        assert_eq!(super::wallet_rates(&commented).unwrap().0, 23);
        assert_eq!(
            super::wallet_assignment("var g_rgWalletInfo = {} + 1;").err(),
            Some(super::WalletExtractStage::TailBoundary)
        );

        // 4. Preceding JS regex literal with single quote does not poison next line; real strings/templates still blocked.
        let regex_prefix = format!("<script>const re = /[']/;\nvar g_rgWalletInfo = {json_str};</script>");
        assert_eq!(super::wallet_rates(&regex_prefix).unwrap().0, 23);
        let inline_str = format!("<script>const s = 'var g_rgWalletInfo = {json_str};';</script>");
        assert!(super::wallet_rates(&inline_str).is_none());
        let multiline_tpl = format!("<script>const t = `line1\nvar g_rgWalletInfo = {json_str};\nline3`;</script>");
        assert!(super::wallet_rates(&multiline_tpl).is_none());
    }

    #[tokio::test]
    async fn w94_n0708_wallet_rates_aliases_and_listing_json_currency_fallback() {
        use serde_json::json;
        use super::{WalletFeeReject::*, WalletQuotePage, WalletQuoteSource, WalletQuoteSource::*, WalletQuoteTrace};

        // 1. steam_fee_percent & publisher_fee_percent aliases + trimmed rates + eCurrency fallback.
        let alias_wallet = json!({
            "wallet_fee": 1,
            "eCurrency": "2003",
            "wallet_fee_minimum": "0.01",
            "wallet_fee_base": "0.00",
            "steam_fee_percent": " 0.05 ",
            "publisher_fee_percent": " 0.10 "
        });
        let (cur, rules) = super::validate_wallet_rates(&alias_wallet).unwrap();
        assert_eq!(cur, 3); // EUR
        assert_eq!(rules, model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 });

        // Conflicting primary vs alias percentage rates fail closed.
        let mut bad_steam = w42d_wallet_fixture();
        bad_steam["steam_fee_percent"] = json!("0.07");
        assert_eq!(super::validate_wallet_rates(&bad_steam).err(), Some(InvalidPercent));

        let mut bad_pub = w42d_wallet_fixture();
        bad_pub["publisher_fee_percent"] = json!("0.15");
        assert_eq!(super::validate_wallet_rates(&bad_pub).err(), Some(InvalidPublisherDefault));

        // Conflicting eCurrency vs ecurrency fails closed.
        let conflict_ecur = json!({
            "eCurrency": 1,
            "ecurrency": 3,
            "wallet_fee_minimum": 1,
            "wallet_fee_base": 0,
            "wallet_fee_percent": "0.05",
            "wallet_publisher_fee_percent_default": "0.10"
        });
        assert_eq!(super::validate_wallet_rates(&conflict_ecur).err(), Some(ConflictingCurrency));

        // 2. Listing page g_rgWalletInfo missing ONLY wallet_currency recovers currency from embedded listing JSON.
        struct PanicFetcher;
        impl super::QuotePageFetcher for PanicFetcher {
            async fn fetch(&mut self, _: WalletQuoteSource, _: &mut WalletQuotePage) -> Result<String, String> {
                panic!("listing wallet recovered from listing JSON must not fetch market_home/inventory")
            }
        }
        for (expected_cur, book_cur) in [(23, 23), (1, 2001), (3, 2003)] {
            let listing_body = format!(
                concat!(
                    "<script>var g_rgWalletInfo = {{",
                    "\"wallet_fee\":1,\"wallet_fee_minimum\":\"0.01\",\"wallet_fee_base\":\"0.00\",",
                    "\"steam_fee_percent\":\"0.05\",\"publisher_fee_percent\":\"0.10\"}};</script>",
                    "<script>x = JSON.parse(\"{{\\\"amtMaxBuyOrder\\\":100,\\\"amtMinSellOrder\\\":115,\\\"eCurrency\\\":{}}}\");</script>"
                ),
                book_cur
            );
            let mut quote = WalletQuoteTrace::new(true);
            let (src, res) = super::resolve_quote_wallet(&mut quote, &listing_body, Some(42), &mut PanicFetcher).await;
            assert_eq!(src, Listing);
            let (resolved_cur, resolved_rules) = res.expect("must recover currency from embedded listing JSON");
            assert_eq!(resolved_cur, expected_cur);
            assert_eq!(resolved_rules.minimum, 1);
            assert_eq!(quote.finish(src, Ok((resolved_cur, resolved_rules)), expected_cur), Some(resolved_rules));
        }

        // 3. Conflicting embedded book vs history currencies MUST fail closed (MissingCurrency), never guess.
        let conflict_listing = concat!(
            "<script>var g_rgWalletInfo = {",
            "\"wallet_fee\":1,\"wallet_fee_minimum\":\"0.01\",\"wallet_fee_base\":\"0.00\",",
            "\"wallet_fee_percent\":\"0.05\",\"wallet_publisher_fee_percent_default\":\"0.10\"};</script>",
            r#"<script>a = JSON.parse("{\"amtMaxBuyOrder\":100,\"eCurrency\":1}");"#,
            r#"b = JSON.parse("{\"ecurrency\":23,\"prices\":[]}");</script>"#
        );
        let mut quote = WalletQuoteTrace::new(true);
        let (src, res) = super::resolve_quote_wallet(&mut quote, conflict_listing, Some(42), &mut PanicFetcher).await;
        assert_eq!((src, res.err()), (Listing, Some(MissingCurrency)));

        // 4. Disabled wallet_fee or explicit invalid wallet_currency=0 is NEVER overridden by listing JSON.
        let disabled_listing = concat!(
            "<script>var g_rgWalletInfo = {",
            "\"wallet_fee\":0,\"wallet_fee_minimum\":\"0.01\",\"wallet_fee_base\":\"0.00\",",
            "\"wallet_fee_percent\":\"0.05\",\"wallet_publisher_fee_percent_default\":\"0.10\"};</script>",
            r#"<script>a = JSON.parse("{\"amtMaxBuyOrder\":100,\"eCurrency\":23}");</script>"#
        );
        let mut quote = WalletQuoteTrace::new(true);
        let (src, res) = super::resolve_quote_wallet(&mut quote, disabled_listing, Some(42), &mut PanicFetcher).await;
        assert_eq!((src, res.err()), (Listing, Some(FeesDisabled)));

        let invalid_cur_listing = concat!(
            "<script>var g_rgWalletInfo = {",
            "\"wallet_fee\":1,\"wallet_currency\":0,\"wallet_fee_minimum\":\"0.01\",\"wallet_fee_base\":\"0.00\",",
            "\"wallet_fee_percent\":\"0.05\",\"wallet_publisher_fee_percent_default\":\"0.10\"};</script>",
            r#"<script>a = JSON.parse("{\"amtMaxBuyOrder\":100,\"eCurrency\":23}");</script>"#
        );
        let mut quote = WalletQuoteTrace::new(true);
        let (src, res) = super::resolve_quote_wallet(&mut quote, invalid_cur_listing, Some(42), &mut PanicFetcher).await;
        assert_eq!((src, res.err()), (Listing, Some(InvalidCurrency)));

        // 5. Listing endpoint canonicalization accepts trailing slash & lowercase percent hex, rejects mismatch.
        let listing = super::listing_url(440, "fixture item + \u{661f}");
        let mut page = WalletQuotePage::new(11);
        for ok_url in [
            format!("{listing}/"),
            listing.replace("%E6%98%9F", "%e6%98%9f"),
        ] {
            let parsed = reqwest::Url::parse(&ok_url).unwrap();
            assert!(page.require_expected_endpoint(&listing, &parsed).is_ok(), "must accept {ok_url}");
        }
        for bad_url in [
            format!("{listing}//"),
            format!("{listing}/extra"),
            super::listing_url(440, "other item"),
        ] {
            let parsed = reqwest::Url::parse(&bad_url).unwrap();
            assert!(page.require_expected_endpoint(&listing, &parsed).is_err(), "must reject {bad_url}");
        }
    }

    #[test]
    fn w94_n0708_cny_usd_eur_fee_preview_rounding_and_missing_rate_fallback() {
        use super::{
            checked_buyer_fee_preview, checked_seller_fee_preview, format_market_money,
            parse_market_money, FeeUnavailable::*, SellerFeePreview,
        };
        let rules = model::fees::Rules { minimum: 1, percent: 0.05, base: 0, game_default: 0.10 };

        // 1. CNY (23), USD (1), EUR (3) dual-marker parsing, formatting, and strict cross-currency rejection.
        assert_eq!(format_market_money(115, 23).as_deref(), Some("¥ 1.15"));
        assert_eq!(format_market_money(115, 1).as_deref(), Some("$1.15"));
        assert_eq!(format_market_money(115, 3).as_deref(), Some("1,15€"));
        assert_eq!(parse_market_money("¥ 1.15 CNY", 23), Some(115));
        assert_eq!(parse_market_money("$1.15 USD", 1), Some(115));
        assert_eq!(parse_market_money("1,15€ EUR", 3), Some(115));
        assert_eq!(parse_market_money("€ 1,15", 3), Some(115));
        assert_eq!(parse_market_money("$1.15 EUR", 1), None);
        assert_eq!(parse_market_money("$1.15 EUR", 3), None);
        assert_eq!(parse_market_money("¥ 1.15 USD", 23), None);

        // 2. CNY, USD, EUR fee breakdown + minimum 1-unit floor + gap cent + exact rounding.
        for currency in [23, 1, 3] {
            // Minimum 1-unit floor on both Steam & publisher fees: buyer_pays=3 -> receive=1, steam=1, game=1.
            assert_eq!(checked_seller_fee_preview(2, Some(currency), None, Some(&rules)), Err(InvalidAmount));
            assert_eq!(
                checked_seller_fee_preview(3, Some(currency), None, Some(&rules)),
                Ok(SellerFeePreview { buyer_pays: 3, you_receive: 1, steam_fee: 1, game_fee: 1, total_fee: 2 })
            );
            // Missing per-item rate (None) falls back to rules.game_default (10%).
            let default_preview = checked_seller_fee_preview(115, Some(currency), None, Some(&rules)).unwrap();
            assert_eq!(
                default_preview,
                SellerFeePreview { buyer_pays: 115, you_receive: 100, steam_fee: 5, game_fee: 10, total_fee: 15 }
            );
            assert_eq!(checked_buyer_fee_preview(100, Some(currency), None, Some(&rules)), Ok(default_preview));

            // Explicit 0% publisher fee keeps Steam >= 1 unit and sets game_fee = 0.
            let zero_pub = checked_seller_fee_preview(105, Some(currency), Some(0.0), Some(&rules)).unwrap();
            assert_eq!(
                zero_pub,
                SellerFeePreview { buyer_pays: 105, you_receive: 100, steam_fee: 5, game_fee: 0, total_fee: 5 }
            );
            assert_eq!(
                checked_seller_fee_preview(2, Some(currency), Some(0.0), Some(&rules)),
                Ok(SellerFeePreview { buyer_pays: 2, you_receive: 1, steam_fee: 1, game_fee: 0, total_fee: 1 })
            );

            // Exact decimal rounding (60 * 0.15 == 9, not 8; 100 * 0.29 == 29, not 28).
            let exact_15 = checked_buyer_fee_preview(60, Some(currency), Some(0.15), Some(&rules)).unwrap();
            assert_eq!(
                exact_15,
                SellerFeePreview { buyer_pays: 72, you_receive: 60, steam_fee: 3, game_fee: 9, total_fee: 12 }
            );
            let exact_29 = checked_buyer_fee_preview(100, Some(currency), Some(0.29), Some(&rules)).unwrap();
            assert_eq!(
                exact_29,
                SellerFeePreview { buyer_pays: 134, you_receive: 100, steam_fee: 5, game_fee: 29, total_fee: 34 }
            );

            // Missing wallet fee rules fails closed (never invents 0% fees).
            assert_eq!(checked_seller_fee_preview(115, Some(currency), None, None), Err(MissingRules));
            assert_eq!(checked_buyer_fee_preview(100, Some(currency), None, None), Err(MissingRules));
        }

        // 3. Cross-currency wallet mismatch (EUR wallet vs USD/CNY quote) fails closed.
        let eur_wallet = serde_json::json!({
            "wallet_currency": 3,
            "wallet_fee": 1,
            "wallet_fee_minimum": "0.01",
            "wallet_fee_base": "0.00",
            "wallet_fee_percent": "0.05",
            "wallet_publisher_fee_percent_default": "0.10"
        });
        let eur_rates = super::validate_wallet_rates(&eur_wallet);
        assert!(super::quote_wallet_rules(eur_rates, 3, true).is_ok());
        assert_eq!(super::quote_wallet_rules(eur_rates, 1, true).err(), Some(super::WalletFeeReject::QuoteCurrencyMismatch));
        assert_eq!(super::quote_wallet_rules(eur_rates, 23, true).err(), Some(super::WalletFeeReject::QuoteCurrencyMismatch));
    }

    #[tokio::test]
    async fn w94_n0708_proxy_config_cookie_hygiene_and_transient_502_retry() {
        use reqwest::cookie::CookieStore;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert_eq!(super::normalize_proxy_url(" 127.0.0.1:7897 "), "http://127.0.0.1:7897");
        assert_eq!(super::normalize_proxy_url("http://127.0.0.1:7897"), "http://127.0.0.1:7897");
        assert_eq!(super::normalize_proxy_url("socks5h://127.0.0.1:7897"), "socks5h://127.0.0.1:7897");

        // Cookie jar trims whitespace while preserving exact 2 host-only cookies.
        let jar = super::build_cookie_jar(42, "  tok-value  ", "  sess-value  ");
        let url = reqwest::Url::parse("https://steamcommunity.com/market/").unwrap();
        let cookie_hdr = jar.cookies(&url).unwrap();
        let text = cookie_hdr.to_str().unwrap();
        assert!(text.contains("steamLoginSecure=42%7C%7Ctok-value"));
        assert!(text.contains("sessionid=sess-value"));

        // Transient gateway statuses (502/503/504) retry; auth/rate/client errors do not.
        for code in [502u16, 503, 504] {
            assert!(super::transient_http_status(reqwest::StatusCode::from_u16(code).unwrap()));
        }
        for code in [200u16, 400, 401, 403, 404, 407, 429, 500] {
            assert!(!super::transient_http_status(reqwest::StatusCode::from_u16(code).unwrap()));
        }

        // Verify build_web_http_with_proxy routes non-loopback targets through explicit proxy URL.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let saw_proxy_req = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_flag = saw_proxy_req.clone();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                if let Ok(n) = sock.read(&mut buf).await {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("CONNECT steamcommunity.com:443") {
                        saw_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    let _ = sock.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
            }
        });
        let http = super::build_web_http_with_proxy(
            jar,
            &net::connection::ProxyResolution::Url(proxy_addr.to_string()),
        )
        .unwrap();
        let _ = http.get("https://steamcommunity.com/market/").send().await;
        let _ = srv.await;
        assert!(
            saw_proxy_req.load(std::sync::atomic::Ordering::SeqCst),
            "market web client must dial explicit STEAMINRUST_PROXY for steamcommunity.com"
        );
    }
}

/// Fetch a signed-in Steam web page (for features without an API).
pub async fn page(web: &Web, url: &str) -> Result<String, String> {
    let url = validate_steam_url_hosts(url, &STEAM_WEB_HOSTS)?;
    let r = web.http.get(url).send().await.map_err(|e| e.to_string())?;
    let status = r.status();
    let body = r.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("Steam answered {status}"));
    }
    Ok(body)
}

#[cfg(test)]
mod w27b_fee {
    use super::*;
    #[test]
    fn reject_disabled_or_malformed_wallet_even_with_plausible_rates() {
        let body = |flag: &str| format!(r#"g_rgWalletInfo = {{"wallet_fee":{flag},"wallet_currency":1,"wallet_fee_minimum":1,"wallet_fee_percent":0.05,"wallet_fee_base":0,"wallet_publisher_fee_percent_default":0.1}};"#);
        for invalid in ["false", "0", "\"0\"", "2", "null", "\"unknown\""] {
            assert!(wallet_rates(&body(invalid)).is_none());
        }
        for valid in ["true", "1", "\"1\""] {
            assert!(wallet_rates(&body(valid)).is_some());
        }
    }
}
