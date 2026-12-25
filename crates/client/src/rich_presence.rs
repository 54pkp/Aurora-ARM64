//! Game-owned Steam Rich Presence dictionaries and bounded display expansion.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use model::AppId;
use net::Connection;

const RPC: &str = "Community.GetAppRichPresenceLocalization#1";
const CACHE_CAPACITY: usize = 64;
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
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
    (!language.is_empty() && language.len() <= 32 && language.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .then(|| language.to_ascii_lowercase())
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
    let mut matching = response.token_lists.into_iter()
        .filter(|list| list.language.eq_ignore_ascii_case(language));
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
    if !conn.is_logged_on() {
        return None;
    }
    let request = LocalizationRequest { appid, language };
    let response: LocalizationResponse = conn.call(RPC, &request).await.ok()?;
    select_dictionary(response, request.appid, &request.language)
}

type CacheKey = (AppId, String);

/// Session-owned LRU with bounded entry count, bounded dictionaries and TTL.
#[derive(Default)]
pub struct RichPresenceCache {
    entries: HashMap<CacheKey, (Instant, Arc<Tokens>)>,
    order: VecDeque<CacheKey>,
}

impl RichPresenceCache {
    pub async fn fetch(&mut self, conn: &Connection, app_id: AppId, language: &str) -> Option<Arc<Tokens>> {
        let key = (app_id, canonical_language(language)?);
        if let Some(tokens) = self.get(&key) {
            return Some(tokens);
        }
        let tokens = Arc::new(fetch(conn, app_id, &key.1).await?);
        self.insert(key, Arc::clone(&tokens));
        Some(tokens)
    }

    fn get(&mut self, key: &CacheKey) -> Option<Arc<Tokens>> {
        let (created, tokens) = self.entries.get(key)?;
        if created.elapsed() >= CACHE_TTL {
            self.entries.remove(key);
            self.order.retain(|entry| entry != key);
            return None;
        }
        let tokens = Arc::clone(tokens);
        self.touch(key);
        Some(tokens)
    }

    fn insert(&mut self, key: CacheKey, tokens: Arc<Tokens>) {
        if self.entries.len() >= CACHE_CAPACITY && !self.entries.contains_key(&key)
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.touch(&key);
        self.entries.insert(key, (Instant::now(), tokens));
    }

    fn touch(&mut self, key: &CacheKey) {
        self.order.retain(|entry| entry != key);
        self.order.push_back(key.clone());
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
                let value = self.params.get(name)
                    .or_else(|| self.params.get(&name.to_ascii_lowercase()))?;
                // A remote player-supplied parameter is literal display data.
                Self::push(output, value)?;
                input = &tail[end + 1..];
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
    fn cache_keys_by_app_language_and_evicts_least_recently_used() {
        let mut cache = RichPresenceCache::default();
        let tokens = Arc::new(Tokens::new());
        for app_id in 1..=CACHE_CAPACITY as AppId {
            cache.insert((app_id, "english".into()), Arc::clone(&tokens));
        }
        assert!(cache.get(&(1, "english".into())).is_some());
        assert!(cache.get(&(1, "french".into())).is_none());
        cache.insert((1, "french".into()), tokens);
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
        assert!(cache.get(&(2, "english".into())).is_none());
        assert!(cache.get(&(1, "english".into())).is_some());
        assert!(cache.get(&(1, "french".into())).is_some());
    }
}
