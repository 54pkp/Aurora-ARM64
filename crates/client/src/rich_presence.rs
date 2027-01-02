//! Game-owned Steam Rich Presence dictionaries and bounded display expansion.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use model::AppId;
use net::Connection;

const RPC: &str = "Community.GetAppRichPresenceLocalization#1";
const CACHE_CAPACITY: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const FETCH_BUDGET: Duration = Duration::from_secs(2);
const RETRY_BACKOFF: Duration = Duration::from_secs(5);
const MAX_TOKENS: usize = 512;
const MAX_DICTIONARY_BYTES: usize = 128 * 1024;
const MAX_OUTPUT: usize = 4096;
const MAX_EXPANSIONS: usize = 64;
const MAX_DEPTH: usize = 8;

pub type Tokens = HashMap<String, String>;

#[derive(Clone, PartialEq, prost::Message)]
struct LocalizationRequest {
    #[prost(int32, tag = "1")]
    appid: i32,
    #[prost(string, tag = "2")]
    language: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct LocalizationResponse {
    #[prost(int32, tag = "1")]
    appid: i32,
    #[prost(message, repeated, tag = "2")]
    token_lists: Vec<LanguageTokens>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct LanguageTokens {
    #[prost(string, tag = "1")]
    language: String,
    #[prost(message, repeated, tag = "2")]
    tokens: Vec<WireToken>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct WireToken {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "2")]
    value: String,
}

fn canonical_language(language: &str) -> Option<String> {
    let language = language.trim();
    if language.is_empty() || language.len() > 32 || !language.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let language = language.to_ascii_lowercase();
    // Treat only recognized locale spellings as the same Steam language.
    // In particular, do not substitute Simplified for Traditional Chinese,
    // Portuguese for Brazilian Portuguese or Spanish for Latin American Spanish.
    // Keep unrecognized game-owned language keys exact rather than guessing.
    let locale = language.replace('_', "-");
    let alias = match locale.as_str() {
        "en" | "en-us" | "en-gb" | "en-ca" | "en-au" | "en-nz" => "english",
        "fr" | "fr-fr" | "fr-ca" | "fr-be" | "fr-ch" => "french",
        "zh-cn" | "zh-sg" | "zh-hans" | "zh-hans-cn" | "zh-hans-sg" | "sc-schinese" => "schinese",
        "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" | "zh-hant-tw" | "zh-hant-hk" | "zh-hant-mo" => "tchinese",
        "pt" | "pt-pt" => "portuguese",
        "pt-br" => "brazilian",
        "es" | "es-es" => "spanish",
        "es-419" | "es-mx" | "es-ar" | "es-cl" | "es-co" | "es-pe" | "es-latam" => "latam",
        "ko" | "ko-kr" | "korean" => "koreana",
        _ => return Some(language),
    };
    Some(alias.to_owned())
}

fn canonical_token(token: &str) -> Option<String> {
    let name = token.strip_prefix('#').unwrap_or(token);
    valid_name(name).then(|| format!("#{}", name.to_ascii_lowercase()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn select_dictionary(response: LocalizationResponse, appid: i32, language: &str) -> Option<Tokens> {
    if response.appid != appid {
        return None;
    }
    let language = canonical_language(language)?;
    let mut matching = response.token_lists.into_iter()
        .filter(|list| canonical_language(&list.language).as_deref() == Some(language.as_str()));
    let list = matching.next()?;
    if matching.next().is_some() || list.tokens.len() > MAX_TOKENS {
        return None;
    }
    let mut bytes = 0;
    let mut tokens = Tokens::with_capacity(list.tokens.len());
    for token in list.tokens {
        bytes += token.name.len() + token.value.len();
        if bytes > MAX_DICTIONARY_BYTES || token.value.len() > MAX_OUTPUT {
            return None;
        }
        let name = canonical_token(&token.name)?;
        if let Some(previous) = tokens.insert(name, token.value.clone())
            && previous != token.value
        {
            return None;
        }
    }
    Some(tokens)
}

/// Read the dictionary for exactly this app and language; never substitute a
/// dictionary belonging to another app or a different language.
pub async fn fetch(conn: &Connection, app_id: AppId, language: &str) -> Option<Tokens> {
    let appid = i32::try_from(app_id).ok().filter(|id| *id > 0)?;
    let language = canonical_language(language)?;
    if !conn.is_logged_on() || conn.is_closed() {
        return None;
    }
    let request = LocalizationRequest { appid, language };
    let response: LocalizationResponse = tokio::time::timeout(FETCH_BUDGET, conn.call(RPC, &request))
        .await.ok()?.ok()?;
    if !conn.is_logged_on() || conn.is_closed() {
        return None;
    }
    select_dictionary(response, request.appid, &request.language)
}

type CacheKey = (AppId, String);

fn cache_key(app_id: AppId, language: &str) -> Option<CacheKey> {
    i32::try_from(app_id).ok().filter(|id| *id > 0)?;
    Some((app_id, canonical_language(language)?))
}

/// One cache belongs to the signed-in session. Only the short LRU lookup
/// takes the map lock; the potentially slow dictionary read is per app/language.
#[derive(Default)]
pub struct RichPresenceCache {
    slots: Mutex<CacheSlots>,
}

#[derive(Default)]
struct CacheSlots {
    entries: HashMap<CacheKey, Arc<tokio::sync::Mutex<CacheEntry>>>,
    order: VecDeque<CacheKey>,
}

#[derive(Default)]
enum CacheEntry {
    #[default]
    Empty,
    Ready {
        created: Instant,
        tokens: Arc<Tokens>,
    },
    RetryAfter(Instant),
}

impl CacheEntry {
    fn can_evict(&self, now: Instant) -> bool {
        !matches!(self, Self::RetryAfter(until) if now < *until)
    }
}

impl CacheSlots {
    fn slot(&mut self, key: CacheKey, now: Instant) -> Option<Arc<tokio::sync::Mutex<CacheEntry>>> {
        if let Some(entry) = self.entries.get(&key).cloned() {
            self.touch(&key);
            return Some(entry);
        }

        if self.entries.len() >= CACHE_CAPACITY {
            // Do not evict a key with a live request/follower, nor a failed
            // key during its retry window: either could cause duplicate RPCs.
            // Under full pressure, a new key falls back without issuing a call.
            let victim = self
                .order
                .iter()
                .find(|candidate| {
                    self.entries.get(*candidate).is_some_and(|entry| {
                        Arc::strong_count(entry) == 1
                            && entry.try_lock().is_ok_and(|state| state.can_evict(now))
                    })
                })
                .cloned()?;
            self.entries.remove(&victim);
            self.order.retain(|entry| entry != &victim);
        }

        let entry = Arc::new(tokio::sync::Mutex::new(CacheEntry::Empty));
        self.entries.insert(key.clone(), Arc::clone(&entry));
        self.touch(&key);
        Some(entry)
    }

    fn touch(&mut self, key: &CacheKey) {
        self.order.retain(|entry| entry != key);
        self.order.push_back(key.clone());
    }
}

impl RichPresenceCache {
    pub async fn fetch(&self, conn: &Connection, app_id: AppId, language: &str) -> Option<Arc<Tokens>> {
        let key = cache_key(app_id, language)?;
        if !conn.is_logged_on() || conn.is_closed() {
            return None;
        }
        let tokens = self.fetch_with(key, FETCH_BUDGET, Instant::now, || fetch(conn, app_id, language))
            .await?;
        (conn.is_logged_on() && !conn.is_closed()).then_some(tokens)
    }

    fn slot(&self, key: CacheKey, now: Instant) -> Option<Arc<tokio::sync::Mutex<CacheEntry>>> {
        self.slots.lock().ok()?.slot(key, now)
    }

    /// A single deadline covers both joining an existing same-key request and
    /// performing a fresh RPC; different keys never wait on this key's mutex.
    async fn fetch_with<F, Fut>(
        &self,
        key: CacheKey,
        budget: Duration,
        now: impl Fn() -> Instant,
        load: F,
    ) -> Option<Arc<Tokens>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Option<Tokens>>,
    {
        let deadline = tokio::time::Instant::now() + budget;
        let slot = self.slot(key, now())?;
        let mut entry = tokio::time::timeout_at(deadline, slot.lock()).await.ok()?;
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        let started = now();
        match &*entry {
            CacheEntry::Ready { created, tokens }
                if started.saturating_duration_since(*created) < CACHE_TTL =>
            {
                return Some(Arc::clone(tokens));
            }
            CacheEntry::RetryAfter(until) if started < *until => return None,
            _ => {}
        }

        // Stamp before awaiting the loader as well: dropping the future must
        // release the keyed lock without causing an immediate retry storm.
        *entry = CacheEntry::RetryAfter(started + RETRY_BACKOFF);
        let loaded = tokio::time::timeout_at(deadline, load())
            .await
            .ok()
            .flatten()
            .filter(|tokens| !tokens.is_empty() && tokio::time::Instant::now() < deadline);
        let finished = now();
        match loaded {
            Some(tokens) => {
                let tokens = Arc::new(tokens);
                *entry = CacheEntry::Ready {
                    created: finished,
                    tokens: Arc::clone(&tokens),
                };
                Some(tokens)
            }
            None => {
                *entry = CacheEntry::RetryAfter(finished + RETRY_BACKOFF);
                None
            }
        }
    }
}

/// Expand a game's status against its dictionary and opaque per-player values.
/// An unresolved name, missing value, cycle or excessive expansion returns
/// None: the consumer should fall back to its ordinary in-game label.
pub fn resolve_rich_presence(
    status: &str,
    params: &HashMap<String, String>,
    tokens: &Tokens,
) -> Option<String> {
    let status = status.trim();
    if status.is_empty() || status.len() > MAX_OUTPUT {
        return None;
    }
    if !status.starts_with('#') {
        return Some(status.to_owned());
    }
    let mut resolver = Resolver { params, tokens, stack: Vec::new(), steps: 0 };
    let mut output = String::new();
    resolver.expand_token(status, &mut output)?;
    (!output.trim().is_empty()).then_some(output)
}

struct Resolver<'a> {
    params: &'a HashMap<String, String>,
    tokens: &'a Tokens,
    stack: Vec<String>,
    steps: usize,
}

impl Resolver<'_> {
    fn push(output: &mut String, value: &str) -> Option<()> {
        if value.len() > MAX_OUTPUT.saturating_sub(output.len()) {
            return None;
        }
        output.push_str(value);
        Some(())
    }

    fn expand_token(&mut self, token: &str, output: &mut String) -> Option<()> {
        self.steps += 1;
        if self.steps > MAX_EXPANSIONS || self.stack.len() >= MAX_DEPTH {
            return None;
        }
        let key = canonical_token(token)?;
        if self.stack.contains(&key) {
            return None;
        }
        let tokens = self.tokens;
        let template = tokens.get(&key).or_else(|| tokens.get(token))?;
        if template.len() > MAX_OUTPUT {
            return None;
        }
        self.stack.push(key);
        let result = self.expand_template(template, output, true);
        self.stack.pop();
        result
    }

    fn parameter(&self, name: &str) -> Option<&String> {
        self.params.get(name).or_else(|| self.params.get(&name.to_ascii_lowercase()))
    }

    fn expand_template(&mut self, mut input: &str, output: &mut String, allow_tokens: bool) -> Option<()> {
        while let Some(index) = input.find(['{', '%']) {
            Self::push(output, &input[..index])?;
            input = &input[index..];
            if allow_tokens && input.starts_with("{#") {
                let end = input.find('}')?;
                let mut name = String::new();
                // A template can select a token, e.g. {#mode_%mode%}.
                // The result still has to be a single valid token identifier.
                self.expand_template(&input[1..end], &mut name, false)?;
                self.expand_token(&name, output)?;
                input = &input[end + 1..];
            } else if let Some(tail) = input.strip_prefix('%')
                && let Some(end) = tail.find('%')
                && valid_name(&tail[..end])
            {
                let name = &tail[..end];
                if let Some(value) = self.parameter(name) {
                    // A remote player-supplied parameter is literal display data.
                    Self::push(output, value)?;
                    input = &tail[end + 1..];
                } else if allow_tokens && name.bytes().all(|b| !b.is_ascii_alphanumeric())
                    && let Some((next_name, _)) = tail[end + 1..].split_once('%')
                    && valid_name(next_name) && self.parameter(next_name).is_some()
                {
                    // A literal percent plus punctuation may abut a real
                    // parameter: 100%-%map%. Do not consume its opening '%'
                    // as the closing delimiter of an undeclared punctuation
                    // name. Real missing names (including lone punctuation
                    // names) still fail closed.
                    Self::push(output, "%")?;
                    input = tail;
                } else {
                    return None;
                }
            } else {
                Self::push(output, &input[..1])?;
                input = &input[1..];
            }
        }
        Self::push(output, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn protobuf_contract_matches_wire_fixture_and_checks_identity() {
        assert_eq!(
            LocalizationRequest { appid: 42, language: "french".into() }.encode_to_vec(),
            b"\x08\x2a\x12\x06french"
        );
        let data = b"\x08\x2a\x12\x12\x0a\x06french\x12\x08\x0a\x03#Go\x12\x01X";
        let response = LocalizationResponse::decode(&data[..]).unwrap();
        assert!(select_dictionary(response.clone(), 44, "french").is_none());
        assert!(select_dictionary(response.clone(), 42, "english").is_none());
        assert_eq!(select_dictionary(response, 42, "french").unwrap()["#go"], "X");
    }

    #[test]
    fn resolves_subtokens_and_parameters_without_reinterpreting_values() {
        let tokens = Tokens::from([
            ("#status".into(), "{#Mode_%mode%} on %map%".into()),
            ("#mode_ctf".into(), "Capture the Flag".into()),
        ]);
        let args = HashMap::from([("mode".into(), "CTF".into()), ("map".into(), "{#raw}%name%".into())]);
        assert_eq!(
            resolve_rich_presence(" #Status ", &args, &tokens).as_deref(),
            Some("Capture the Flag on {#raw}%name%")
        );
        assert_eq!(resolve_rich_presence(" Working 25% ", &args, &tokens).as_deref(), Some("Working 25%"));
    }

    #[test]
    fn unresolved_cyclic_or_unbounded_templates_do_not_render() {
        let tokens = Tokens::from([
            ("#a".into(), "{#b}".into()),
            ("#b".into(), "{#A}".into()),
            ("#missing".into(), "%unknown%".into()),
            ("#large".into(), "%value%%value%".into()),
        ]);
        let args = HashMap::from([("value".into(), "z".repeat(MAX_OUTPUT))]);
        for status in ["#a", "#missing", "#large", "#unknown"] {
            assert_eq!(resolve_rich_presence(status, &args, &tokens), None);
        }
        let repetitive = Tokens::from([
            ("#a".into(), "{#b}".repeat(MAX_EXPANSIONS)),
            ("#b".into(), "x".into()),
        ]);
        assert_eq!(resolve_rich_presence("#a", &args, &repetitive), None);
    }

    #[test]
    fn m44d_literal_percent_no_placeholder_overlap() {
        let tokens = Tokens::from([
            ("#status".into(), "{#mode} 100%-%map% / {#mode} 99%.%map%".into()),
            ("#mode".into(), "Ready 就绪".into()),
        ]);
        let args = HashMap::from([("map".into(), "地图{#literal}%raw%".into())]);
        assert_eq!(
            resolve_rich_presence("#status", &args, &tokens).as_deref(),
            Some("Ready 就绪 100%-地图{#literal}%raw% / Ready 就绪 99%.地图{#literal}%raw%")
        );
        // A real declared punctuation parameter retains its existing meaning.
        let declared = Tokens::from([("#status".into(), "%-%".into())]);
        let punctuation = HashMap::from([("-".into(), "declared".into())]);
        assert_eq!(resolve_rich_presence("#status", &punctuation, &declared).as_deref(), Some("declared"));
        assert_eq!(resolve_rich_presence("#status", &args, &declared), None);
        // Genuine missing parameters still fail closed, even before a
        // valid parameter. Untrusted parameter content is never reparsed.
        let missing = Tokens::from([("#status".into(), "%unknown%map%".into())]);
        assert_eq!(resolve_rich_presence("#status", &args, &missing), None);
        assert_eq!(resolve_rich_presence("#status", &HashMap::new(), &tokens), None);
        let repeated = Tokens::from([
            ("#status".into(), "{#mode}".repeat(MAX_EXPANSIONS - 1)),
            ("#mode".into(), "X".into()),
        ]);
        assert_eq!(resolve_rich_presence("#status", &args, &repeated), Some("X".repeat(MAX_EXPANSIONS - 1)));
    }

    #[test]
    fn m44d_same_steam_language_aliases_keep_dictionary_identity() {
        let list = |language: &str, value: &str| LanguageTokens {
            language: language.into(),
            tokens: vec![WireToken { name: "#status".into(), value: value.into() }],
        };
        for (requested, wire, wrong) in [
            ("schinese", "ZH_hans_CN", "zh-Hant-TW"),
            ("tchinese", "zh-HK", "zh-CN"),
            ("fr-CA", "french", "english"),
            ("english", "en-GB", "fr-FR"),
            ("brazilian", "pt-BR", "pt-PT"),
            ("latam", "es-419", "es-ES"),
        ] {
            let response = LocalizationResponse {
                appid: 42, token_lists: vec![list(wrong, "wrong"), list(wire, "right")],
            };
            assert_eq!(select_dictionary(response.clone(), 42, requested).unwrap()["#status"], "right");
            assert!(select_dictionary(response.clone(), 43, requested).is_none());
            let only_wrong = LocalizationResponse { appid: 42, token_lists: vec![list(wrong, "wrong")] };
            assert!(select_dictionary(only_wrong, 42, requested).is_none());
            let ambiguous = LocalizationResponse {
                appid: 42, token_lists: vec![list(wire, "one"), list(requested, "two")],
            };
            assert!(select_dictionary(ambiguous, 42, requested).is_none());
        }
        assert_eq!(canonical_language("fr-custom"), Some("fr-custom".into()));
    }

    fn dictionary() -> Tokens {
        Tokens::from([("#status".into(), "Synthetic".into())])
    }

    async fn unexpected_load(reason: &str) -> Option<Tokens> {
        panic!("{reason}")
    }

    #[tokio::test]
    async fn cache_keys_by_app_language_and_evicts_least_recently_used() {
        let cache = RichPresenceCache::default();
        for app_id in 1..=CACHE_CAPACITY as AppId {
            cache.fetch_with(cache_key(app_id, "english").unwrap(), FETCH_BUDGET, Instant::now,
                || async { Some(dictionary()) }).await.unwrap();
        }
        let cached = || unexpected_load("cache hit must not issue a load");
        assert!(cache.fetch_with(cache_key(1, "english").unwrap(), FETCH_BUDGET, Instant::now, cached).await.is_some());
        assert!(!cache.slots.lock().unwrap().entries.contains_key(&cache_key(1, "french").unwrap()));
        assert!(cache.fetch_with(cache_key(1, "french").unwrap(), FETCH_BUDGET, Instant::now,
            || async { Some(dictionary()) }).await.is_some());
        {
            let slots = cache.slots.lock().unwrap();
            assert_eq!(slots.entries.len(), CACHE_CAPACITY);
            assert!(!slots.entries.contains_key(&cache_key(2, "english").unwrap()));
        }
        assert!(cache.fetch_with(cache_key(1, "english").unwrap(), FETCH_BUDGET, Instant::now, cached).await.is_some());
        assert!(cache.fetch_with(cache_key(1, "french").unwrap(), FETCH_BUDGET, Instant::now, cached).await.is_some());
    }

    #[tokio::test]
    async fn failure_backoff_is_session_app_language_scoped_and_does_not_slide() {
        use std::cell::Cell;
        let cache = RichPresenceCache::default();
        let start = Instant::now();
        let time = Cell::new(start);
        let calls = Cell::new(0);
        let fail = || async { calls.set(calls.get() + 1); None };
        let english = cache_key(42, "english").unwrap();
        assert_eq!(english, cache_key(42, " ENGLISH ").unwrap());
        assert!(cache.fetch_with(english.clone(), FETCH_BUDGET, || time.get(), fail).await.is_none());
        // Suppress consecutive requests and no sliding deadline.
        for delta in [Duration::ZERO, Duration::from_secs(1), RETRY_BACKOFF - Duration::from_millis(1)] {
            time.set(start + delta);
            assert!(cache.fetch_with(english.clone(), FETCH_BUDGET, || time.get(), fail).await.is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(cache.fetch_with(cache_key(42, "french").unwrap(), FETCH_BUDGET, || time.get(),
            || async { Some(dictionary()) }).await.is_some());
        assert!(cache.fetch_with(cache_key(43, "english").unwrap(), FETCH_BUDGET, || time.get(),
            || async { Some(dictionary()) }).await.is_some());
        // A new signed-in session has its own cache.
        let other_session = RichPresenceCache::default();
        assert!(other_session.fetch_with(english.clone(), FETCH_BUDGET, || time.get(),
            || async { Some(dictionary()) }).await.is_some());
        time.set(start + RETRY_BACKOFF);
        let retry = || async { calls.set(calls.get() + 1); Some(dictionary()) };
        let recovered = cache.fetch_with(english.clone(), FETCH_BUDGET, || time.get(), retry).await.unwrap();
        assert_eq!(recovered["#status"], "Synthetic");
        assert_eq!(calls.get(), 2);
        assert!(cache.fetch_with(english, FETCH_BUDGET, || time.get(), fail).await.is_some());
        assert_eq!(calls.get(), 2);
    }

    #[tokio::test]
    async fn concurrent_same_key_coalesces_without_holding_back_other_keys() {
        let cache = RichPresenceCache::default();
        let english = cache_key(42, "english").unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let leader = cache.fetch_with(english.clone(), FETCH_BUDGET, Instant::now, || async {
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            Some(dictionary())
        });
        let observe = async {
            entered_rx.await.unwrap();
            let follower = cache.fetch_with(english, FETCH_BUDGET, Instant::now,
                || unexpected_load("same-key follower must not load a second dictionary"));
            let independent = async {
                for key in [cache_key(43, "english").unwrap(), cache_key(42, "french").unwrap()] {
                    assert!(cache.fetch_with(key, FETCH_BUDGET, Instant::now,
                        || async { Some(dictionary()) }).await.is_some());
                }
                release_tx.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(follower, independent);
            result.unwrap()
        };
        let (first, second) = tokio::join!(leader, observe);
        assert!(Arc::ptr_eq(&first.unwrap(), &second));
    }

    #[tokio::test]
    async fn late_previous_game_dictionary_keeps_status_rendering_scoped() {
        let cache = RichPresenceCache::default();
        let language = "english";
        let dictionary_for = |app, label: &str| {
            select_dictionary(
                LocalizationResponse {
                    appid: app,
                    token_lists: vec![LanguageTokens {
                        language: "en-US".into(),
                        tokens: vec![WireToken {
                            name: "#status".into(),
                            value: format!("{label}: %map%"),
                        }],
                    }],
                },
                app,
                language,
            )
        };
        let render = |tokens: &Tokens, map: &str| {
            resolve_rich_presence(
                "#status",
                &HashMap::from([("map".into(), map.into())]),
                tokens,
            )
        };
        let (began_tx, began_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let previous = cache.fetch_with(
            cache_key(42, language).unwrap(), FETCH_BUDGET, Instant::now, || async {
                began_tx.send(()).unwrap();
                release_rx.await.unwrap();
                dictionary_for(42, "Previous")
            },
        );
        let switched = async {
            began_rx.await.unwrap();
            let current = cache.fetch_with(
                cache_key(43, language).unwrap(), FETCH_BUDGET, Instant::now,
                || async { dictionary_for(43, "Current") },
            ).await.unwrap();
            assert_eq!(render(&current, "new room").as_deref(), Some("Current: new room"));
            release_tx.send(()).unwrap();
        };
        let (old, ()) = tokio::join!(previous, switched);
        let old = old.unwrap();
        assert_eq!(render(&old, "old room").as_deref(), Some("Previous: old room"));

        // The late dictionary does not replace the current app's same-named token.
        // Revisiting the previous app may reuse its dictionary, not its old text.
        for (app, map, expected) in [
            (43, "after switch", "Current: after switch"),
            (42, "revisited room", "Previous: revisited room"),
        ] {
            let tokens = cache.fetch_with(
                cache_key(app, language).unwrap(), FETCH_BUDGET, Instant::now,
                || unexpected_load("already cached app dictionary must not reload"),
            ).await.unwrap();
            assert_eq!(render(&tokens, map).as_deref(), Some(expected));
        }
    }

    #[tokio::test]
    async fn switched_game_uses_plain_fallback_until_its_own_locale_recovers() {
        let cache = RichPresenceCache::default();
        let now = Instant::now();
        let previous_key = cache_key(42, "fr-CA").unwrap();
        let current_key = cache_key(43, "fr-CA").unwrap();
        let response = |appid, language: &str, text: &str| LocalizationResponse {
            appid,
            token_lists: vec![LanguageTokens {
                language: language.into(),
                tokens: vec![WireToken {
                    name: "#status".into(),
                    value: text.into(),
                }],
            }],
        };
        let render = |raw: &str, room: &str, tokens: &Tokens| {
            resolve_rich_presence(raw, &HashMap::from([("room".into(), room.into())]), tokens)
        };
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let old = cache.fetch_with(previous_key, FETCH_BUDGET, || now, || async {
            started_tx.send(()).unwrap();
            finish_rx.await.unwrap();
            select_dictionary(response(42, "french", "Previous: %room%"), 42, "fr-CA")
        });
        let missing_current_locale = async {
            started_rx.await.unwrap();
            let wrong_locale = cache
                .fetch_with(current_key.clone(), FETCH_BUDGET, || now, || async {
                    select_dictionary(response(43, "english", "Wrong locale: %room%"), 43, "fr-CA")
                })
                .await;
            assert!(wrong_locale.is_none(), "missing locale falls back to the ordinary game label");
            finish_tx.send(()).unwrap();
        };
        let (old, ()) = tokio::join!(old, missing_current_locale);
        assert_eq!(
            render("#status", "old room", &old.unwrap()).as_deref(),
            Some("Previous: old room")
        );
        assert!(
            cache.fetch_with(current_key.clone(), FETCH_BUDGET, || now,
                || unexpected_load("late prior-game success must not end current locale cooldown"))
                .await.is_none()
        );

        let current = cache
            .fetch_with(current_key, FETCH_BUDGET, || now + RETRY_BACKOFF, || async {
                select_dictionary(response(43, "fr-FR", "%room%"), 43, "fr-CA")
            })
            .await
            .unwrap();
        assert_eq!(render("#status", "Salle A", &current).as_deref(), Some("Salle A"));
        assert_eq!(render("  ", "Salle A", &current), None);
        assert_eq!(render("#status", "  ", &current), None);
        assert_eq!(render("#status", "Salle B", &current).as_deref(), Some("Salle B"));
    }

    #[tokio::test]
    async fn concurrent_failed_key_coalesces_and_cools_down_without_blocking_another_game() {
        let cache = RichPresenceCache::default();
        let key = cache_key(42, "english").unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let leader = cache.fetch_with(key.clone(), FETCH_BUDGET, Instant::now, || async {
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            None
        });
        let observe = async {
            entered_rx.await.unwrap();
            let follower = cache.fetch_with(key.clone(), FETCH_BUDGET, Instant::now,
                || unexpected_load("same-key follower must share failed attempt"));
            let independent = async {
                assert!(cache.fetch_with(cache_key(43, "english").unwrap(), FETCH_BUDGET, Instant::now,
                    || async { Some(dictionary()) }).await.is_some());
                release_tx.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(follower, independent);
            result
        };
        let (first, second) = tokio::join!(leader, observe);
        assert!(first.is_none());
        assert!(second.is_none());
        assert!(cache.fetch_with(key, FETCH_BUDGET, Instant::now,
            || unexpected_load("shared failure must enter cooldown")).await.is_none());
    }

    #[tokio::test]
    async fn one_wait_budget_times_out_and_preserves_failure_backoff() {
        let cache = RichPresenceCache::default();
        let key = cache_key(42, "english").unwrap();
        let start = Instant::now();
        // No real RPC: a permanently pending synthetic loader.
        assert!(cache.fetch_with(key.clone(), Duration::from_millis(10), || start,
            std::future::pending::<Option<Tokens>>).await.is_none());
        assert!(cache.fetch_with(key.clone(), FETCH_BUDGET, || start,
            || unexpected_load("timed out load must enter backoff")).await.is_none());
        assert!(cache.fetch_with(key, FETCH_BUDGET, || start + RETRY_BACKOFF,
            || async { Some(dictionary()) }).await.is_some());
    }

    #[tokio::test]
    async fn waiting_follower_has_its_own_deadline_and_never_starts_an_rpc() {
        let cache = RichPresenceCache::default();
        let key = cache_key(42, "english").unwrap();
        let slot = cache.slot(key.clone(), Instant::now()).unwrap();
        let guard = slot.lock().await;
        assert!(cache.fetch_with(key.clone(), Duration::from_millis(10), Instant::now,
            || unexpected_load("waiting follower must not load")).await.is_none());
        drop(guard);
        assert!(cache.fetch_with(key, FETCH_BUDGET, Instant::now,
            || async { Some(dictionary()) }).await.is_some());
    }

    #[tokio::test]
    async fn dropped_loader_leaves_a_short_retry_window() {
        let cache = RichPresenceCache::default();
        let key = cache_key(42, "english").unwrap();
        let start = Instant::now();
        {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let load = cache.fetch_with(key.clone(), FETCH_BUDGET, || start, || async {
                entered_tx.send(()).unwrap();
                std::future::pending::<Option<Tokens>>().await
            });
            tokio::pin!(load);
            tokio::select! {
                _ = &mut load => panic!("synthetic loader unexpectedly finished"),
                result = entered_rx => result.unwrap(),
            }
        }
        assert!(cache.fetch_with(key.clone(), FETCH_BUDGET, || start,
            || unexpected_load("cancelled load must not be retried immediately")).await.is_none());
        assert!(cache.fetch_with(key, FETCH_BUDGET, || start + RETRY_BACKOFF,
            || async { Some(dictionary()) }).await.is_some());
    }

    #[tokio::test]
    async fn full_retry_budget_remains_bounded_without_eviction_storm() {
        let cache = RichPresenceCache::default();
        let start = Instant::now();
        for app_id in 1..=CACHE_CAPACITY as AppId {
            assert!(cache.fetch_with(cache_key(app_id, "english").unwrap(), FETCH_BUDGET, || start,
                || async { None }).await.is_none());
        }
        let fresh = cache_key(CACHE_CAPACITY as AppId + 1, "english").unwrap();
        assert!(cache.fetch_with(fresh.clone(), FETCH_BUDGET, || start,
            || unexpected_load("all bounded slots in cooldown")).await.is_none());
        assert!(cache.fetch_with(cache_key(1, "english").unwrap(), FETCH_BUDGET, || start,
            || unexpected_load("cooldown must not be evicted")).await.is_none());
        assert_eq!(cache.slots.lock().unwrap().entries.len(), CACHE_CAPACITY);
        assert!(cache.fetch_with(fresh, FETCH_BUDGET, || start + RETRY_BACKOFF,
            || async { Some(dictionary()) }).await.is_some());
        assert_eq!(cache.slots.lock().unwrap().entries.len(), CACHE_CAPACITY);
    }

    #[tokio::test]
    async fn empty_dictionary_is_retryable_and_positive_ttl_is_preserved() {
        let cache = RichPresenceCache::default();
        let key = cache_key(42, "english").unwrap();
        let start = Instant::now();
        assert!(cache.fetch_with(key.clone(), FETCH_BUDGET, || start,
            || async { Some(Tokens::new()) }).await.is_none());
        let ready = start + RETRY_BACKOFF;
        assert!(cache.fetch_with(key.clone(), FETCH_BUDGET, || ready,
            || async { Some(dictionary()) }).await.is_some());
        assert!(cache.fetch_with(key.clone(), FETCH_BUDGET, || ready + CACHE_TTL - Duration::from_millis(1),
            || unexpected_load("positive TTL should still hold")).await.is_some());
        let result = cache.fetch_with(key, FETCH_BUDGET, || ready + CACHE_TTL,
            || async { Some(Tokens::from([("#status".into(), "Recovered".into())])) }).await.unwrap();
        assert_eq!(result["#status"], "Recovered");
    }


    #[tokio::test]
    async fn m54w_expired_game_refresh_never_reuses_previous_text_or_raw_template() {
        let cache = RichPresenceCache::default();
        let start = Instant::now();
        let a = cache_key(42, "en-US").unwrap();
        let b = cache_key(43, "english").unwrap();
        let dictionary = |app, template: &str| LocalizationResponse {
            appid: app,
            token_lists: vec![LanguageTokens {
                language: "en-GB".into(),
                tokens: vec![WireToken { name: "#status".into(), value: template.into() }],
            }],
        };
        let render = |status: &str, params: &[(&str, &str)], tokens: &Tokens| {
            let args = params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            resolve_rich_presence(status, &args, tokens)
        };
        let old = cache.fetch_with(a.clone(), FETCH_BUDGET, || start, || async {
            select_dictionary(dictionary(42, "Previous %room%"), 42, "english")
        }).await.unwrap();
        assert_eq!(render("#status", &[("room", "old room")], &old).as_deref(), Some("Previous old room"));

        // A different game owns the same dictionary key. It remains fresh even
        // when the previous game's cache lifetime ends, independent of retries.
        let before_expiry = start + CACHE_TTL - Duration::from_secs(1);
        let other = cache.fetch_with(b.clone(), FETCH_BUDGET, || before_expiry, || async {
            select_dictionary(dictionary(43, "Other %room%"), 43, "english")
        }).await.unwrap();
        assert_eq!(render("#status", &[("room", "other room")], &other).as_deref(), Some("Other other room"));

        // Revisit A after expiration: a delayed B response with the same token
        // spelling cannot replace A's dictionary, nor may stale A text survive.
        let expired = start + CACHE_TTL;
        let invalid = cache.fetch_with(a.clone(), FETCH_BUDGET, || expired, || async {
            select_dictionary(dictionary(43, "Other %room%"), 42, "english")
        }).await;
        assert!(invalid.is_none(), "expired A cannot use stale A or B data");
        assert!(cache.fetch_with(a.clone(), FETCH_BUDGET, || expired,
            || unexpected_load("invalid identity enters cooldown")).await.is_none());
        assert!(Arc::ptr_eq(&other, &cache.fetch_with(b, FETCH_BUDGET, || expired,
            || unexpected_load("A's failure must not retire B's fresh dictionary")).await.unwrap()));

        // Temporary empty success is not a positive cache hit or proof to show
        // prior text. Recovery requires another fresh dictionary and parameters.
        let retry = expired + RETRY_BACKOFF;
        assert!(cache.fetch_with(a.clone(), FETCH_BUDGET, || retry,
            || async { Some(Tokens::new()) }).await.is_none());
        let recovered = cache.fetch_with(a.clone(), FETCH_BUDGET, || retry + RETRY_BACKOFF, || async {
            select_dictionary(dictionary(42, "Current %mode% {#room_%mode%}"), 42, "english")
                .map(|mut tokens| { tokens.insert("#room_coop".into(), "%room%".into()); tokens })
        }).await.unwrap();
        assert!(!Arc::ptr_eq(&old, &recovered));
        assert_eq!(render("#status", &[("room", "stale")], &recovered), None,
            "missing current mode must not publish a partial/raw token");
        assert_eq!(render("#status", &[("mode", "coop")], &recovered), None,
            "missing current room must not reuse previous text");
        assert_eq!(render("#status", &[("mode", "coop"), ("room", "new room")], &recovered).as_deref(),
            Some("Current coop new room"));
        assert_eq!(render(" ", &[("mode", "coop"), ("room", "new room")], &recovered), None);
        assert_eq!(render("#missing", &[("mode", "coop")], &recovered), None);
        assert_eq!(render("#status", &[("mode", "coop"), ("room", "newer room")], &recovered).as_deref(),
            Some("Current coop newer room"));
    }
}
