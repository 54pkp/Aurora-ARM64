//! Strict log, RPC diagnostic, and outbound report redaction for Decky plugins.
//!
//! - P01a.08: Scrub proxy URLs, subscription URLs, Bearer/secret tokens,
//!   WebDAV credentials, and Authorization headers from any RPC logs, error
//!   messages, or diagnostic dumps.
//! - P01b.08: Identify update/upgrade RPCs so cancelling confirmation cancels
//!   all pending upgrade work and never persists an Always-Allow grant.
//! - P09b.09 / P09b.10: Identify outbound report/upload methods and produce
//!   a redacted preview scrubbing usernames, home paths, IPs, SteamIDs, and
//!   tokens before explicit per-action confirmation.

use serde_json::Value;

/// Values, object keys, response headers and error text from a daemon can all
/// contain credentials. Construct a new tree; never serialize the input tree.
pub(super) const CLASH_PLUGIN: &str = "Decky Clash ARM64";

// Existing native-confirmed controls get only their typed acknowledgment;
/// this predicate is a response schema, not authorization to run a method.
pub(super) fn clash_control_ack(method: &str) -> bool {
    matches!(method, "set_core_status" | "kill_core" | "restart_core" | "cancel_upgrade" | "set_external_status")
}

pub(super) fn project_clash_response(route: &str, value: &Value) -> Value {
    use serde_json::{Map, json};
    const LIMIT: usize = 128;
    fn version(v: &Value) -> Option<Value> {
        let s = v.as_str()?;
        let n = s.strip_prefix('v').unwrap_or(s);
        let mut parts = n.split('.');
        for _ in 0..3 {
            let p = parts.next()?;
            if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) { return None; }
        }
        parts.next().is_none().then(|| Value::String(s.to_owned()))
    }
    fn numbers(out: &mut Map<String, Value>, v: &Value, keys: &[&str], max: u64) {
        for &k in keys {
            if let Some(n) = v[k].as_u64().filter(|n| *n <= max) { out.insert(k.into(), n.into()); }
        }
    }
    let mut out = Map::new();
    match route {
        "get_config" | "/configs" => {
            for k in ["status","running","allow-lan","ipv6","override_dns","autostart",
                      "allow_remote_access","skip_steam_download"] {
                if let Some(b) = value[k].as_bool() { out.insert(k.into(), b.into()); }
            }
            numbers(&mut out, value, &["port","mixed-port","socks-port","redir-port","tproxy-port","controller_port"], 65535);
            if let Some(mode @ ("rule"|"direct"|"global")) = value["mode"].as_str() {
                out.insert("mode".into(), mode.into());
            }
            if let Some(mode @ ("fake-ip"|"redir-host")) = value["enhanced_mode"].as_str() {
                out.insert("enhanced_mode".into(), mode.into());
            }
            if let Some(b) = value["tun"]["enable"].as_bool() { out.insert("tun".into(), json!({"enable":b})); }
        }
        "set_core_status" => return match value.as_array().map(Vec::as_slice) {
            Some([Value::Bool(ok),_]) => json!([ok,Value::Null]), _ => Value::Null,
        },
        "get_core_status" | "kill_core" => return value.as_bool().map(Value::Bool).unwrap_or(Value::Null),
        "get_version" => return version(value).unwrap_or(Value::Null),
        "/version" => {
            if let Some(v) = version(&value["version"]) { out.insert("version".into(),v); }
        }
        "/traffic" | "/connections" => {
            numbers(&mut out,value,&["up","down","uploadTotal","downloadTotal"],u64::MAX);
            if let Some(items) = value["connections"].as_array() {
                out.insert("connection_count".into(), json!(items.len()));
            }
        }
        "get_dashboard_list" => {
            // Never relay an arbitrary directory name.
            let Some(a) = value.as_array().filter(|a| a.len() <= LIMIT) else { return Value::Null };
            return Value::Array(a.iter().filter_map(|i| match i.as_str()? {
                name @ ("yacd"|"metacubexd"|"zashboard") => Some(Value::from(name)), _ => None,
            }).collect())
        }
        "get_subscription_list" => {
            let Some(entries) = value.as_object().filter(|m| m.len() <= LIMIT) else { return Value::Null };
            // Free-form names can themselves be URLs/credentials. Supply display
            // aliases only, not selectable backend identifiers or source URLs.
            for (i, (_, sub)) in entries.iter().enumerate() {
                let mut item = Map::new();
                numbers(&mut item,sub,&["count","updated_at"],u64::MAX);
                out.insert(format!("Subscription {}",i+1),Value::Object(item));
            }
        }
        "/proxies" => {
            let Some(entries) = value["proxies"].as_object().filter(|m| m.len() <= LIMIT) else { return Value::Null };
            let mut groups = Map::new();
            for (i, (_, group)) in entries.iter().enumerate() {
                let Some(options) = group["all"].as_array().filter(|a| a.len() <= LIMIT) else { continue };
                let label = |idx: usize| format!("Option {}",idx+1);
                let mut safe = Map::new();
                safe.insert("all".into(),Value::Array((0..options.len()).map(|n| Value::String(label(n))).collect()));
                if let Some(selected) = group["now"].as_str()
                    && let Some(idx) = options.iter().position(|item| item.as_str() == Some(selected)) {
                    safe.insert("now".into(),label(idx).into());
                }
                if let Some(ms) = group["history"].as_array().and_then(|a| a.last())
                    .and_then(|v| v["delay"].as_u64()).filter(|n| *n <= 60000) {
                    safe.insert("delay".into(),ms.into());
                }
                groups.insert(format!("Group {}",i+1),Value::Object(safe));
            }
            out.insert("proxies".into(),Value::Object(groups));
        }
        _ => return Value::Null,
    }
    if !value.is_object() { return Value::Null; }
    Value::Object(out)
}

/// Reviewed view of a native-confirmed Armada 0.1.0 startup reply. Build a
/// bounded tree of typed UI data. In particular, do not descend into arbitrary
/// maps/lists or forward environment variables, labels, device paths or errors.
/// The frontend runs a compatibility migration on startup: if a selector can't
/// be represented faithfully, reject the reply instead of inventing a default.
pub(super) fn sanitize_armada_initial_config(value: &Value) -> Value {
    use serde_json::{Map, json};

    fn token(value: &Value, options: &[&'static str]) -> Option<Value> {
        let input = value.as_str()?;
        options.iter().find(|&&s| s == input).map(|&s| Value::from(s))
    }
    fn compat_tool_token(value: &Value) -> Option<Value> {
        let input = value.as_str()?;
        if input.is_empty() {
            return Some(Value::from(""));
        }
        if input.len() > 96
            || input.starts_with(' ')
            || input.ends_with(' ')
            || input.contains("..")
            || !input.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b' '))
        {
            return None;
        }
        Some(Value::from(input))
    }
    fn settings(value: &Value) -> Option<Value> {
        let raw = value.as_object()?;
        let mut out = Map::new();
        for k in ["enabled", "autoApplyCompat"] {
            if let Some(v) = raw.get(k) {
                out.insert(k.into(), Value::Bool(v.as_bool()?));
            }
        }
        for k in ["steamCompatTool", "windowsCompatTool"] {
            if let Some(v) = raw.get(k) {
                out.insert(k.into(), compat_tool_token(v)?);
            }
        }
        Some(Value::Object(out))
    }
    fn tweaks(value: &Value) -> Option<Value> {
        let global = settings(value.get("global")?)?;
        let games = value.get("games")?.as_object()?;
        if games.len() > 512 { return None; }
        let mut out = Map::new();
        for (key, game) in games {
            // The page uses this map to decide which games to migrate.
            // Neither echo arbitrary keys nor silently drop a real override.
            let id = key.parse::<u32>().ok()?;
            if id == 0 || id.to_string() != *key { return None; }
            out.insert(id.to_string(), settings(game)?);
        }
        Some(json!({"global":global, "games":out}))
    }
    fn project(v: &Value) -> Option<Value> {
        let defaults = v.get("protonDefaults")?.as_array()?;
        if defaults.len() > 16 { return None; }
        let defaults = defaults.iter().map(compat_tool_token).collect::<Option<Vec<_>>>()?;
        let mut out = json!({
            "tweaks": tweaks(v.get("tweaks")?)?,
            "tweaksDefaults": tweaks(v.get("tweaksDefaults")?)?,
            "protonDefaults": defaults,
        });
        for k in ["rgbSupported", "hdrSupported", "autoHdrSupported"] {
            if let Some(b) = v[k].as_bool() { out[k] = b.into(); }
        }
        if let Some(raw_soc) = v["cpuDeviceClass"].as_str() {
            let lower = raw_soc.to_ascii_lowercase();
            if matches!(lower.as_str(), "" | "sm8750" | "sm8650" | "sm8550" | "synthetic") {
                out["cpuDeviceClass"] = Value::from(lower);
            }
        }
        if v["perf"].is_object() {
            let mut perf = json!({});
            if let Some(n) = v["perf"]["cpuCount"].as_u64().filter(|n| (1..=256).contains(n)) {
                perf["cpuCount"] = n.into();
            }
            for (key, known) in [
                ("schedulers", &["eevdf", "cosmos", "lavd"][..]),
                ("governors", &["performance", "powersave", "schedutil", "ondemand", "conservative"][..]),
            ] {
                if let Some(items) = v["perf"][key].as_array().filter(|a| a.len() <= 16) {
                    perf[key] = Value::Array(items.iter().filter_map(|i| token(i, known)).collect());
                }
            }
            out["perf"] = perf;
        }
        // The front-end picker dereferences envPresets.length. Return only
        // selectable public entries, with an explicit indication if any are
        // hidden; this is not a claim about the device's installed inventory.
        let mut withheld = Vec::new();
        if let Some(presets) = v["envPresets"].as_array() {
            out["envPresets"] = json!([]);
            if !presets.is_empty() { withheld.push("envPresets"); }
        } else { return None; }
        if let Some(drivers) = v["turnipDrivers"].as_array() {
            let mut public = Vec::new();
            if drivers.len() <= 128 && drivers.iter().any(|d| d["id"].as_str() == Some("stable")) {
                public.push(json!({"id":"stable"}));
            }
            if public.len() != drivers.len() { withheld.push("turnipDrivers"); }
            out["turnipDrivers"] = Value::Array(public);
        }
        if let Some(profiles) = v["fexProfiles"].as_object() {
            // Preset labels and raw FEX settings are administrator-controlled.
            out["fexProfiles"] = json!({});
            if !profiles.is_empty() { withheld.push("fexProfiles"); }
        }
        if let Some(games) = v["installedGames"].as_array() {
            if games.is_empty() { out["installedGames"] = json!([]); }
            else { withheld.push("installedGames"); }
        }
        if !withheld.is_empty() { out["_auroraWithheld"] = json!(withheld); }
        Some(out)
    }
    project(value).unwrap_or(Value::Null)
}

const REDACTED: &str = "[REDACTED]";
const REDACTED_URL: &str = "[REDACTED_URL]";
const REDACTED_USER: &str = "[REDACTED_USER]";
const REDACTED_IP: &str = "[REDACTED_IP]";
const REDACTED_STEAMID: &str = "[REDACTED_STEAMID]";
const REDACTED_CRED: &str = "[REDACTED_CRED]";

/// Maximum preview characters shown on the native confirmation sheet for an
/// outbound diagnostic report.
const MAX_REPORT_PREVIEW_CHARS: usize = 1024;

const URL_SCHEMES: &[&str] = &[
    "https://",
    "http://",
    "socks5h://",
    "socks5://",
    "socks4a://",
    "socks4://",
    "socks://",
    "webdavs://",
    "webdav://",
    "davs://",
    "dav://",
    "wss://",
    "ws://",
    "ftps://",
    "ftp://",
    "vmess://",
    "vless://",
    "trojan://",
    "hysteria2://",
    "hysteria://",
    "hy2://",
    "tuic://",
    "wireguard://",
    "wg://",
    "ssr://",
    "ss://",
];

const SENSITIVE_LOG_KEYS: &[&str] = &[
    "proxy-authorization",
    "proxy_authorization",
    "authorization",
    "webdav_password",
    "webdav_pass",
    "webdav_username",
    "webdav_user",
    "webdav_url",
    "webdav_secret",
    "webdav_token",
    "dav_password",
    "dav_pass",
    "dav_username",
    "dav_user",
    "subscription_url",
    "subscribe_url",
    "sub_url",
    "clash_secret",
    "controller_secret",
    "external_controller",
    "proxy_username",
    "proxy_user",
    "proxy-user",
    "proxyuserpwd",
    "proxyuser",
    "proxy_password",
    "proxy_pass",
    "proxy-password",
    "proxy-pass",
    "proxypassword",
    "proxypass",
    "proxy_url",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "socks_proxy",
    "access_token",
    "refresh_token",
    "auth_token",
    "x-auth-token",
    "x-api-key",
    "api_key",
    "apikey",
    "secret_key",
    "private_key",
    "client_secret",
    "set-cookie",
    "cookie",
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "bearer",
    "credential",
    "credentials",
    "session_id",
    "session_key",
    "id_token",
    "signed_url",
    "jwt",
];

const REPORT_USER_KEYS: &[&str] = &[
    "account_name",
    "accountname",
    "persona_name",
    "personaname",
    "username",
    "user_name",
    "user",
    "login",
];

const REPORT_STEAMID_KEYS: &[&str] = &[
    "steam_id",
    "steamid",
    "account_id",
    "accountid",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RedactionSummary {
    pub urls_and_secrets: usize,
    pub users_and_paths: usize,
    pub ip_addresses: usize,
    pub steam_ids: usize,
}

impl RedactionSummary {
    pub(super) fn total(self) -> usize {
        self.urls_and_secrets
            .saturating_add(self.users_and_paths)
            .saturating_add(self.ip_addresses)
            .saturating_add(self.steam_ids)
    }

    pub(super) fn merge(&mut self, other: Self) {
        self.urls_and_secrets = self.urls_and_secrets.saturating_add(other.urls_and_secrets);
        self.users_and_paths = self.users_and_paths.saturating_add(other.users_and_paths);
        self.ip_addresses = self.ip_addresses.saturating_add(other.ip_addresses);
        self.steam_ids = self.steam_ids.saturating_add(other.steam_ids);
    }

    pub(super) fn label(self) -> String {
        let total = self.total();
        if total == 0 {
            "Redaction preview: 0 sensitive items found".to_owned()
        } else {
            format!(
                "Redacted {total} item(s): {} secret/URL, {} user/path, {} IP, {} SteamID",
                self.urls_and_secrets, self.users_and_paths, self.ip_addresses, self.steam_ids
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RedactedReportPreview {
    pub preview_text: String,
    pub summary: RedactionSummary,
}

/// Split an ASCII identifier on `_`, `-`, `.`, and camelCase boundaries into
/// lowercase tokens.
fn identifier_tokens(method: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = method.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        let split_camel = idx > 0
            && ch.is_ascii_uppercase()
            && chars[idx - 1].is_ascii_lowercase()
            && !current.is_empty();
        if split_camel {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(ch.to_ascii_lowercase());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Returns `true` for plugin RPC methods that perform an update or upgrade
/// action (e.g., `upgrade_core`, `update_mihomo`, `apply_update`,
/// `download_update`, `self_update`). Read-only status queries such as
/// `update_state` or `get_update_status` return `false`.
pub(super) fn is_update_or_upgrade_method(method: &str) -> bool {
    let trimmed = method.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("update_state") {
        return false;
    }
    let tokens = identifier_tokens(trimmed);
    if tokens.is_empty() {
        return false;
    }
    if matches!(
        tokens[0].as_str(),
        "get" | "list" | "read" | "query" | "poll" | "is" | "has"
    ) {
        return false;
    }
    if tokens.iter().any(|t| matches!(t.as_str(), "upgrade" | "upgrades")) {
        return true;
    }
    let has_update = tokens.iter().any(|t| matches!(t.as_str(), "update" | "updates"));
    if !has_update {
        return false;
    }
    tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "apply"
                | "install"
                | "download"
                | "start"
                | "run"
                | "self"
                | "trigger"
                | "perform"
                | "do"
                | "core"
                | "mihomo"
                | "clash"
                | "plugin"
                | "binary"
                | "kernel"
                | "geoip"
                | "geosite"
                | "rules"
                | "subscription"
                | "sub"
                | "check"
        )
    })
}

/// Returns `true` for plugin RPC methods that transmit, upload, submit, or
/// export diagnostic reports, logs, crash dumps, or telemetry externally.
pub(super) fn is_outbound_report_method(method: &str) -> bool {
    let tokens = identifier_tokens(method.trim());
    if tokens.is_empty() {
        return false;
    }
    let has_outbound_verb = tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "upload" | "send" | "submit" | "publish" | "post" | "share" | "export"
        )
    });
    let has_report_noun = tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "report"
                | "reports"
                | "diagnostic"
                | "diagnostics"
                | "diag"
                | "log"
                | "logs"
                | "bundle"
                | "dump"
                | "crash"
                | "telemetry"
                | "feedback"
                | "issue"
                | "support"
                | "bug"
        )
    });
    if has_outbound_verb && has_report_noun {
        return true;
    }
    // Also catch `report_issue` / `report_bug` / `report_crash`.
    tokens.first().map(String::as_str) == Some("report")
        && tokens
            .iter()
            .skip(1)
            .any(|t| matches!(t.as_str(), "issue" | "bug" | "crash" | "error" | "diagnostic" | "diagnostics"))
}

fn contains_bidi_or_zero_width(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        )
    })
}

fn is_url_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b'\\' | b')' | b']' | b'}' | b',' | b';' | b'<' | b'>'
        )
}

fn is_value_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'"' | b'\'' | b'&' | b';' | b',' | b'}' | b']' | b')' | b'<' | b'>'
        )
}

fn is_token_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || (!bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_' && bytes[idx - 1] != b'-')
}

fn redact_urls(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = URL_SCHEMES
            .iter()
            .find(|scheme| lower_bytes[i..].starts_with(scheme.as_bytes()));
        if let Some(scheme) = matched {
            let mut end = i + scheme.len();
            while end < bytes.len() && !is_url_delimiter(bytes[end]) {
                end += 1;
            }
            out.push_str(REDACTED_URL);
            *count = count.saturating_add(1);
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_auth_headers_and_schemes(input: &str, count: &mut usize) -> String {
    let mut current = redact_header_lines(input, count);
    current = redact_auth_schemes(&current, count);
    current
}

fn redact_header_lines(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let headers = ["proxy-authorization:", "authorization:"];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = if is_token_boundary_before(bytes, i) {
            headers
                .iter()
                .find(|h| lower_bytes[i..].starts_with(h.as_bytes()))
        } else {
            None
        };
        if let Some(header) = matched {
            out.push_str(&input[i..i + header.len()]);
            i += header.len();
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let quote = if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                Some(q)
            } else {
                None
            };
            while i < bytes.len() {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == q {
                        break;
                    }
                } else if matches!(b, b'\r' | b'\n' | b',' | b';' | b'}' | b']') {
                    break;
                }
                i += 1;
            }
            out.push_str(REDACTED);
            *count = count.saturating_add(1);
            if let Some(q) = quote
                && i < bytes.len()
                && bytes[i] == q
            {
                out.push(q as char);
                i += 1;
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_auth_schemes(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let schemes = ["bearer ", "basic ", "token "];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = if is_token_boundary_before(bytes, i) {
            schemes
                .iter()
                .find(|s| lower_bytes[i..].starts_with(s.as_bytes()))
        } else {
            None
        };
        if let Some(scheme) = matched {
            let val_start = i + scheme.len();
            let mut end = val_start;
            while end < bytes.len() && !is_value_delimiter(bytes[end]) {
                end += 1;
            }
            let val = &input[val_start..end];
            if !val.is_empty() && val != REDACTED {
                out.push_str(&input[i..val_start]);
                out.push_str(REDACTED);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn same_field_name(left: &str, right: &str) -> bool {
    let normalized = |b: u8| !matches!(b, b'-' | b'_' | b'.');
    left.bytes().filter(|b| normalized(*b)).map(|b| b.to_ascii_lowercase())
        .eq(right.bytes().filter(|b| normalized(*b)).map(|b| b.to_ascii_lowercase()))
}

fn redact_key_values(input: &str, keys: &[&str], placeholder: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut after_key = i;
        if is_token_boundary_before(bytes, i) && bytes[i].is_ascii_alphabetic() {
            while after_key < bytes.len() && (bytes[after_key].is_ascii_alphanumeric()
                || matches!(bytes[after_key], b'_' | b'-' | b'.'))
            {
                after_key += 1;
            }
        }
        if after_key != i && keys.iter().any(|k| same_field_name(&input[i..after_key], k)) {
            let mut j = after_key;
            // Allow optional closing quote around JSON key: "password": "secret"
            if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
                j += 1;
            }
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b'=' | b':') {
                j += 1;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                let quote = if j < bytes.len() && matches!(bytes[j], b'"' | b'\'') {
                    let q = bytes[j];
                    j += 1;
                    Some(q)
                } else {
                    None
                };
                let val_start = j;
                // An earlier redaction pass may already have replaced this
                // whole value. Require a complete marker and a real boundary.
                let marker = [REDACTED, REDACTED_URL, REDACTED_USER, REDACTED_IP, REDACTED_STEAMID, REDACTED_CRED]
                    .into_iter().find(|tag| input[j..].starts_with(*tag));
                if let Some(tag) = marker {
                    let end = j + tag.len();
                    let whole = match (bytes.get(end), quote) {
                        (None, None) => true,
                        (Some(&next), Some(q)) => next == q,
                        (Some(&next), None) => is_value_delimiter(next),
                        _ => false,
                    };
                    if whole {
                        out.push_str(&input[i..end]);
                        i = end;
                        continue;
                    }
                    // Not a complete marker: consume its closing bracket and
                    // continue scrubbing the rest of the untrusted value.
                    j = end;
                }
                while j < bytes.len() {
                    let b = bytes[j];
                    if let Some(q) = quote {
                        if b == b'\\' && j + 1 < bytes.len() {
                            j += 2;
                            continue;
                        }
                        if b == q {
                            break;
                        }
                    } else if is_value_delimiter(b) {
                        break;
                    }
                    j += 1;
                }
                let val = &input[val_start..j];
                if !val.is_empty() && val != placeholder {
                    out.push_str(&input[i..val_start]);
                    out.push_str(placeholder);
                    *count = count.saturating_add(1);
                    if let Some(q) = quote
                        && j < bytes.len()
                        && bytes[j] == q
                    {
                        out.push(q as char);
                        j += 1;
                    }
                    i = j;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrub bare `user:pass@host` credentials that did not carry a URL scheme.
fn redact_bare_userinfo(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        // Scan a non-whitespace token to see if it matches `user:pass@host`.
        if is_value_delimiter(bytes[i]) {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let start = i;
        while i < bytes.len() && !is_value_delimiter(bytes[i]) {
            i += 1;
        }
        let token = &input[start..i];
        if let Some((userinfo, host)) = token.split_once('@')
            && let Some((user, pass)) = userinfo.split_once(':')
            && !user.is_empty()
            && !pass.is_empty()
            && !host.is_empty()
            && !userinfo.starts_with("[REDACTED")
        {
            out.push_str(REDACTED_CRED);
            out.push('@');
            out.push_str(host);
            *count = count.saturating_add(1);
        } else {
            out.push_str(token);
        }
    }
    out
}

fn redact_home_paths(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let prefixes = [
        "/var/home/",
        "/home/",
        "/users/",
        "c:\\users\\",
        "c:/users/",
        "d:\\users\\",
        "d:/users/",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let matched = prefixes
            .iter()
            .find(|p| lower_bytes[i..].starts_with(p.as_bytes()));
        if let Some(prefix) = matched {
            let user_start = i + prefix.len();
            let mut end = user_start;
            while end < bytes.len()
                && !matches!(
                    bytes[end],
                    b'/' | b'\\' | b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}' | b':' | b' ' | b'\t' | b'\r' | b'\n'
                )
            {
                end += 1;
            }
            let user = &input[user_start..end];
            if !user.is_empty() && !user.starts_with("[REDACTED") {
                out.push_str(&input[i..user_start]);
                out.push_str(REDACTED_USER);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_valid_ipv4(candidate: &str) -> bool {
    let mut parts = candidate.split('.');
    let mut count = 0;
    for part in &mut parts {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if part.len() > 1 && part.starts_with('0') {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn redact_ipv4(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.');
        if boundary && bytes[i].is_ascii_digit() {
            let mut end = i;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let end_boundary = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            let candidate = &input[i..end];
            if end_boundary && is_valid_ipv4(candidate) {
                out.push_str(REDACTED_IP);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_valid_ipv6(candidate: &str) -> bool {
    if candidate.len() < 3 || !candidate.contains(':') {
        return false;
    }
    // Must contain at least two colons (e.g. `::1`, `fe80::1`, `2001:db8::1`).
    if candidate.bytes().filter(|&b| b == b':').count() < 2 {
        return false;
    }
    if candidate.contains(":::") {
        return false;
    }
    let has_double_colon = candidate.contains("::");
    if has_double_colon && candidate.matches("::").count() > 1 {
        return false;
    }
    let groups: Vec<&str> = candidate.split(':').collect();
    if !has_double_colon && groups.len() != 8 {
        return false;
    }
    if has_double_colon && groups.len() > 8 {
        return false;
    }
    if has_double_colon
        && !candidate.starts_with("::")
        && candidate.bytes().filter(|&b| b == b':').count() < 3
        && !candidate.bytes().any(|b| b.is_ascii_digit())
    {
        return false;
    }
    groups
        .iter()
        .all(|g| g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn redact_ipv6(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b':');
        if boundary && (bytes[i].is_ascii_hexdigit() || bytes[i] == b':') {
            let mut end = i;
            while end < bytes.len() && (bytes[end].is_ascii_hexdigit() || bytes[end] == b':') {
                end += 1;
            }
            let end_boundary = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            let candidate = &input[i..end];
            if end_boundary && is_valid_ipv6(candidate) {
                out.push_str(REDACTED_IP);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_steam_ids(input: &str, count: &mut usize) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        // SteamID3: [U:1:12345678]
        if bytes[i..].starts_with(b"[U:1:") {
            let mut end = i + 5;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > i + 5 && end < bytes.len() && bytes[end] == b']' {
                out.push_str(REDACTED_STEAMID);
                *count = count.saturating_add(1);
                i = end + 1;
                continue;
            }
        }
        // SteamID2: STEAM_0:1:12345678
        if bytes[i..].starts_with(b"STEAM_") && i + 10 < bytes.len() {
            let rest = &bytes[i + 6..];
            if rest.len() >= 5
                && matches!(rest[0], b'0'..=b'5')
                && rest[1] == b':'
                && matches!(rest[2], b'0' | b'1')
                && rest[3] == b':'
                && rest[4].is_ascii_digit()
            {
                let mut end = i + 10;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                out.push_str(REDACTED_STEAMID);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        // SteamID64: 17-digit number starting with 7656119
        let boundary = i == 0 || !bytes[i - 1].is_ascii_digit();
        if boundary && bytes[i..].starts_with(b"7656119") {
            let mut end = i;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end - i == 17 {
                out.push_str(REDACTED_STEAMID);
                *count = count.saturating_add(1);
                i = end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_sensitive_json_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    // A provider map can store its username, nodes, and opaque share links
    // under arbitrary short keys. Redact the entire credential-bearing value.
    const GROUPS: &[&str] = &["proxy", "proxies", "proxy-providers", "subscription", "subscriptions", "webdav"];
    GROUPS.iter().any(|k| same_field_name(&lower, k))
        || SENSITIVE_LOG_KEYS.iter().any(|k| lower.contains(k) || same_field_name(&lower, k))
}

fn is_report_user_json_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    REPORT_USER_KEYS.iter().any(|k| lower == *k)
}

fn is_report_steamid_json_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    REPORT_STEAMID_KEYS.iter().any(|k| lower == *k)
}

/// P01a.08: Redact proxy URLs, subscription URLs, Bearer/secret tokens,
/// WebDAV credentials, and Authorization headers from any Decky RPC log,
/// error message, or diagnostic dump.
pub(super) fn redact_log_text(input: &str) -> String {
    let mut count = 0usize;
    redact_log_text_counted(input, &mut count)
}

/// A diagnostic can carry an opaque, multiline private-key envelope under an
/// ordinary text field. Do not parse the key. An incomplete envelope consumes
/// the remainder rather than exposing part of it at the preview boundary.
fn redact_private_key_blocks<'a>(input: &'a str, count: &mut usize) -> std::borrow::Cow<'a, str> {
    const BEGIN: &str = "-----BEGIN ";
    const LABELS: &[&str] = &["PRIVATE KEY", "ENCRYPTED PRIVATE KEY", "OPENSSH PRIVATE KEY",
        "RSA PRIVATE KEY", "EC PRIVATE KEY", "DSA PRIVATE KEY", "PGP PRIVATE KEY BLOCK"];
    if !input.contains(BEGIN) { return std::borrow::Cow::Borrowed(input); }
    let mut rest = input;
    let mut out = String::with_capacity(input.len());
    while let Some(i) = rest.find(BEGIN) {
        out.push_str(&rest[..i]);
        let tail = &rest[i + BEGIN.len()..];
        if let Some((label, payload)) = LABELS.iter().find_map(|&label|
            tail.strip_prefix(label)?.strip_prefix("-----").map(|payload| (label, payload)))
        {
            *count = count.saturating_add(1);
            out.push_str(REDACTED);
            let end = format!("-----END {label}-----");
            rest = payload.split_once(&end).map_or("", |(_, remaining)| remaining);
        } else {
            out.push_str(BEGIN);
            rest = tail;
        }
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn redact_log_text_counted(input: &str, count: &mut usize) -> String {
    let private = redact_private_key_blocks(input, count);
    let step1 = redact_urls(&private, count);
    let step2 = redact_auth_headers_and_schemes(&step1, count);
    let step3 = redact_key_values(&step2, SENSITIVE_LOG_KEYS, REDACTED, count);
    redact_bare_userinfo(&step3, count)
}

/// Redact before truncation: a credential must not become visible at the
/// display boundary. Keep every untrusted log field single-line and bounded.
pub(super) fn safe_log_field(input: &str) -> String {
    redact_log_text(input).chars().take(512)
        .map(|ch| if ch.is_control() || matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}') { ' ' } else { ch })
        .collect()
}

/// P01a.08: Recursively redact sensitive keys and string values in JSON
/// payloads for logs, errors, and diagnostics.
pub(super) fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                // Provider dictionaries may use the subscription URL as the key.
                let safe_key = safe_log_field(k);
                if is_sensitive_json_key(k) {
                    out.insert(safe_key, Value::String(REDACTED.to_owned()));
                } else {
                    out.insert(safe_key, redact_json_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json_value).collect()),
        Value::String(s) => Value::String(redact_log_text(s)),
        other => other.clone(),
    }
}

/// Display only. Unknown query values and opaque fragments can themselves be credentials.
/// The only query *values* we disclose are syntactically verified IP/localhost and port.
/// General RPC logs, reports, subscriptions and proxy URLs retain their stricter whole-URL policy.
fn external_url_display(raw: &str) -> String {
    let hidden = || REDACTED_URL.to_owned();
    let Some((scheme, rest)) = raw.split_once("://") else { return hidden() };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || raw.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || contains_bidi_or_zero_width(raw)
    {
        return hidden();
    }
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (userinfo, server) = match authority.rsplit_once('@') {
        Some((_, server)) => (true, server),
        None => (false, authority),
    };
    // Fail closed on ambiguous authorities (including escaped separators). This formatter
    // is deliberately not an authorization parser and never returns the navigation target.
    let (host, port) = if let Some(bracketed) = server.strip_prefix('[') {
        let Some((ip, suffix)) = bracketed.split_once(']') else { return hidden() };
        if ip.parse::<std::net::Ipv6Addr>().is_err() { return hidden(); }
        let port = if suffix.is_empty() { None } else if let Some(p) = suffix.strip_prefix(':') {
            Some(p)
        } else { return hidden() };
        (ip, port)
    } else {
        let (name, port) = server.split_once(':').map_or((server, None), |(name, p)| (name, Some(p)));
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')) {
            return hidden();
        }
        (name, port)
    };
    if host.is_empty() || port.is_some_and(|p| !valid_display_port(p)) { return hidden(); }
    let mut out = format!("{scheme}://");
    if userinfo { out.push_str(REDACTED); out.push('@'); }
    out.push_str(server);
    let (before_hash, fragment) = tail.split_once('#').map_or((tail, None), |(p, f)| (p, Some(f)));
    let (path, query) = before_hash.split_once('?').map_or((before_hash, None), |(p, q)| (p, Some(q)));
    out.push_str(path);
    if let Some(query) = query {
        out.push('?');
        display_url_fields(query, &mut out);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        let fields = if let Some((_, fields)) = fragment.split_once('?') {
            out.push_str(REDACTED);
            out.push('?');
            fields
        } else { fragment };
        display_url_fields(fields, &mut out);
    }
    out
}

fn valid_display_port(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u16>().is_ok()
}

/// Decode only field names and only ASCII identifiers. Never percent-decode values for display.
fn display_field_name(raw: &str) -> Option<String> {
    if raw.len() > 128 { return None; }
    let mut bytes = raw.bytes();
    let mut name = String::new();
    while let Some(mut b) = bytes.next() {
        if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            b = (hi * 16 + lo) as u8;
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) { return None; }
        name.push(char::from(b.to_ascii_lowercase()));
    }
    Some(name)
}

fn display_url_fields(raw: &str, out: &mut String) {
    let mut first = true;
    for field in raw.split(['&', ';']).filter(|f| !f.is_empty()) {
        if !first { out.push('&'); }
        first = false;
        let Some((raw_name, value)) = field.split_once('=') else { out.push_str(REDACTED); continue };
        let Some(key) = display_field_name(raw_name) else { out.push_str(REDACTED); continue };
        let safe_value = match key.as_str() {
            "hostname" | "host" => value.eq_ignore_ascii_case("localhost") || value.parse::<std::net::IpAddr>().is_ok(),
            "port" => valid_display_port(value),
            "key" | "auth" => false,
            _ if SENSITIVE_LOG_KEYS.iter().any(|k| same_field_name(&key, k)) => false,
            // Arbitrary keys can also be opaque tokens. Don't echo their names or values.
            _ => { out.push_str(REDACTED); continue; }
        };
        out.push_str(&key);
        out.push('=');
        out.push_str(if safe_value { value } else { REDACTED });
    }
}

/// Always produce valid bounded JSON, even if clipping is necessary. This is a display copy;
/// unreviewable input is still rejected by the runtime using the original unsanitized arguments.
pub(super) fn external_url_args_display(args: &[Value]) -> String {
    let shown = match args {
        [arg] => arg.get("url").and_then(Value::as_str).map(external_url_display),
        _ => None,
    }.unwrap_or_else(|| REDACTED_URL.to_owned());
    let mut chars = shown.chars();
    let mut bounded: String = chars.by_ref().take(512).collect();
    if chars.next().is_some() { bounded.push('…'); }
    serde_json::json!([{"url": bounded}]).to_string()
}

/// P01a.08: Format a Decky plugin RPC log or diagnostic entry with strict
/// redaction of all URLs, tokens, WebDAV credentials, and auth headers.
#[allow(dead_code)] // Used by host/loader diagnostic formatting and unit tests.
pub(super) fn format_rpc_diagnostic(plugin: &str, method: &str, args: &[Value], error: Option<&str>) -> String {
    let safe_plugin = safe_log_field(plugin);
    let safe_method = safe_log_field(method);
    let args_str = if method == "open_external_url" {
        external_url_args_display(args)
    } else {
        let safe_args: Vec<Value> = args.iter().map(redact_json_value).collect();
        serde_json::to_string(&safe_args).unwrap_or_else(|_| "[]".to_owned())
    };
    match error {
        Some(err) => format!(
            "decky_rpc plugin={safe_plugin} method={safe_method} args={args_str} error={}",
            safe_log_field(err)
        ),
        None => format!("decky_rpc plugin={safe_plugin} method={safe_method} args={args_str}"),
    }
}

/// P09b.09: Redact an outbound diagnostic report text, scrubbing proxy/sub
/// URLs, tokens, Authorization headers, WebDAV credentials, usernames, home
/// paths, IPv4/IPv6 addresses, and SteamIDs.
pub(super) fn redact_diagnostic_report(input: &str) -> RedactedReportPreview {
    let mut summary = RedactionSummary::default();
    if input.len() > MAX_REPORT_BYTES || contains_bidi_or_zero_width(input) {
        summary.urls_and_secrets = 1;
        return RedactedReportPreview { preview_text: REDACTED.into(), summary };
    }
    let step1 = redact_log_text_counted(input, &mut summary.urls_and_secrets);
    let paths = redact_report_paths(&step1, &mut summary.users_and_paths);
    let step2 = redact_home_paths(&paths, &mut summary.users_and_paths);
    let step3 = redact_key_values(&step2, REPORT_USER_KEYS, REDACTED_USER, &mut summary.users_and_paths);
    let step4 = redact_key_values(&step3, REPORT_STEAMID_KEYS, REDACTED_STEAMID, &mut summary.steam_ids);
    let step5 = redact_steam_ids(&step4, &mut summary.steam_ids);
    let step6 = redact_ipv4(&step5, &mut summary.ip_addresses);
    let preview_text = redact_ipv6(&step6, &mut summary.ip_addresses);
    RedactedReportPreview {
        preview_text,
        summary,
    }
}

const MAX_REPORT_BYTES: usize = 256 * 1024;
const MAX_REPORT_NODES: usize = 8192;
const MAX_REPORT_DEPTH: usize = 32;

fn report_input_bounded(args: &[Value]) -> bool {
    if args.len() > 64 { return false; }
    let mut work: Vec<_> = args.iter().map(|v| (v, 0usize)).collect();
    let (mut nodes, mut bytes) = (0usize, 0usize);
    while let Some((v, depth)) = work.pop() {
        nodes += 1;
        if depth > MAX_REPORT_DEPTH || nodes > MAX_REPORT_NODES { return false; }
        bytes = bytes.saturating_add(8);
        match v {
            Value::String(s) => bytes = bytes.saturating_add(s.len()),
            Value::Array(items) => {
                if items.len() > MAX_REPORT_NODES.saturating_sub(nodes + work.len()) { return false; }
                work.extend(items.iter().map(|v| (v, depth + 1)));
            }
            Value::Object(fields) => {
                if fields.len() > MAX_REPORT_NODES.saturating_sub(nodes + work.len()) { return false; }
                for (k, v) in fields { bytes = bytes.saturating_add(k.len()); work.push((v, depth + 1)); }
            }
            _ => {}
        }
        if bytes > MAX_REPORT_BYTES { return false; }
    }
    true
}

fn report_path_key(key: &str) -> bool {
    let key: String = key.bytes().filter(u8::is_ascii_alphanumeric).map(|b| (b as char).to_ascii_lowercase()).collect();
    matches!(key.as_str(), "path" | "paths" | "file" | "filename" | "homedir" | "directory" | "logdir" | "reportdir" | "workdir" | "cachedir")
        || key.ends_with("path") || key.ends_with("paths") || key.ends_with("directory")
}

fn mask_report_paths(v: &Value, summary: &mut RedactionSummary) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::Array(xs) => Value::Array(xs.iter().map(|x| mask_report_paths(x, summary)).collect()),
        _ => {
            summary.users_and_paths = summary.users_and_paths.saturating_add(1);
            Value::String("[REDACTED_PATH]".into())
        }
    }
}

fn next_report_field(rest: &[u8]) -> bool {
    let n = rest.iter().take(65).take_while(|b| b.is_ascii_alphanumeric() || matches!(**b, b'_' | b'-' | b'.')).count();
    n > 0 && n <= 64 && rest.get(n).is_some_and(|b| matches!(b, b'=' | b':'))
}

fn redact_report_paths(text: &str, count: &mut usize) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|j| bytes[j]);
        let boundary = prev.is_none_or(|b| b.is_ascii_whitespace() || matches!(b, b'=' | b':' | b'"' | b'\'' | b'(' | b'[' | b','));
        if boundary && !bytes[i].is_ascii_whitespace() && local_path_at_start(&text[i..]) {
            let quote = prev.filter(|b| matches!(b, b'"' | b'\''));
            let mut end = i;
            while end < bytes.len() {
                let b = bytes[end];
                if matches!(b, b'\n' | b'\r') || quote == Some(b) { break; }
                if quote.is_none() && b.is_ascii_whitespace() {
                    let mut next = end + 1;
                    while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') { next += 1; }
                    if next_report_field(&bytes[next..]) { break; }
                }
                end += 1;
            }
            out.push_str("[REDACTED_PATH]");
            *count = count.saturating_add(1);
            i = end;
        } else {
            let c = text[i..].chars().next().unwrap();
            out.push(c); i += c.len_utf8();
        }
    }
    out
}

// Opaque local path values in structured reports disclose more than a user
// name: game names, filenames and removable-volume labels can also be private.
fn local_path_value(text: &str) -> bool { local_path_at_start(text.trim()) }

fn local_path_at_start(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    matches!(bytes, [drive,b':',b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
        || trimmed.starts_with("\\\\") || trimmed.starts_with("~/")
        || (trimmed.starts_with('/') && trimmed.as_bytes().get(1).is_some_and(|b| !b.is_ascii_whitespace()))
        || trimmed.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://"))
}

fn redact_report_json_value(value: &Value, summary: &mut RedactionSummary) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_json_key(k) {
                    summary.urls_and_secrets = summary.urls_and_secrets.saturating_add(1);
                    out.insert(k.clone(), Value::String(REDACTED.to_owned()));
                } else if report_path_key(k) {
                    out.insert(k.clone(), mask_report_paths(v, summary));
                } else if is_report_user_json_key(k) {
                    summary.users_and_paths = summary.users_and_paths.saturating_add(1);
                    out.insert(k.clone(), Value::String(REDACTED_USER.to_owned()));
                } else if is_report_steamid_json_key(k) {
                    summary.steam_ids = summary.steam_ids.saturating_add(1);
                    out.insert(k.clone(), Value::String(REDACTED_STEAMID.to_owned()));
                } else {
                    out.insert(k.clone(), redact_report_json_value(v, summary));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_report_json_value(item, summary))
                .collect(),
        ),
        Value::String(s) if local_path_value(s) => {
            summary.users_and_paths = summary.users_and_paths.saturating_add(1);
            Value::String("[REDACTED_PATH]".into())
        }
        Value::String(s) => {
            let redacted = redact_diagnostic_report(s);
            summary.merge(redacted.summary);
            Value::String(redacted.preview_text)
        }
        Value::Number(n) => {
            if let Some(u) = n.as_u64()
                && (76_561_190_000_000_000..=76_561_199_999_999_999).contains(&u)
            {
                summary.steam_ids = summary.steam_ids.saturating_add(1);
                Value::String(REDACTED_STEAMID.to_owned())
            } else {
                Value::Number(n.clone())
            }
        }
        other => other.clone(),
    }
}

/// A map key is part of the wire schema. Replacing it could merge entries or
/// change what the receiver does; refuse the report instead of leaking that key.
fn report_keys_safe(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().all(|(key, value)| {
            !local_path_value(key) && redact_diagnostic_report(key).preview_text.as_str() == key.as_str() && report_keys_safe(value)
        }),
        Value::Array(items) => items.iter().all(report_keys_safe),
        _ => true,
    }
}

/// P09b.09: Build redacted outbound RPC arguments AND a bounded, bidi-safe
/// native confirmation preview for an outbound diagnostic report/upload call.
/// Returns `None` if the input contains bidi/zero-width spoofing characters.
pub(super) fn redact_report_args(args: &[Value]) -> Option<(Vec<Value>, RedactedReportPreview)> {
    if !report_input_bounded(args) { return None; }
    let raw = serde_json::to_string(args).ok()?;
    if raw.len() > MAX_REPORT_BYTES || contains_bidi_or_zero_width(&raw) || !args.iter().all(report_keys_safe) {
        return None;
    }
    let mut summary = RedactionSummary::default();
    let redacted_args: Vec<Value> = args
        .iter()
        .map(|arg| redact_report_json_value(arg, &mut summary))
        .collect();
    let serialized = serde_json::to_string(&redacted_args).ok()?;
    if contains_bidi_or_zero_width(&serialized) {
        return None;
    }
    let preview_text = if serialized.chars().count() > MAX_REPORT_PREVIEW_CHARS {
        let clipped: String = serialized.chars().take(MAX_REPORT_PREVIEW_CHARS).collect();
        format!("{clipped}… [truncated]")
    } else {
        serialized
    };
    Some((
        redacted_args,
        RedactedReportPreview {
            preview_text,
            summary,
        },
    ))
}

#[cfg(test)]
mod tests {
    fn armada_sample() -> serde_json::Value {
        serde_json::json!({
            "tweaks":{"global":{"autoApplyCompat":false},"games":{"42":{"enabled":true,
                "steamCompatTool":"__steam_default__"}}},
            "tweaksDefaults":{"global":{},"games":{}},
            "protonDefaults":["proton-cachyos-11.0-arm64"],
            "hdrSupported":true, "rgbSupported":false, "cpuDeviceClass":"sm8650",
            "perf":{"cpuCount":8,"governors":["schedutil"],"schedulers":["eevdf"]},
            "installedGames":[], "envPresets":[], "turnipDrivers":[], "fexProfiles":{}
        })
    }

    #[test]
    fn armada_projection_keeps_typed_state_and_no_arbitrary_text_at_any_depth() {
        use serde_json::json;
        let clean = armada_sample();
        assert_eq!(super::sanitize_armada_initial_config(&clean), clean);
        let mut raw = clean.clone();
        let injected = json!({
            "authorization":"Bearer synthetic-only", "ssh_private_key":"fixture private key",
            "pAsSwOrD":"fixture password", "opaque":["/run/vela-npu/power",{"token":"do-not-copy"}],
            "/run/vela-npu/power/status":"private-path"
        });
        raw["tweaks"]["global"]["env"] = injected.clone();
        raw["tweaks"]["games"]["42"]["nested"] = json!([[injected.clone()]]);
        raw["tweaksDefaults"]["global"]["credentials"] = injected.clone();
        raw["perf"]["schedulers"] = json!(["eevdf", injected.clone(), ["secret"], "Bearer synthetic-only"]);
        raw["/run/vela-npu/power"] = json!(true);
        raw["secret"] = injected;
        assert_eq!(super::sanitize_armada_initial_config(&raw), clean);
    }

    #[test]
    fn armada_redacted_inventories_are_not_fabricated_empty_or_false() {
        use serde_json::json;
        let mut raw = armada_sample();
        for key in ["envPresets", "turnipDrivers", "installedGames"] {
            raw[key] = json!([{"label":"private label", "nested":["/run/vela-npu/power"]}]);
        }
        raw["fexProfiles"] = json!({"secret-profile":{"config":{"password":"fixture"}}});
        raw["cpuDeviceClass"] = json!("opaque-token");
        raw["rgbSupported"] = json!(["secret"]);
        let safe = super::sanitize_armada_initial_config(&raw);
        for k in ["installedGames","cpuDeviceClass","rgbSupported"] {
            assert!(safe.get(k).is_none(), "{k}");
        }
        assert_eq!(safe["envPresets"], json!([]));
        assert_eq!(safe["turnipDrivers"], json!([]));
        assert_eq!(safe["fexProfiles"], json!({}));
        assert_eq!(safe["_auroraWithheld"], json!(["envPresets","turnipDrivers","fexProfiles","installedGames"]));
        assert_eq!(safe["hdrSupported"], true);
        raw["turnipDrivers"] = json!([{"id":"stable","label":"private"},{"id":"other-sensitive-id"}]);
        assert_eq!(super::sanitize_armada_initial_config(&raw)["turnipDrivers"], json!([{"id":"stable"}]));
    }

    #[test]
    fn armada_bad_migration_inputs_fail_closed_never_synthesize_defaults() {
        use serde_json::{Value, json};
        let src = armada_sample();
        for (path, bad) in [
            ("/tweaks/global/autoApplyCompat", json!("private")),
            ("/tweaks/games/42/steamCompatTool", json!("/run/vela-npu/power")),
            ("/tweaks/games", json!({"private-name": {"enabled":true}})),
            ("/tweaks/games", json!({"00042": {"enabled":true}})),
            ("/tweaksDefaults", json!([])),
            ("/protonDefaults", json!([{"password":"fixture"}])),
            ("/protonDefaults", json!(vec![""; 17])),
        ] {
            let mut raw = src.clone();
            *raw.pointer_mut(path).unwrap() = bad;
            assert_eq!(super::sanitize_armada_initial_config(&raw), Value::Null, "{path}");
        }
        let mut oversized = src.clone();
        oversized["tweaks"]["games"] = Value::Object((1..=513).map(|id| (id.to_string(),json!({}))).collect());
        assert!(super::sanitize_armada_initial_config(&oversized).is_null());
        assert!(super::sanitize_armada_initial_config(&json!({"error":"private backend error"})).is_null());

        // Real Odin 3 installed compat tools (armada-proton, peanuts-direct) and uppercase SM8750
        // must pass cleanly while paths, dotdot traversal, and URLs remain rejected.
        let mut odin = src.clone();
        odin["tweaks"]["games"]["2536520"] = json!({"enabled": true, "steamCompatTool": "armada-proton"});
        odin["tweaks"]["games"]["3012492772"] = json!({"steamCompatTool": "peanuts-direct"});
        odin["cpuDeviceClass"] = json!("SM8750");
        let sanitized = super::sanitize_armada_initial_config(&odin);
        assert_eq!(sanitized["tweaks"]["games"]["2536520"]["steamCompatTool"], json!("armada-proton"));
        assert_eq!(sanitized["tweaks"]["games"]["3012492772"]["steamCompatTool"], json!("peanuts-direct"));
        assert_eq!(sanitized["cpuDeviceClass"], json!("sm8750"));
        for bad_tool in ["../etc/passwd", "https://example.com/tool", "bad\ntool", " leading"] {
            let mut bad = src.clone();
            bad["tweaks"]["games"]["42"]["steamCompatTool"] = json!(bad_tool);
            assert!(super::sanitize_armada_initial_config(&bad).is_null(), "{bad_tool}");
        }
    }

    #[test]
    fn clash_projection_never_copies_untrusted_keys_values_or_headers() {
        use serde_json::{json, Value};
        let raw = json!({"status":true,"mode":"rule","port":7890,"allow-lan":false,
            "secret":"fixture-credential","tun":{"enable":true,"password":"fixture-credential"},
            "authentication":["fixture-credential"],"server":"fixture-credential","version":{"secret":"fixture-credential"}});
        assert_eq!(super::project_clash_response("/configs",&raw),
            json!({"status":true,"mode":"rule","port":7890,"allow-lan":false,"tun":{"enable":true}}));
        let subs = json!({"fixture-credential":{"count":2,"updated_at":100,"url":"fixture-credential"}});
        assert_eq!(super::project_clash_response("get_subscription_list",&subs),
            json!({"Subscription 1":{"count":2,"updated_at":100}}));
        assert_eq!(super::project_clash_response("get_config_value",&raw), Value::Null);
        assert_eq!(super::project_clash_response("get_version",&json!("Bearer fixture")), Value::Null);
        let groups=json!({"proxies":{"fixture-credential":{"all":["fixture-credential"],"now":"fixture-credential"}}});
        assert_eq!(super::project_clash_response("/proxies",&groups),json!({"proxies":{"Group 1":{"all":["Option 1"],"now":"Option 1"}}}));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn p01a_08_redacts_proxy_urls_subscriptions_tokens_webdav_and_auth_headers() {
        let log = concat!(
            "connect failed: proxy=socks5h://alice:s3cr3t@10.0.0.8:1080 ",
            "sub_url=https://airport.example.com/api/v1/client/subscribe?token=abc123xyz ",
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\n",
            "Proxy-Authorization: Basic dXNlcjpwYXNz\n",
            "webdav_url=https://dav.example.com/clash/ webdav_user=odin_dav webdav_pass=hunter2 ",
            "clash_secret=my-top-secret-999"
        );
        let redacted = redact_log_text(log);
        for leaked in [
            "alice",
            "s3cr3t",
            "10.0.0.8",
            "airport.example.com",
            "abc123xyz",
            "eyJhbGciOiJIUzI1NiJ9",
            "dXNlcjpwYXNz",
            "dav.example.com",
            "odin_dav",
            "hunter2",
            "my-top-secret-999",
        ] {
            assert!(!redacted.contains(leaked), "secret leaked in log: {leaked} -> {redacted}");
        }
        assert!(redacted.contains(REDACTED_URL));
        assert!(redacted.contains(REDACTED));
    }

    #[test]
    fn p01a_08_redacts_clash_node_schemes_and_json_rpc_diagnostics() {
        let diag = format_rpc_diagnostic(
            "Decky Clash",
            "save_profile",
            &[json!({
                "subscription_url": "https://sub.provider.net/link/secret-token-42",
                "proxy": "vmess://eyJhZGQiOiIxLjIuMy40In0=",
                "trojan": "trojan://pass123@node.example.org:443#HK",
                "webdav_username": "backup_user",
                "webdav_password": "backup_password",
                "headers": {
                    "Authorization": "Bearer super-secret-jwt",
                    "X-Custom": "safe-value"
                },
                "note": "bare cred user1:pass1@proxy.internal:7890"
            })],
            Some("upstream failed with Bearer raw-token-888 at http://127.0.0.1:9090/configs"),
        );
        for leaked in [
            "sub.provider.net",
            "secret-token-42",
            "eyJhZGQiOiIxLjIuMy40In0=",
            "pass123",
            "node.example.org",
            "backup_user",
            "backup_password",
            "super-secret-jwt",
            "user1:pass1",
            "raw-token-888",
            "127.0.0.1:9090",
        ] {
            assert!(!diag.contains(leaked), "leaked {leaked} in diagnostic: {diag}");
        }
        assert!(diag.contains("safe-value"));
        assert!(diag.contains("Decky Clash"));
    }

    #[test]
    fn p01b_08_update_and_upgrade_method_classification() {
        for method in [
            "upgrade_core",
            "upgrade_mihomo",
            "upgradePlugin",
            "update_core",
            "apply_update",
            "download_update",
            "install_update",
            "self_update",
            "update_subscription",
            "update_geoip",
        ] {
            assert!(is_update_or_upgrade_method(method), "expected upgrade/update method: {method}");
        }
        for safe in [
            "update_state",
            "get_update_status",
            "get_upgrade_info",
            "read_version",
            "set_mode",
            "get_proxies",
        ] {
            assert!(!is_update_or_upgrade_method(safe), "unexpected upgrade/update match: {safe}");
        }
    }

    #[test]
    fn p09b_09_diagnostic_report_redacts_users_home_paths_ips_steamids_and_tokens() {
        let raw = concat!(
            "User=/home/deck/.local/share/vela/log.txt ",
            "Win=C:\\Users\\OdinPlayer\\AppData\\Local\\Vela\\diag.log ",
            "username=odin_player ",
            "local_ip=192.168.1.42 ipv6=fe80::1ff:fe23:4567:890a ",
            "steam64=76561198012345678 steam2=STEAM_0:1:445566 steam3=[U:1:891133] ",
            "Authorization: Bearer vela-secret-token-77 ",
            "proxy=https://user:pass@proxy.example.net:8443/sub ",
            "version=v3.3.1 plugin=0.25.1"
        );
        let preview = redact_diagnostic_report(raw);
        for leaked in [
            "/home/deck/",
            "OdinPlayer",
            "odin_player",
            "192.168.1.42",
            "fe80::1ff:fe23:4567:890a",
            "76561198012345678",
            "STEAM_0:1:445566",
            "[U:1:891133]",
            "vela-secret-token-77",
            "proxy.example.net",
        ] {
            assert!(
                !preview.preview_text.contains(leaked),
                "PII/secret leaked in report preview: {leaked} -> {}",
                preview.preview_text
            );
        }
        // Benign version strings must stay readable.
        assert!(preview.preview_text.contains("v3.3.1"));
        assert!(preview.preview_text.contains("0.25.1"));
        assert!(preview.summary.urls_and_secrets >= 2);
        assert!(preview.summary.users_and_paths >= 3);
        assert!(preview.summary.ip_addresses >= 2);
        assert!(preview.summary.steam_ids >= 3);
    }

    #[test]
    fn p09b_09_outbound_report_args_scrub_nested_json_and_reject_bidi() {
        let args = vec![json!({
            "username": "deck",
            "steamId": 76561198000012345u64,
            "path": "/home/deck/homebrew/logs/vela.log",
            "ip": "10.20.30.40",
            "token": "secret-abc",
            "note": "ok"
        })];
        let (redacted_args, preview) = redact_report_args(&args).expect("valid report args");
        let serialized = serde_json::to_string(&redacted_args).unwrap();
        for leaked in ["\"deck\"", "76561198000012345", "/home/deck/", "10.20.30.40", "secret-abc"] {
            assert!(!serialized.contains(leaked), "leaked {leaked} in {serialized}");
            assert!(!preview.preview_text.contains(leaked), "leaked {leaked} in preview");
        }
        assert!(preview.summary.total() >= 5);

        // Bidi spoofing in outbound report payload must be rejected.
        assert!(redact_report_args(&[json!("\u{202e}fake")]).is_none());
    }

    #[test]
    fn vela_0251_pending_postgame_report_scrubs_nested_args_before_counting_and_clipping() {
        // Only deliberately non-secret fixture strings. No plugin, file or report service is used.
        let args = [
            json!({"plugin":"Vela","version":"0.25.1","event":"postgame","state":"pending"}),
            json!([{"paths":["/home/vela-fixture/Private/game-note.txt", r"C:\Users\FixturePlayer\Hidden\session.etl"],
                    "steamId":76561198000000001u64,
                    "headers":{"authorization":"Bearer NOT-A-REAL-AUTH-TOKEN"},
                    "tls":{"privateKey":"not-a-real-key-field"},
                    "notes":["before\n-----BEGIN PRIVATE KEY-----\nnot-a-real-pem-body\n-----END PRIVATE KEY-----\nafter"]}]),
            json!("界".repeat(MAX_REPORT_PREVIEW_CHARS + 13)),
            json!({"late":{"file":"/run/media/fictional-volume/secret-dump.bin",
                    "note":"Bearer NOT-A-REAL-LATE-TOKEN","id":76561198000000002u64}})
        ];
        let original = args.clone();
        let (safe, preview) = redact_report_args(&args).unwrap();
        assert_eq!(args,original);
        let wire = serde_json::to_string(&safe).unwrap();
        for output in [&wire, &preview.preview_text] {
            for private in ["vela-fixture","game-note.txt","FixturePlayer","session.etl","fictional-volume",
                "secret-dump.bin","7656119800000000","NOT-A-REAL-","not-a-real-key","not-a-real-pem",
                "BEGIN PRIVATE KEY","END PRIVATE KEY"] { assert!(!output.contains(private)); }
            for public in ["Vela","0.25.1","postgame","pending"] { assert!(output.contains(public)); }
        }
        assert_eq!(safe[1][0]["paths"],json!(["[REDACTED_PATH]","[REDACTED_PATH]"]));
        assert_eq!(safe[1][0]["notes"][0],json!("before\n[REDACTED]\nafter"));
        assert_eq!(safe[3]["late"]["id"],json!(REDACTED_STEAMID));
        assert_eq!(preview.summary.urls_and_secrets,4);
        assert_eq!(preview.summary.users_and_paths,3);
        assert_eq!(preview.summary.steam_ids,2);
        assert_eq!(preview.summary.ip_addresses,0);
        assert_eq!(preview.summary.total(),9);
        assert_eq!(preview.preview_text,format!("{}… [truncated]",
            wire.chars().take(MAX_REPORT_PREVIEW_CHARS).collect::<String>()));
        assert!(redact_report_args(&[json!({"/run/media/private-fixture/name":true})]).is_none());
        let partial = redact_diagnostic_report("retained -----BEGIN PRIVATE KEY-----\nnot-a-real-partial");
        assert_eq!(partial.preview_text,"retained [REDACTED]");
        assert_eq!(partial.summary.urls_and_secrets,1);
    }

    #[test]
    fn fictional_report_omits_complete_paths_relative_attachment_names_and_session_values() {
        let args = [json!({
            "plugin":"Vela", "version":"0.25.1",
            "files":[{"reportPath":"fixture folder/fixture-note.txt"}],
            "notes":r#"work="/opt/fixture folder/fixture name" version=0.25.1"#,
            "status":"log=/tmp/fixture message.txt state=ready",
            "session_id":"synthetic-marker-only", "details":{"jwt":"dummy-marker-only"}
        })];
        let (wire, shown) = redact_report_args(&args).unwrap();
        let payload = serde_json::to_string(&wire).unwrap();
        for output in [&payload, &shown.preview_text] {
            for marker in ["fixture folder", "fixture-note", "fixture name", "fixture message", "synthetic-marker-only", "dummy-marker-only"] {
                assert!(!output.contains(marker));
            }
            assert!(output.contains("0.25.1") && output.contains("state=ready"));
        }
        assert_eq!(wire[0]["files"][0]["reportPath"], "[REDACTED_PATH]");
        assert_eq!(shown.summary.users_and_paths, 3);
        assert_eq!(shown.summary.urls_and_secrets, 2);
        let mut nested = json!(true);
        for _ in 0..MAX_REPORT_DEPTH + 1 { nested = Value::Array(vec![nested]); }
        assert!(redact_report_args(&[nested]).is_none());
        assert!(redact_report_args(&[json!("x".repeat(MAX_REPORT_BYTES + 1))]).is_none());
    }

    #[test]
    fn p09b_10_outbound_report_method_classification() {
        for method in [
            "upload_diagnostic_report",
            "send_diagnostics",
            "submit_report",
            "upload_logs",
            "export_diagnostics",
            "send_telemetry",
            "upload_crash_dump",
            "report_issue",
            "publishReport",
        ] {
            assert!(is_outbound_report_method(method), "expected outbound report method: {method}");
        }
        for local_only in [
            "get_diagnostics",
            "read_logs",
            "list_reports",
            "clear_cache",
            "set_mode",
        ] {
            assert!(!is_outbound_report_method(local_only), "unexpected outbound report match: {local_only}");
        }
    }
}

#[cfg(test)]
mod wave4_tests {
    use super::*;

    #[test]
    fn nested_provider_data_and_private_report_keys_stay_local() {
        let args = [serde_json::json!({
            "webdav": {"user": "fixture-a", "folder": "fixture-b"},
            "proxyProviders": {"demo": {"server": "fixture-c"}},
            "subscriptionURL": "fixture-d",
            "message": "webdavUser=\"fixture-e\\\"fixture-f\" proxy-user=fixture-g",
            "state": "offline"
        })];
        let log = format_rpc_diagnostic("Demo", "inspect", &args, None);
        let (safe, preview) = redact_report_args(&args).unwrap();
        let wire = serde_json::to_string(&safe).unwrap();
        for output in [&log, &preview.preview_text, &wire] {
            assert!(output.contains("offline"));
            assert!(!output.contains("fixture-"));
        }
        assert_eq!(redact_log_text("subscriptionUrl=https://example.invalid/demo"), "subscriptionUrl=[REDACTED_URL]");
        assert!(!redact_log_text("webdavUser=[REDACTED]fixture-tail").contains("fixture-tail"));
        let private_key = [serde_json::json!({"https://example.invalid/fixture-key": "offline"})];
        assert!(redact_report_args(&private_key).is_none());
        assert!(!format_rpc_diagnostic("Demo", "inspect", &private_key, None).contains("fixture-key"));
    }

    #[test]
    fn synthetic_proxy_fields_never_escape_the_runtime_logger() {
        let args = [serde_json::json!({
            "proxy_username": "demo-proxy-user", "proxyPassword": "demo-proxy-word",
            "endpoint": "testuser:testword@localhost", "result": "ok"
        })];
        let log = format_rpc_diagnostic("Sample\nPlugin", "sample_status", &args, Some("proxy_user=mock-user"));
        for sample in ["demo-proxy-user", "demo-proxy-word", "testword", "mock-user", "\n"] {
            assert!(!log.contains(sample));
        }
        assert!(log.contains("ok"));
        assert_eq!(safe_log_field(&"x".repeat(700)).chars().count(), 512);
    }
}

#[cfg(test)]
mod wave10_url_tests {
    use super::*;

    #[test]
    fn credentials_never_survive_url_components() {
        let inputs = [
            ("http://127.0.0.1:9090/ui/yacd/?hostname=127.0.0.1&port=9090&secret=fixture-one",
             "http://127.0.0.1:9090/ui/yacd/?hostname=127.0.0.1&port=9090&secret=[REDACTED]"),
            ("https://example.invalid/?secret=fixture-one&token=fixture-two",
             "https://example.invalid/?secret=[REDACTED]&token=[REDACTED]"),
            ("https://fixture-user:fixture-pass@[::1]:9443/p#access_token=fixture-three",
             "https://[REDACTED]@[::1]:9443/p#access_token=[REDACTED]"),
            ("https://example.invalid/p?%61pI_KeY=fixture-one;AuTh=fixture-two#/page?bearer=fixture-three",
             "https://example.invalid/p?api_key=[REDACTED]&auth=[REDACTED]#[REDACTED]?bearer=[REDACTED]"),
            ("https://example.invalid/?password=fixture-one&passwd=fixture-two&apikey=fixture-three&key=fixture-four#fixture-fragment",
             "https://example.invalid/?password=[REDACTED]&passwd=[REDACTED]&apikey=[REDACTED]&key=[REDACTED]#[REDACTED]"),
        ];
        for (input, expected) in inputs {
            let out = external_url_display(input);
            assert_eq!(out, expected);
            assert!(!out.contains("fixture"));
            assert_eq!(external_url_display(&out), out);
        }
    }

    #[test]
    fn ambiguous_or_opaque_url_material_fails_closed() {
        for raw in ["https://fixture.invalid\\@target.invalid/p", "file://fixture.invalid/p",
                    "https://[::1]fixture-target/p", "http://localhost:fixture-port/", "https://a.invalid/\u{202e}fixture"] {
            assert_eq!(external_url_display(raw), REDACTED_URL);
        }
        for raw in ["https://example.invalid/?opaque=fixture&port=fixture#fixture",
                    "https://example.invalid/?hostname=localhost%26secret%3Dfixture",
                    "https://example.invalid/?%broken=fixture",
                    "https://example.invalid/#/fixture?password=fixture%26token%3Dfixture"] {
            assert!(!external_url_display(raw).contains("fixture"));
        }
        // Strict redaction remains the default for every OTHER method and for outbound reports.
        assert_eq!(redact_log_text("https://example.invalid/fixture"), REDACTED_URL);
    }
}
