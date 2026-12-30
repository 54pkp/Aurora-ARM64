//! Only the independently checked fixed Big Picture board. Not a generic Web API.
use super::{Web, WebCache, cached_web_valid};
use crate::hub::big_picture_topics::{self as topics, Failure, Page, Read, ResponseEvidence};
use model::SteamId;
use std::{sync::Arc, time::Duration};

/// Private checked endpoint, not a parental feature mapping and not authority
/// to request anything by itself. No URL/href is accepted from a caller.
pub(crate) struct FixedBoardUrl {
    read: Read,
    url: reqwest::Url,
}
impl FixedBoardUrl {
    pub(crate) fn new(read: Read) -> Option<Self> {
        let raw = read.url();
        let url = super::validate_steam_url(&raw, "steamcommunity.com").ok()?;
        let (path, query) = match read.topic() {
            Some(id) => (
                format!("/groups/bigpicture/discussions/4/{}/", id.get()),
                format!("ctp={}&l={}", read.page(), read.language().as_steam()),
            ),
            None => (
                "/groups/bigpicture/discussions/4/".to_owned(),
                format!("fp={}&l={}", read.page(), read.language().as_steam()),
            ),
        };
        if url.as_str() != raw
            || url.path() != path
            || url.query() != Some(query.as_str())
            || url.fragment().is_some()
        {
            return None;
        }
        Some(Self { read, url })
    }
}

pub(super) fn client(
    jar: Arc<reqwest::cookie::Jar>,
    proxy: &net::connection::ProxyResolution,
) -> Result<reqwest::Client, reqwest::Error> {
    let builder = reqwest::Client::builder()
        .cookie_provider(jar)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(8));
    super::apply_market_proxy(builder, proxy).build()
}

/// A cached Web session must be the exact still-owned active instance,
/// not an anonymous or previously retired/renewed copy.
pub(crate) fn cached(cache: &WebCache, owner: SteamId) -> Option<Arc<Web>> {
    let slot = cache.state.lock().ok()?;
    let (web, at) = slot.cached.as_ref()?;
    (!slot.retired && cached_web_valid(web, owner, at.elapsed()) && web.group_http.is_some())
        .then(|| web.clone())
}
pub(crate) fn current(cache: &WebCache, owner: SteamId, used: &Arc<Web>) -> bool {
    cached(cache, owner).is_some_and(|web| Arc::ptr_eq(&web, used))
}

fn bounded_append(body: &mut Vec<u8>, chunk: &[u8]) -> Result<(), Failure> {
    if body
        .len()
        .checked_add(chunk.len())
        .is_none_or(|n| n > topics::MAX_BODY_BYTES)
    {
        return Err(Failure::LimitExceeded);
    }
    body.extend_from_slice(chunk);
    Ok(())
}

pub(crate) async fn fetch(
    web: &Arc<Web>,
    permission: crate::session::group_read_scope::UnrestrictedBoardPermission,
    live: impl Fn() -> bool,
) -> Result<Page, Failure> {
    if web.me == 0 || !live() {
        return Err(Failure::Unavailable);
    }
    let endpoint = permission.into_endpoint(web.me).ok_or(Failure::Blocked)?;
    let http = web.group_http.as_ref().ok_or(Failure::Unavailable)?;
    // No anonymous fallback, POST, arbitrary href, retry, or redirect.
    let mut response = http
        .get(endpoint.url.clone())
        .send()
        .await
        .map_err(|_| Failure::Unavailable)?;
    if !live() {
        return Err(Failure::Unavailable);
    }
    let status = response.status().as_u16();
    let final_url = response.url().as_str().to_owned();
    // This is the observed response URL. The dedicated client follows zero redirects.
    let evidence = ResponseEvidence {
        status,
        final_url: &final_url,
        redirected: response.status().is_redirection(),
    };
    if status != 200 || final_url != endpoint.url.as_str() {
        return topics::parse_response(endpoint.read, evidence, "");
    }
    if response
        .content_length()
        .is_some_and(|n| n > topics::MAX_BODY_BYTES as u64)
    {
        return Err(Failure::LimitExceeded);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Unavailable)? {
        if !live() {
            return Err(Failure::Unavailable);
        }
        bounded_append(&mut body, &chunk)?;
    }
    if !live() {
        return Err(Failure::Unavailable);
    }
    let body = std::str::from_utf8(&body).map_err(|_| Failure::InvalidMarkup)?;
    let page = topics::parse_response(endpoint.read, evidence, body)?;
    if !live() {
        return Err(Failure::Unavailable);
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use topics::{Language, TopicId};
    #[test]
    fn w52_group_board_exact_url_and_stream_bound() {
        let en = Language::from_steam("english").unwrap();
        let r = Read::root(en);
        assert_eq!(
            FixedBoardUrl::new(r).unwrap().url.as_str(),
            "https://steamcommunity.com/groups/bigpicture/discussions/4/?fp=1&l=english"
        );
        let t = Read::thread(TopicId::new(9).unwrap(), 100, en).unwrap();
        assert_eq!(
            FixedBoardUrl::new(t).unwrap().url.as_str(),
            "https://steamcommunity.com/groups/bigpicture/discussions/4/9/?ctp=100&l=english"
        );
        assert!(Read::list(0, en).is_none());
        let mut body = vec![0; topics::MAX_BODY_BYTES - 1];
        assert!(bounded_append(&mut body, b"x").is_ok());
        assert_eq!(bounded_append(&mut body, b"y"), Err(Failure::LimitExceeded));
        assert_eq!(body.len(), topics::MAX_BODY_BYTES);
    }

    #[test]
    fn w52_group_board_web_cache_never_uses_anonymous_or_retired() {
        let cache = WebCache::default();
        assert!(cached(&cache, 42).is_none());
        let web = Arc::new(Web::anonymous());
        cache.state.lock().unwrap().cached = Some((web.clone(), std::time::Instant::now()));
        assert!(cached(&cache, 42).is_none());
        assert!(!current(&cache, 42, &web));
        // Fake transport, never sent. Readback identity, not just owner.
        let first = Arc::new(Web {
            http: crate::http(),
            me: 42,
            session_id: "synthetic".into(),
            group_http: Some(crate::http()),
        });
        cache.state.lock().unwrap().cached = Some((first.clone(), std::time::Instant::now()));
        assert!(current(&cache, 42, &first));
        assert!(!current(&cache, 43, &first));
        let second = Arc::new(Web {
            http: crate::http(),
            me: 42,
            session_id: "synthetic".into(),
            group_http: Some(crate::http()),
        });
        cache.state.lock().unwrap().cached = Some((second.clone(), std::time::Instant::now()));
        assert!(!current(&cache, 42, &first));
        assert!(current(&cache, 42, &second));
        cache.state.lock().unwrap().retired = true;
        assert!(cached(&cache, 42).is_none());
        assert!(!current(&cache, 42, &second));
    }
}
