//! K09 first-phase Wine Cellar protocol projection.
//!
//! Nothing is passed through as a raw frame. Client -> backend only a rebuilt
//! read-only `RequestState`; backend -> client only a projected `UpdateState`
//! or a bounded `Notification`. Every field the original frontend reads is
//! validated and rebuilt, unknown fields are dropped, and unsafe URLs, text,
//! numbers, sizes and rates are rejected. All writes (Task, install/uninstall,
//! update checks, cancellation) are refused before any backend write.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub(super) const MAX_CLIENT_FRAME: usize = 128 * 1024;
pub(super) const MAX_REQUEST_STATE: usize = 64 * 1024;
pub(super) const MAX_BACKEND_FRAME: usize = 2 * 1024 * 1024;
pub(super) const MAX_PROJECTED_STATE: usize = 1024 * 1024;
pub(super) const MAX_NOTIFICATION_CHARS: usize = 512;
pub(super) const MAX_TOOLS: usize = 128;
pub(super) const MAX_FLAVORS: usize = 8;
pub(super) const MAX_RELEASES_PER_FLAVOR: usize = 256;
pub(super) const MAX_RELEASES_TOTAL: usize = 512;
pub(super) const MAX_RELEASE_ASSETS: usize = 64;
pub(super) const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024 * 1024;
pub(super) const MAX_INSTALLED: usize = 512;
pub(super) const MAX_GAMES: usize = 512;
pub(super) const MAX_TASK_QUEUE: usize = 256;
pub(super) const MAX_NAME_CHARS: usize = 256;
pub(super) const MAX_DISPLAY_CHARS: usize = 200;
pub(super) const MAX_RELEASE_BODY_CHARS: usize = 64 * 1024;
pub(super) const MAX_URL_CHARS: usize = 2048;
pub(super) const MAX_UNIX_SECONDS: u64 = 1 << 53;
pub(super) const MAX_REQUEST_STATES: u8 = 8;
pub(super) const REQUEST_STATE_INTERVAL: Duration = Duration::from_secs(2);

pub(super) const FLAVORS: [&str; 5] = ["Unknown", "ProtonGE", "Luxtorpeda", "Boxtron", "SteamTinkerLaunch"];
const PROGRESS_STATES: [&str; 4] = ["Waiting", "Downloading", "Extracting", "Cancelling"];
const UPDATER_STATES: [&str; 2] = ["Idle", "Checking"];
const GITHUB_HOSTS: [&str; 5] = [
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "raw.githubusercontent.com",
];
const GITHUB_UPLOAD_HOSTS: [&str; 1] = ["uploads.github.com"];
const GITHUB_AVATAR_HOSTS: [&str; 1] = ["avatars.githubusercontent.com"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientFrame {
    RequestState,
    Task,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientError {
    Oversize,
    Malformed,
    UnknownType,
}

pub(super) enum BackendFrame {
    UpdateState(Value),
    Notification(String),
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProtocolError {
    Oversize,
    Invalid,
    UnknownType,
}

// Only newline/tab/CR and emoji joiner/variation-selector codepoints
// (U+200D, U+FE0F) are allowed inside Markdown bodies; everything else that is
// a control, line separator or bidirectional/zero-width character is refused.
pub(super) fn inert_text(text: &str, max_chars: usize, multiline: bool) -> bool {
    text.chars().count() <= max_chars
        && !text.chars().any(|c| {
            (c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t')))
                || (!multiline && matches!(c, '\u{200d}' | '\u{fe0f}'))
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'
                        | '\u{200c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                        | '\u{00ad}'
                )
        })
}

fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)?.as_str()
}

fn required_text(map: &Map<String, Value>, key: &str, max_chars: usize, multiline: bool) -> Result<String, ProtocolError> {
    let value = string(map, key).ok_or(ProtocolError::Invalid)?;
    if !inert_text(value, max_chars, multiline) {
        return Err(ProtocolError::Invalid);
    }
    Ok(value.to_owned())
}

fn optional_text(map: &Map<String, Value>, key: &str, max_chars: usize, multiline: bool) -> Result<String, ProtocolError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(value)) => {
            if !inert_text(value, max_chars, multiline) {
                return Err(ProtocolError::Invalid);
            }
            Ok(value.clone())
        }
        _ => Err(ProtocolError::Invalid),
    }
}

fn valid_flavor(value: &str) -> bool {
    FLAVORS.contains(&value)
}

fn valid_github_url_with_hosts(value: &str, extra_hosts: &[&str], allow_template: bool) -> bool {
    if value.len() > MAX_URL_CHARS || value.len() <= "https://".len() || !value.starts_with("https://") {
        return false;
    }
    if value.contains('#') || value.bytes().any(|b| b.is_ascii_control() || b == b'\\' || b == b' ') {
        return false;
    }
    if !allow_template && value.bytes().any(|b| b == b'{' || b == b'}') {
        return false;
    }
    let rest = &value["https://".len()..];
    let end = rest.find(|c| c == '/' || c == '?').unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if port.is_some_and(|port| port != "443") || host.is_empty() {
        return false;
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        return false;
    }
    let host = host.to_ascii_lowercase();
    if !GITHUB_HOSTS.contains(&host.as_str()) && !extra_hosts.contains(&host.as_str()) {
        return false;
    }
    // Reject traversal-looking path segments.
    let path = &rest[end..];
    let path = path.split('?').next().unwrap_or(path);
    if path.split('/').any(|segment| segment == "." || segment == ".." || segment.eq_ignore_ascii_case("%2e%2e")) {
        return false;
    }
    true
}

fn valid_url(value: &str) -> bool {
    valid_github_url_with_hosts(value, &[], false)
}

fn project_github_user(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let login = string(map, "login")?;
    if login.is_empty() || !inert_text(login, 128, false) {
        return None;
    }
    let mut out = Map::new();
    out.insert("login".into(), Value::String(login.to_owned()));
    if let Some(id) = map.get("id").and_then(Value::as_u64) {
        out.insert("id".into(), json!(id));
    }
    for (key, max) in [
        ("node_id", 128),
        ("gravatar_id", 128),
        ("type", 64),
        ("user_view_type", 64),
    ] {
        if let Some(val) = string(map, key)
            && inert_text(val, max, false)
        {
            out.insert(key.into(), Value::String(val.to_owned()));
        }
    }
    if let Some(admin) = map.get("site_admin").and_then(Value::as_bool) {
        out.insert("site_admin".into(), Value::Bool(admin));
    }
    if let Some(avatar) = string(map, "avatar_url") {
        if !valid_github_url_with_hosts(avatar, &GITHUB_AVATAR_HOSTS, false) {
            return None;
        }
        out.insert("avatar_url".into(), Value::String(avatar.to_owned()));
    }
    for (key, allow_template) in [
        ("url", false),
        ("html_url", false),
        ("followers_url", false),
        ("following_url", true),
        ("gists_url", true),
        ("starred_url", true),
        ("subscriptions_url", false),
        ("organizations_url", false),
        ("repos_url", false),
        ("events_url", true),
        ("received_events_url", false),
    ] {
        if let Some(url) = string(map, key) {
            if !valid_github_url_with_hosts(url, &[], allow_template) {
                return None;
            }
            out.insert(key.into(), Value::String(url.to_owned()));
        }
    }
    Some(Value::Object(out))
}

fn project_release_asset(value: &Value, for_backend: bool) -> Option<Value> {
    let map = value.as_object()?;
    let name = string(map, "name")?;
    if name.is_empty() || !inert_text(name, MAX_NAME_CHARS, false) {
        return None;
    }
    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));

    let mut has_download_url = false;
    let mut has_direct_download_url = false;
    let mut validated_api_url: Option<String> = None;
    for key in ["browser_download_url", "download_url", "url"] {
        match map.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(raw)) if valid_url(raw) => {
                has_download_url = true;
                if key == "url" {
                    validated_api_url = Some(raw.clone());
                } else {
                    has_direct_download_url = true;
                    out.insert(key.into(), Value::String(raw.clone()));
                }
            }
            Some(_) => return None,
        }
    }
    if !has_download_url {
        return None;
    }
    if let Some(api_url) = validated_api_url
        && (for_backend || !has_direct_download_url)
    {
        out.insert("url".into(), Value::String(api_url));
    }
    if let Some(val) = map.get("size") {
        let bytes = val.as_u64().filter(|n| *n <= MAX_ASSET_BYTES)?;
        out.insert("size".into(), json!(bytes));
    }
    if let Some(val) = map.get("content_type") {
        match val {
            Value::String(s) if inert_text(s, 128, false) => {
                out.insert("content_type".into(), Value::String(s.clone()));
            }
            _ => return None,
        }
    }
    if !for_backend {
        return Some(Value::Object(out));
    }
    if let Some(val) = map.get("id") {
        let id = val.as_u64()?;
        out.insert("id".into(), json!(id));
    }
    if let Some(val) = map.get("download_count") {
        let count = val.as_u64()?;
        out.insert("download_count".into(), json!(count));
    }
    for (key, max, nullable) in [
        ("node_id", 128, false),
        ("label", MAX_NAME_CHARS, true),
        ("state", 64, false),
        ("created_at", 64, false),
        ("updated_at", 64, false),
        ("digest", 256, true),
    ] {
        match map.get(key) {
            None => {}
            Some(Value::Null) if nullable => {
                out.insert(key.into(), Value::Null);
            }
            Some(Value::String(val)) if inert_text(val, max, false) => {
                out.insert(key.into(), Value::String(val.clone()));
            }
            Some(_) => return None,
        }
    }
    if let Some(raw_uploader) = map.get("uploader")
        && !raw_uploader.is_null()
        && let Some(uploader) = project_github_user(raw_uploader)
    {
        out.insert("uploader".into(), uploader);
    }
    Some(Value::Object(out))
}

fn project_release_inner(value: &Value, for_backend: bool) -> Result<Value, ProtocolError> {
    let map = value.as_object().ok_or(ProtocolError::Invalid)?;
    let url = required_text(map, "url", MAX_URL_CHARS, false)?;
    if !valid_url(&url) {
        return Err(ProtocolError::Invalid);
    }
    let tag = required_text(map, "tag_name", MAX_NAME_CHARS, false)?;
    if tag.is_empty() {
        return Err(ProtocolError::Invalid);
    }
    let name = optional_text(map, "name", MAX_NAME_CHARS, false)?;
    let body = optional_text(map, "body", MAX_RELEASE_BODY_CHARS, true)?;
    let mut out = Map::new();
    out.insert("url".into(), Value::String(url));
    out.insert("tag_name".into(), Value::String(tag));
    out.insert("name".into(), Value::String(name));
    out.insert("body".into(), Value::String(body));

    let url_keys: &[&str] = if for_backend {
        &["html_url", "assets_url", "tarball_url", "zipball_url"]
    } else {
        &["html_url", "tarball_url"]
    };
    for key in url_keys {
        if let Some(raw) = string(map, key)
            && valid_url(raw)
        {
            out.insert((*key).into(), Value::String(raw.to_owned()));
        }
    }
    if let Some(upload) = string(map, "upload_url")
        && valid_github_url_with_hosts(upload, &GITHUB_UPLOAD_HOSTS, true)
    {
        out.insert("upload_url".into(), Value::String(upload.to_owned()));
    }
    if let Some(id) = map.get("id").and_then(Value::as_u64) {
        out.insert("id".into(), json!(id));
    }
    if for_backend {
        for (key, max) in [
            ("node_id", 128),
            ("target_commitish", 128),
            ("created_at", 64),
            ("published_at", 64),
        ] {
            if let Some(val) = string(map, key)
                && inert_text(val, max, false)
            {
                out.insert(key.into(), Value::String(val.to_owned()));
            }
        }
        for key in ["draft", "prerelease"] {
            if let Some(flag) = map.get(key).and_then(Value::as_bool) {
                out.insert(key.into(), Value::Bool(flag));
            }
        }
    }
    match map.get("assets") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            if items.len() > MAX_RELEASE_ASSETS {
                return Err(ProtocolError::Invalid);
            }
            let mut assets = Vec::with_capacity(items.len());
            for item in items {
                if let Some(asset) = project_release_asset(item, for_backend) {
                    assets.push(asset);
                }
            }
            if !assets.is_empty() {
                out.insert("assets".into(), Value::Array(assets));
            }
        }
        Some(_) => return Err(ProtocolError::Invalid),
    }
    if for_backend
        && let Some(raw_author) = map.get("author")
        && !raw_author.is_null()
        && let Some(author) = project_github_user(raw_author)
    {
        out.insert("author".into(), author);
    }
    Ok(Value::Object(out))
}

pub(super) fn project_release(value: &Value) -> Result<Value, ProtocolError> {
    project_release_inner(value, false)
}

pub(super) fn project_backend_release_for_task(value: &Value) -> Result<Value, ProtocolError> {
    project_release_inner(value, true)
}

/// Host-only metadata extracted from a verified Wine Cask `UpdateState` frame
/// so real `UninstallCompatibilityTool` (`steam_compatibility_tool`) tasks can
/// resolve their confined `compatibilitytools.d` directory without exposing
/// host paths or internal directory names to the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BackendToolRef {
    pub flavor: String,
    pub display_name: String,
    pub internal_name: Option<String>,
    pub directory_name: Option<String>,
    pub release_url: Option<String>,
    pub tag_name: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct BackendCatalog {
    pub releases: BTreeMap<(String, String), Value>,
    pub installed_tools: Vec<BackendToolRef>,
}

fn leaf_dir_from_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    let leaf = trimmed.rsplit(['/', '\\']).next()?;
    client::compat::is_valid_dir_name(leaf).then(|| leaf.to_owned())
}

/// Extract bounded, validated host-only release and installed-tool catalogs
/// from a verified Wine Cask `UpdateState` text frame.
pub(super) fn extract_backend_catalog(text: &str) -> Option<BackendCatalog> {
    if text.len() > MAX_BACKEND_FRAME {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    let map = value.as_object()?;
    if string(map, "type") != Some("UpdateState") {
        return None;
    }
    let state = map.get("app_state")?.as_object()?;
    let mut catalog = BackendCatalog::default();

    if let Some(flavors) = state.get("available_flavors").and_then(Value::as_array) {
        for item in flavors.iter().take(MAX_FLAVORS) {
            let Some(flavor_obj) = item.as_object() else {
                continue;
            };
            let Some(flavor) = string(flavor_obj, "flavor").filter(|f| valid_flavor(f)) else {
                continue;
            };
            let Some(releases) = flavor_obj.get("releases").and_then(Value::as_array) else {
                continue;
            };
            for raw in releases.iter().take(MAX_RELEASES_PER_FLAVOR) {
                if catalog.releases.len() >= MAX_RELEASES_TOTAL {
                    break;
                }
                if let Ok(projected) = project_backend_release_for_task(raw)
                    && let Some(url) = projected.get("url").and_then(Value::as_str)
                {
                    catalog
                        .releases
                        .insert((flavor.to_owned(), url.to_owned()), projected);
                }
            }
        }
    }

    if let Some(installed) = state
        .get("installed_compatibility_tools")
        .and_then(Value::as_array)
    {
        for item in installed.iter().take(MAX_INSTALLED) {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(flavor) = string(obj, "flavor").filter(|f| valid_flavor(f)) else {
                continue;
            };
            let Some(display) = string(obj, "display_name")
                .filter(|d| !d.is_empty() && inert_text(d, MAX_DISPLAY_CHARS, false))
            else {
                continue;
            };
            let internal_name = string(obj, "internal_name")
                .filter(|n| client::compat::is_valid_tool_name(n))
                .map(str::to_owned);
            let directory_name = string(obj, "directory_name")
                .filter(|d| client::compat::is_valid_dir_name(d))
                .map(str::to_owned)
                .or_else(|| string(obj, "path").and_then(leaf_dir_from_path))
                .or_else(|| string(obj, "directory").and_then(leaf_dir_from_path))
                .or_else(|| string(obj, "install_path").and_then(leaf_dir_from_path));
            let (release_url, tag_name) = match obj.get("github_release").and_then(Value::as_object) {
                Some(rel) => (
                    string(rel, "url").filter(|u| valid_url(u)).map(str::to_owned),
                    string(rel, "tag_name")
                        .filter(|t| !t.is_empty() && inert_text(t, MAX_NAME_CHARS, false))
                        .map(str::to_owned),
                ),
                None => (None, None),
            };
            catalog.installed_tools.push(BackendToolRef {
                flavor: flavor.to_owned(),
                display_name: display.to_owned(),
                internal_name,
                directory_name,
                release_url,
                tag_name,
            });
        }
    }
    Some(catalog)
}

fn project_tool(value: &Value) -> Result<Value, ProtocolError> {
    let map = value.as_object().ok_or(ProtocolError::Invalid)?;
    let flavor = string(map, "flavor").ok_or(ProtocolError::Invalid)?;
    if !valid_flavor(flavor) {
        return Err(ProtocolError::Invalid);
    }
    let display = required_text(map, "display_name", MAX_DISPLAY_CHARS, false)?;
    if display.is_empty() {
        return Err(ProtocolError::Invalid);
    }
    let requires_restart = map.get("requires_restart").and_then(Value::as_bool).ok_or(ProtocolError::Invalid)?;
    let games = map.get("used_by_games").and_then(Value::as_array).ok_or(ProtocolError::Invalid)?;
    if games.len() > MAX_GAMES {
        return Err(ProtocolError::Invalid);
    }
    let mut names = Vec::with_capacity(games.len());
    for game in games {
        let name = game.as_str().ok_or(ProtocolError::Invalid)?;
        if !inert_text(name, MAX_NAME_CHARS, false) {
            return Err(ProtocolError::Invalid);
        }
        names.push(Value::String(name.to_owned()));
    }
    let release = match map.get("github_release") {
        None | Some(Value::Null) => Value::Null,
        Some(value) => project_release(value)?,
    };
    Ok(json!({
        "flavor": flavor,
        "display_name": display,
        "requires_restart": requires_restart,
        "used_by_games": names,
        "github_release": release,
    }))
}

fn project_flavors(value: &Value) -> Result<(Value, usize), ProtocolError> {
    let list = value.as_array().ok_or(ProtocolError::Invalid)?;
    if list.len() > MAX_FLAVORS {
        return Err(ProtocolError::Invalid);
    }
    let mut out = Vec::with_capacity(list.len());
    let mut total = 0usize;
    for item in list {
        let map = item.as_object().ok_or(ProtocolError::Invalid)?;
        let flavor = string(map, "flavor").ok_or(ProtocolError::Invalid)?;
        if !valid_flavor(flavor) {
            return Err(ProtocolError::Invalid);
        }
        let releases = map.get("releases").and_then(Value::as_array).ok_or(ProtocolError::Invalid)?;
        if releases.len() > MAX_RELEASES_PER_FLAVOR {
            return Err(ProtocolError::Invalid);
        }
        total = total.saturating_add(releases.len());
        if total > MAX_RELEASES_TOTAL {
            return Err(ProtocolError::Invalid);
        }
        let mut projected = Vec::with_capacity(releases.len());
        for release in releases {
            projected.push(project_release(release)?);
        }
        out.push(json!({"flavor": flavor, "releases": projected}));
    }
    Ok((Value::Array(out), total))
}

fn project_tasks(value: &Value) -> Result<Value, ProtocolError> {
    let list = value.as_array().ok_or(ProtocolError::Invalid)?;
    if list.len() > MAX_TASK_QUEUE {
        return Err(ProtocolError::Invalid);
    }
    let mut out = Vec::new();
    for item in list {
        let map = item.as_object().ok_or(ProtocolError::Invalid)?;
        let Some(kind) = string(map, "type") else {
            continue;
        };
        if kind != "InstallCompatibilityTool" {
            // Only the install queue entry is read by the original UI. Other
            // task types are dropped, never invented or forwarded.
            continue;
        }
        let install = map.get("install").and_then(Value::as_object).ok_or(ProtocolError::Invalid)?;
        let release = install.get("release").and_then(Value::as_object).ok_or(ProtocolError::Invalid)?;
        let url = required_text(release, "url", MAX_URL_CHARS, false)?;
        if !valid_url(&url) {
            return Err(ProtocolError::Invalid);
        }
        out.push(json!({
            "type": "InstallCompatibilityTool",
            "install": {"release": {"url": url}},
        }));
    }
    Ok(Value::Array(out))
}

fn project_progress(value: &Value) -> Result<Value, ProtocolError> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    let map = value.as_object().ok_or(ProtocolError::Invalid)?;
    let state = string(map, "state").ok_or(ProtocolError::Invalid)?;
    if !PROGRESS_STATES.contains(&state) {
        return Err(ProtocolError::Invalid);
    }
    let name = required_text(map, "name", MAX_NAME_CHARS, false)?;
    if name.is_empty() {
        return Err(ProtocolError::Invalid);
    }
    let progress = match map.get("progress") {
        None | Some(Value::Null) if state == "Extracting" => Value::Null,
        Some(value) => {
            let pct = value.as_u64().filter(|value| *value <= 100).ok_or(ProtocolError::Invalid)?;
            json!(pct)
        }
        None => return Err(ProtocolError::Invalid),
    };
    let mut out = Map::new();
    out.insert("name".into(), Value::String(name));
    out.insert("state".into(), Value::String(state.to_owned()));
    out.insert("progress".into(), progress);
    if let Some(flavor) = string(map, "flavor") {
        if !valid_flavor(flavor) {
            return Err(ProtocolError::Invalid);
        }
        out.insert("flavor".into(), Value::String(flavor.to_owned()));
    }
    if let Some(url) = string(map, "url") {
        if !valid_url(url) {
            return Err(ProtocolError::Invalid);
        }
        out.insert("url".into(), Value::String(url.to_owned()));
    }
    Ok(Value::Object(out))
}

fn project_app_state(value: &Value) -> Result<Value, ProtocolError> {
    let map = value.as_object().ok_or(ProtocolError::Invalid)?;
    let (flavors, _) = project_flavors(map.get("available_flavors").ok_or(ProtocolError::Invalid)?)?;
    let installed = map.get("installed_compatibility_tools").ok_or(ProtocolError::Invalid)?.as_array().ok_or(ProtocolError::Invalid)?;
    if installed.len() > MAX_INSTALLED {
        return Err(ProtocolError::Invalid);
    }
    let mut tools = Vec::with_capacity(installed.len());
    for item in installed {
        tools.push(project_tool(item)?);
    }
    let tasks = project_tasks(map.get("task_queue").ok_or(ProtocolError::Invalid)?)?;
    let progress = project_progress(map.get("in_progress").ok_or(ProtocolError::Invalid)?)?;
    let updater_state = string(map, "updater_state").ok_or(ProtocolError::Invalid)?;
    if !UPDATER_STATES.contains(&updater_state) {
        return Err(ProtocolError::Invalid);
    }
    let updater_last_check = match map.get("updater_last_check").ok_or(ProtocolError::Invalid)? {
        Value::Null => Value::Null,
        Value::Number(number) => {
            let seconds = number.as_u64().filter(|value| *value <= MAX_UNIX_SECONDS).ok_or(ProtocolError::Invalid)?;
            json!(seconds)
        }
        _ => return Err(ProtocolError::Invalid),
    };
    Ok(json!({
        "available_flavors": flavors,
        "installed_compatibility_tools": Value::Array(tools),
        "task_queue": tasks,
        "in_progress": progress,
        "updater_state": updater_state,
        "updater_last_check": updater_last_check,
    }))
}

/// Validate and project one backend text frame. Any structural problem is a
/// protocol error and never reaches the page.
pub(super) fn backend_frame(text: &str) -> Result<BackendFrame, ProtocolError> {
    if text.len() > MAX_BACKEND_FRAME {
        return Err(ProtocolError::Oversize);
    }
    let value: Value = serde_json::from_str(text).map_err(|_| ProtocolError::Invalid)?;
    let map = value.as_object().ok_or(ProtocolError::Invalid)?;
    match string(map, "type") {
        Some("UpdateState") => {
            let state = project_app_state(map.get("app_state").ok_or(ProtocolError::Invalid)?)?;
            let envelope = json!({"type": "UpdateState", "app_state": state});
            let bytes = serde_json::to_vec(&envelope).map_err(|_| ProtocolError::Invalid)?;
            if bytes.len() > MAX_PROJECTED_STATE {
                return Err(ProtocolError::Oversize);
            }
            Ok(BackendFrame::UpdateState(envelope))
        }
        Some("Notification") => {
            let text = string(map, "notification").ok_or(ProtocolError::Invalid)?;
            if !inert_text(text, MAX_NOTIFICATION_CHARS, false) {
                return Err(ProtocolError::Invalid);
            }
            if text.is_empty() {
                Ok(BackendFrame::Ignore)
            } else {
                Ok(BackendFrame::Notification(text.to_owned()))
            }
        }
        Some(_) => Err(ProtocolError::UnknownType),
        None => Err(ProtocolError::Invalid),
    }
}

/// Parse one page-originated bridge message. `available_compat_tools` is only
/// shape-checked and then ignored: the host rebuilds it from its own snapshot.
/// Every Task/write frame is recognised so the caller can show the read-only
/// refusal instead of treating it as a malformed frame.
pub(super) fn client_frame(data: &str) -> Result<ClientFrame, ClientError> {
    if data.len() > MAX_CLIENT_FRAME {
        return Err(ClientError::Oversize);
    }
    let value: Value = serde_json::from_str(data).map_err(|_| ClientError::Malformed)?;
    let map = value.as_object().ok_or(ClientError::Malformed)?;
    let kind = map.get("type").and_then(Value::as_str).ok_or(ClientError::Malformed)?;
    match kind {
        "RequestState" => {
            if map.keys().any(|key| key != "type" && key != "available_compat_tools") {
                return Err(ClientError::Malformed);
            }
            let tools = map.get("available_compat_tools").and_then(Value::as_array).ok_or(ClientError::Malformed)?;
            if tools.len() > MAX_TOOLS {
                return Err(ClientError::Malformed);
            }
            Ok(ClientFrame::RequestState)
        }
        "Task" => Ok(ClientFrame::Task),
        _ => Err(ClientError::UnknownType),
    }
}

pub(super) fn tool_name_ok(name: &str) -> bool {
    name.len() <= 96
        && !name.contains("..")
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Rebuild the only client -> backend frame from the host's trusted snapshot.
/// Accepts a verified empty `[]` array (real Steam root with 0 custom tools).
/// Returns None when the trusted list is missing, non-array, oversized, or
/// malformed; the caller must show a native error.
pub(super) fn build_request_state(tools: &Value) -> Option<String> {
    let list = tools.as_array()?;
    if list.len() > MAX_TOOLS {
        return None;
    }
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let map = item.as_object()?;
        if map.len() != 2 {
            return None;
        }
        let name = string(map, "strToolName")?;
        let display = string(map, "strDisplayName")?;
        if !tool_name_ok(name) || display.is_empty() || !inert_text(display, MAX_DISPLAY_CHARS, false) {
            return None;
        }
        out.push(json!({"strToolName": name, "strDisplayName": display}));
    }
    let frame = json!({"type": "RequestState", "available_compat_tools": out});
    let text = serde_json::to_string(&frame).ok()?;
    (text.len() <= MAX_REQUEST_STATE).then_some(text)
}

// Fixed-window rate gate for backend frames forwarded to one connection.
pub(super) struct RateGate {
    window: Instant,
    frames: u32,
    bytes: usize,
    limit_frames: u32,
    limit_bytes: usize,
}

impl RateGate {
    pub(super) fn new(now: Instant, limit_frames: u32, limit_bytes: usize) -> Self {
        Self {
            window: now,
            frames: 0,
            bytes: 0,
            limit_frames,
            limit_bytes,
        }
    }

    pub(super) fn allow(&mut self, now: Instant, bytes: usize) -> bool {
        if now.saturating_duration_since(self.window) >= Duration::from_secs(1) {
            self.window = now;
            self.frames = 0;
            self.bytes = 0;
        }
        if self.frames >= self.limit_frames || self.bytes.saturating_add(bytes) > self.limit_bytes {
            return false;
        }
        self.frames += 1;
        self.bytes += bytes;
        true
    }

    pub(super) fn limit_bytes(&self) -> usize {
        self.limit_bytes
    }

    /// Earliest instant at which the active 1-second fixed window is guaranteed
    /// to roll over and accept a fresh frame (1 ms cushion avoids early wakeups).
    pub(super) fn next_window_at(&self) -> Instant {
        self.window + Duration::from_millis(1001)
    }
}

/// Per-connection RequestState budget: at most one per 2 s and eight total.
#[derive(Default)]
pub(super) struct RequestGate {
    count: u8,
    last: Option<Instant>,
}

impl RequestGate {
    pub(super) fn allow(&mut self, now: Instant) -> bool {
        if self.count >= MAX_REQUEST_STATES {
            return false;
        }
        if let Some(last) = self.last
            && now.saturating_duration_since(last) < REQUEST_STATE_INTERVAL
        {
            return false;
        }
        self.count += 1;
        self.last = Some(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Value {
        json!({"strToolName": name, "strDisplayName": format!("{name} display")})
    }

    fn empty_state() -> Value {
        json!({
            "type": "UpdateState",
            "app_state": {
                "available_flavors": [],
                "installed_compatibility_tools": [],
                "task_queue": [],
                "in_progress": null,
                "updater_state": "Idle",
                "updater_last_check": null
            }
        })
    }

    fn release(url: &str) -> Value {
        json!({"url": url, "tag_name": "GE-Proton10-1", "name": "GE Proton", "body": "# notes\nline", "assets": [{"url": "https://evil.example/x"}], "tarball_url": "https://evil.example/y"})
    }

    fn state_with_extra() -> Value {
        let mut value = empty_state();
        value["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": [release("https://github.com/FlashyReese/decky-wine-cellar/releases/tag/GE"), {"url": "https://objects.githubusercontent.com/x", "tag_name": "t", "name": "", "body": null}], "extra": 1}]);
        value["app_state"]["installed_compatibility_tools"] = json!([{
            "flavor": "ProtonGE",
            "display_name": "GE-Proton",
            "requires_restart": false,
            "used_by_games": ["Game One", "Game Two"],
            "github_release": release("https://github.com/FlashyReese/decky-wine-cellar/releases/tag/GE"),
            "path": "/secret/path",
            "internal_name": "internal",
            "directory_name": "dir"
        }]);
        value["app_state"]["task_queue"] = json!([
            {"type": "InstallCompatibilityTool", "install": {"flavor": "ProtonGE", "release": release("https://github.com/x/y/releases/download/a/b")}},
            {"type": "CheckForFlavorUpdates", "task": {"secret": true}}
        ]);
        value["app_state"]["in_progress"] = json!({"flavor": "ProtonGE", "name": "GE-Proton10-1", "state": "Downloading", "progress": 42, "url": "https://github.com/x/y/releases/download/a/b", "compress_type": "tar.xz"});
        value["app_state"]["updater_state"] = json!("Checking");
        value["app_state"]["updater_last_check"] = json!(1700000000);
        value["app_state"]["unknown"] = json!({"private": "x"});
        value["task"] = Value::Null;
        value["notification"] = Value::Null;
        value
    }

    #[test]
    fn client_only_accepts_request_state_and_recognises_tasks() {
        assert_eq!(client_frame(r#"{"type":"RequestState","available_compat_tools":[]}"#), Ok(ClientFrame::RequestState));
        assert_eq!(
            client_frame(r#"{"type":"RequestState","available_compat_tools":[{"strToolName":"ProtonGE","strDisplayName":"whatever"}]}"#),
            Ok(ClientFrame::RequestState)
        );
        assert_eq!(client_frame(r#"{"type":"Task","task":{"type":"InstallCompatibilityTool"}}"#), Ok(ClientFrame::Task));
        assert_eq!(client_frame(r#"{"type":"Task"}"#), Ok(ClientFrame::Task));
    }

    #[test]
    fn client_rejects_extra_fields_unknown_types_and_oversize() {
        assert_eq!(
            client_frame(r#"{"type":"RequestState","available_compat_tools":[],"extra":1}"#),
            Err(ClientError::Malformed)
        );
        assert_eq!(client_frame(r#"{"type":"RequestState"}"#), Err(ClientError::Malformed));
        assert_eq!(client_frame(r#"{"type":"RequestState","available_compat_tools":{}}"#), Err(ClientError::Malformed));
        assert_eq!(client_frame(r#"{"type":"UpdateState"}"#), Err(ClientError::UnknownType));
        assert_eq!(client_frame(r#"{"type":"Notification","notification":"x"}"#), Err(ClientError::UnknownType));
        assert_eq!(client_frame("not json"), Err(ClientError::Malformed));
        assert_eq!(client_frame("[]"), Err(ClientError::Malformed));
        let huge = format!(r#"{{"type":"RequestState","available_compat_tools":[],"x":"{}"}}"#, "a".repeat(MAX_CLIENT_FRAME));
        assert_eq!(client_frame(&huge), Err(ClientError::Oversize));
        let many = json!({"type": "RequestState", "available_compat_tools": (0..MAX_TOOLS + 1).map(|_| json!({})).collect::<Vec<_>>()});
        assert_eq!(client_frame(&many.to_string()), Err(ClientError::Malformed));
    }

    #[test]
    fn host_rebuilds_request_state_from_trusted_tools_only() {
        let tools = json!([tool("ProtonGE"), {"strToolName": "Luxtorpeda", "strDisplayName": "Luxtorpeda"}]);
        let text = build_request_state(&tools).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "RequestState");
        assert_eq!(value["available_compat_tools"].as_array().unwrap().len(), 2);
        assert_eq!(value["available_compat_tools"][0]["strToolName"], "ProtonGE");
        assert!(value.get("available_compat_tools").is_some());
        // Verified empty array from a real Steam root with 0 tools is accepted.
        let empty_text = build_request_state(&json!([])).unwrap();
        let empty_value: Value = serde_json::from_str(&empty_text).unwrap();
        assert_eq!(empty_value["type"], "RequestState");
        assert_eq!(empty_value["available_compat_tools"], json!([]));

        // Missing/non-array, malformed, or oversized tool lists still fail closed.
        assert_eq!(build_request_state(&Value::Null), None);
        assert_eq!(build_request_state(&json!("not-an-array")), None);
        assert_eq!(build_request_state(&json!([{"strToolName": "bad name", "strDisplayName": "x"}])), None);
        assert_eq!(build_request_state(&json!([{"strToolName": "ProtonGE"}])), None);
        assert_eq!(build_request_state(&json!([{"strToolName": "A..B", "strDisplayName": "x"}])), None);
        let too_many = json!((0..MAX_TOOLS + 1).map(|i| tool(&format!("Tool{i}"))).collect::<Vec<_>>());
        assert_eq!(build_request_state(&too_many), None);
    }

    #[test]
    fn empty_update_state_is_rebuilt_with_only_known_fields() {
        let BackendFrame::UpdateState(value) = backend_frame(&empty_state().to_string()).unwrap() else {
            panic!("expected UpdateState")
        };
        assert_eq!(value["type"], "UpdateState");
        let state = value["app_state"].as_object().unwrap();
        let mut keys: Vec<&str> = state.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["available_flavors", "in_progress", "installed_compatibility_tools", "task_queue", "updater_last_check", "updater_state"]
        );
        assert!(state["in_progress"].is_null());
        assert_eq!(state["updater_state"], "Idle");
    }

    #[test]
    fn update_state_is_projected_and_unknown_or_unsafe_fields_are_dropped() {
        let BackendFrame::UpdateState(value) = backend_frame(&state_with_extra().to_string()).unwrap() else {
            panic!()
        };
        let state = &value["app_state"];
        assert_eq!(state["available_flavors"][0]["flavor"], "ProtonGE");
        assert_eq!(state["available_flavors"][0]["releases"].as_array().unwrap().len(), 2);
        assert!(state["available_flavors"][0].get("extra").is_none());
        let release = &state["available_flavors"][0]["releases"][0];
        assert!(release.get("assets").is_none() && release.get("tarball_url").is_none());
        assert_eq!(release["body"], "# notes\nline");
        let tool = &state["installed_compatibility_tools"][0];
        assert!(tool.get("path").is_none() && tool.get("internal_name").is_none() && tool.get("directory_name").is_none());
        assert_eq!(tool["used_by_games"], json!(["Game One", "Game Two"]));
        assert_eq!(tool["github_release"]["url"], "https://github.com/FlashyReese/decky-wine-cellar/releases/tag/GE");
        // Only the install entry remains; its extra release fields are gone.
        assert_eq!(state["task_queue"].as_array().unwrap().len(), 1);
        assert_eq!(state["task_queue"][0]["type"], "InstallCompatibilityTool");
        assert!(state["task_queue"][0]["install"]["release"].get("tag_name").is_none());
        assert_eq!(state["in_progress"]["progress"], 42);
        assert!(state["in_progress"].get("compress_type").is_none());
        assert!(state["in_progress"].get("url").is_some());
        assert_eq!(state["updater_state"], "Checking");
        assert_eq!(state["updater_last_check"], 1700000000);
        assert!(state.get("unknown").is_none());
        assert!(value.get("task").is_none() && value.get("notification").is_none());
        assert!(serde_json::to_vec(&value).unwrap().len() <= MAX_PROJECTED_STATE);
    }

    #[test]
    fn unsafe_or_malformed_backend_fields_are_rejected() {
        let mut bad = empty_state();
        bad["app_state"]["available_flavors"] = json!([{"flavor": "Evil", "releases": []}]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": [{"url": "http://github.com/x", "tag_name": "t", "name": "n", "body": ""}]}]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        for url in [
            "https://evil.example/release",
            "https://github.com.evil.example/x",
            "https://user@github.com/x",
            "https://github.com:8443/x",
            "https://github.com/x#frag",
            "https://github.com/../x",
            "https://github.com/x y",
            "javascript:alert(1)",
        ] {
            let mut bad = empty_state();
            bad["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": [{"url": url, "tag_name": "t", "name": "n", "body": ""}]}]);
            assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid), "{url}");
        }

        let mut bad = empty_state();
        bad["app_state"]["installed_compatibility_tools"] = json!([{"flavor": "ProtonGE", "display_name": "x", "requires_restart": false, "used_by_games": [], "github_release": null, "path": "/x"}]);
        assert!(backend_frame(&bad.to_string()).is_ok(), "unused path is dropped, not fatal");

        let mut bad = empty_state();
        bad["app_state"]["installed_compatibility_tools"] = json!([{"flavor": "ProtonGE", "display_name": "bad\u{202e}x", "requires_restart": false, "used_by_games": []}]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["installed_compatibility_tools"] = json!([{"flavor": "ProtonGE", "display_name": "x", "requires_restart": false, "used_by_games": "not-array"}]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["in_progress"] = json!({"name": "x", "state": "Extracting", "progress": 101});
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["in_progress"] = json!({"name": "x", "state": "Extracting", "progress": 12.5});
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["updater_last_check"] = json!(-1);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));
        bad["app_state"]["updater_last_check"] = json!(1.5);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));
        bad["app_state"]["updater_last_check"] = json!(MAX_UNIX_SECONDS + 1);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"]["updater_state"] = json!("Working");
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        let mut bad = empty_state();
        bad["app_state"].as_object_mut().unwrap().remove("task_queue");
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        // Unknown top-level backend type is not forwarded.
        assert_eq!(backend_frame(r#"{"type":"Task","task":{}}"#).err(), Some(ProtocolError::UnknownType));
        assert_eq!(backend_frame("[]").err(), Some(ProtocolError::Invalid));
        assert_eq!(backend_frame("not json").err(), Some(ProtocolError::Invalid));
    }

    #[test]
    fn oversized_release_bodies_and_states_fail_closed() {
        let mut bad = empty_state();
        bad["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": [{"url": "https://github.com/x/y", "tag_name": "t", "name": "n", "body": "x".repeat(MAX_RELEASE_BODY_CHARS + 1)}]}]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));

        // Individually valid bodies can exceed the projected state limit while
        // the inbound frame is still under MAX_BACKEND_FRAME; the state must be
        // rejected rather than truncated.
        let mut big = empty_state();
        big["app_state"]["available_flavors"] = json!([
            {"flavor": "ProtonGE", "releases": (0..MAX_RELEASES_PER_FLAVOR).map(|i| json!({"url": format!("https://github.com/x/y{i}"), "tag_name": "t", "name": "n", "body": "x".repeat(2048)})).collect::<Vec<_>>()},
            {"flavor": "Luxtorpeda", "releases": (0..MAX_RELEASES_PER_FLAVOR).map(|i| json!({"url": format!("https://github.com/x/z{i}"), "tag_name": "t", "name": "n", "body": "x".repeat(2048)})).collect::<Vec<_>>()}
        ]);
        assert_eq!(backend_frame(&big.to_string()).err(), Some(ProtocolError::Oversize));

        let mut too_many = empty_state();
        too_many["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": (0..MAX_RELEASES_PER_FLAVOR + 1).map(|_| release("https://github.com/x/y")).collect::<Vec<_>>()}]);
        assert_eq!(backend_frame(&too_many.to_string()).err(), Some(ProtocolError::Invalid));
    }

    #[test]
    fn notifications_are_bounded_text_and_unknown_or_empty_are_ignored() {
        assert!(matches!(backend_frame(r#"{"type":"Notification","notification":"Backend ready"}"#).unwrap(), BackendFrame::Notification(text) if text == "Backend ready"));
        assert!(matches!(backend_frame(r#"{"type":"Notification","notification":""}"#).unwrap(), BackendFrame::Ignore));
        assert_eq!(backend_frame(r#"{"type":"Notification","notification":"bad\u{202e}x"}"#).err(), Some(ProtocolError::Invalid));
        assert_eq!(backend_frame(&format!(r#"{{"type":"Notification","notification":"{}"}}"#, "x".repeat(MAX_NOTIFICATION_CHARS + 1))).err(), Some(ProtocolError::Invalid));
        assert_eq!(backend_frame(r#"{"type":"Notification"}"#).err(), Some(ProtocolError::Invalid));
    }

    #[test]
    fn rate_gates_bound_frames_bytes_and_request_state_frequency() {
        let now = Instant::now();
        let mut gate = RateGate::new(now, 2, 100);
        assert!(gate.allow(now, 40));
        assert!(gate.allow(now, 40));
        assert!(!gate.allow(now, 1));
        assert!(gate.allow(now + Duration::from_millis(1001), 90));
        assert!(!gate.allow(now + Duration::from_millis(1002), 20));

        let mut requests = RequestGate::default();
        assert!(requests.allow(now));
        assert!(!requests.allow(now + Duration::from_millis(500)));
        assert!(requests.allow(now + Duration::from_secs(2)));
        let mut requests = RequestGate::default();
        for i in 0..MAX_REQUEST_STATES {
            assert!(requests.allow(now + Duration::from_secs(10 + 2 * u64::from(i))));
        }
        assert!(!requests.allow(now + Duration::from_secs(30)));
    }

    #[test]
    fn release_body_allows_emoji_zwj_and_variation_selector_only_in_multiline_text() {
        let mut ok = empty_state();
        let body = "Release notes \u{1f469}\u{200d}\u{1f4bb} and \u{26a0}\u{fe0f}\n- fixed";
        ok["app_state"]["available_flavors"] = json!([{
            "flavor": "ProtonGE",
            "releases": [{"url": "https://github.com/x/y/releases/tag/1", "tag_name": "GE-1", "name": "GE", "body": body}]
        }]);
        let BackendFrame::UpdateState(projected) = backend_frame(&ok.to_string()).unwrap() else {
            panic!("expected UpdateState");
        };
        assert_eq!(projected["app_state"]["available_flavors"][0]["releases"][0]["body"], body);

        // Other zero-width and bidi control characters remain rejected even in multiline bodies.
        for bad_char in ['\u{200b}', '\u{200c}', '\u{200e}', '\u{200f}', '\u{202e}'] {
            let mut bad = empty_state();
            bad["app_state"]["available_flavors"] = json!([{
                "flavor": "ProtonGE",
                "releases": [{"url": "https://github.com/x/y/releases/tag/1", "tag_name": "GE-1", "name": "GE", "body": format!("bad{bad_char}body")}]
            }]);
            assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid), "{bad_char:?}");
        }

        // ZWJ and variation selector are rejected in single-line fields.
        for ch in ['\u{200d}', '\u{fe0f}'] {
            let mut bad_tool = empty_state();
            bad_tool["app_state"]["installed_compatibility_tools"] = json!([{
                "flavor": "ProtonGE",
                "display_name": format!("GE{ch}Proton"),
                "requires_restart": false,
                "used_by_games": []
            }]);
            assert_eq!(backend_frame(&bad_tool.to_string()).err(), Some(ProtocolError::Invalid));

            let mut bad_release_name = empty_state();
            bad_release_name["app_state"]["available_flavors"] = json!([{
                "flavor": "ProtonGE",
                "releases": [{"url": "https://github.com/x/y/releases/tag/1", "tag_name": "GE-1", "name": format!("GE{ch}1"), "body": ""}]
            }]);
            assert_eq!(backend_frame(&bad_release_name.to_string()).err(), Some(ProtocolError::Invalid));

            let notif = json!({"type": "Notification", "notification": format!("Done{ch}")});
            assert_eq!(backend_frame(&notif.to_string()).err(), Some(ProtocolError::Invalid));

            assert_eq!(
                build_request_state(&json!([{"strToolName": "ProtonGE", "strDisplayName": format!("GE{ch}Proton")}])),
                None
            );
        }
    }

    #[test]
    fn extracting_progress_allows_null_or_missing_but_other_states_require_percent() {
        for extracting in [
            json!({"name": "GE-Proton10-1", "state": "Extracting", "progress": null}),
            json!({"name": "GE-Proton10-1", "state": "Extracting"}),
        ] {
            let mut frame = empty_state();
            frame["app_state"]["in_progress"] = extracting;
            let BackendFrame::UpdateState(projected) = backend_frame(&frame.to_string()).unwrap() else {
                panic!("expected UpdateState");
            };
            assert_eq!(projected["app_state"]["in_progress"]["state"], "Extracting");
            assert!(projected["app_state"]["in_progress"]["progress"].is_null());
        }

        // Numeric percentage during Extracting is still accepted and preserved.
        let mut with_pct = empty_state();
        with_pct["app_state"]["in_progress"] = json!({"name": "GE-Proton10-1", "state": "Extracting", "progress": 50});
        let BackendFrame::UpdateState(projected) = backend_frame(&with_pct.to_string()).unwrap() else {
            panic!("expected UpdateState");
        };
        assert_eq!(projected["app_state"]["in_progress"]["progress"], 50);

        // Non-number progress during Extracting still fails closed.
        let mut bad_type = empty_state();
        bad_type["app_state"]["in_progress"] = json!({"name": "GE-Proton10-1", "state": "Extracting", "progress": "50"});
        assert_eq!(backend_frame(&bad_type.to_string()).err(), Some(ProtocolError::Invalid));

        // Non-Extracting states still require a valid 0..=100 progress integer.
        for state in ["Waiting", "Downloading", "Cancelling"] {
            for in_progress in [
                json!({"name": "GE-Proton10-1", "state": state, "progress": null}),
                json!({"name": "GE-Proton10-1", "state": state}),
            ] {
                let mut bad = empty_state();
                bad["app_state"]["in_progress"] = in_progress;
                assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid), "{state}");
            }
        }
    }

    #[test]
    fn project_release_preserves_valid_github_assets_and_metadata_while_dropping_unsafe_assets() {
        let mut frame = empty_state();
        frame["app_state"]["available_flavors"] = json!([{
            "flavor": "Luxtorpeda",
            "releases": [{
                "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256",
                "assets_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256/assets",
                "upload_url": "https://uploads.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256/assets{?name,label}",
                "html_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/tag/v73",
                "id": 290704256_u64,
                "node_id": "RE_kwDOC123",
                "tag_name": "v73",
                "target_commitish": "master",
                "name": "v73",
                "draft": false,
                "prerelease": false,
                "created_at": "2026-02-01T12:00:00Z",
                "published_at": "2026-02-01T12:05:00Z",
                "tarball_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/tarball/v73",
                "zipball_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/zipball/v73",
                "body": "Luxtorpeda v73",
                "unknown_secret": "drop-me",
                "assets": [
                    {
                        "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/assets/991",
                        "id": 991_u64,
                        "node_id": "RA_991",
                        "name": "luxtorpeda-v73.tar.xz",
                        "label": null,
                        "content_type": "application/x-xz",
                        "state": "uploaded",
                        "size": 1_234_567_u64,
                        "download_count": 42_u64,
                        "created_at": "2026-02-01T12:01:00Z",
                        "updated_at": "2026-02-01T12:02:00Z",
                        "browser_download_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz",
                        "extra_asset_field": "drop-me"
                    },
                    {
                        "name": "evil.tar.xz",
                        "browser_download_url": "https://evil.example/payload.tar.xz",
                        "size": 100
                    },
                    {
                        "name": "mixed-evil.tar.xz",
                        "url": "https://evil.example/assets/1",
                        "browser_download_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/ok.tar.xz"
                    }
                ]
            }]
        }]);

        let BackendFrame::UpdateState(projected) = backend_frame(&frame.to_string()).unwrap() else {
            panic!("expected UpdateState");
        };
        let rel = &projected["app_state"]["available_flavors"][0]["releases"][0];
        assert_eq!(rel["tag_name"], "v73");
        assert_eq!(rel["id"], 290704256_u64);
        assert_eq!(rel["html_url"], "https://github.com/luxtorpeda-dev/luxtorpeda/releases/tag/v73");
        assert_eq!(rel["tarball_url"], "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/tarball/v73");
        assert_eq!(rel["upload_url"], "https://uploads.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256/assets{?name,label}");
        assert!(rel.get("unknown_secret").is_none());

        let assets = rel["assets"].as_array().expect("valid GitHub assets must be preserved");
        assert_eq!(assets.len(), 1, "unsafe non-GitHub assets must be filtered out");
        assert_eq!(assets[0]["name"], "luxtorpeda-v73.tar.xz");
        assert_eq!(
            assets[0]["browser_download_url"],
            "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz"
        );
        assert_eq!(assets[0]["size"], 1_234_567_u64);
        assert_eq!(assets[0]["content_type"], "application/x-xz");
        assert!(assets[0].get("extra_asset_field").is_none());
        // Page-facing UpdateState trims redundant GitHub API metadata to keep
        // high-frequency progress updates compact, while host-side backend
        // projection retains the full validated asset metadata for InstallTool.
        for trimmed_asset_key in ["id", "node_id", "label", "state", "download_count", "created_at", "updated_at", "digest", "url"] {
            assert!(assets[0].get(trimmed_asset_key).is_none(), "page asset should trim {trimmed_asset_key}");
        }
        for trimmed_rel_key in ["assets_url", "zipball_url", "node_id", "target_commitish", "created_at", "published_at", "draft", "prerelease"] {
            assert!(rel.get(trimmed_rel_key).is_none(), "page release should trim {trimmed_rel_key}");
        }
        let backend_rel = project_backend_release_for_task(&frame["app_state"]["available_flavors"][0]["releases"][0]).unwrap();
        assert_eq!(backend_rel["assets"][0]["id"], 991_u64);
        assert_eq!(
            backend_rel["assets"][0]["url"],
            "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/assets/991"
        );
        assert!(
            serde_json::to_vec(rel).unwrap().len() < serde_json::to_vec(&backend_rel).unwrap().len(),
            "page-facing release projection must stay strictly smaller than full backend release"
        );

        // Non-array assets field fails closed.
        let mut bad = empty_state();
        bad["app_state"]["available_flavors"] = json!([{
            "flavor": "Luxtorpeda",
            "releases": [{"url": "https://github.com/x/y/releases/tag/v1", "tag_name": "v1", "assets": "not-array"}]
        }]);
        assert_eq!(backend_frame(&bad.to_string()).err(), Some(ProtocolError::Invalid));
    }

    #[test]
    fn rate_gate_next_window_at_guarantees_rollover_and_catalog_extracts_directory_aliases() {
        let now = Instant::now();
        let mut gate = RateGate::new(now, 1, 128);
        assert_eq!(gate.limit_bytes(), 128);
        assert!(gate.allow(now, 128));
        assert!(!gate.allow(now, 1));
        let rollover = gate.next_window_at();
        assert!(rollover >= now + Duration::from_secs(1));
        assert!(gate.allow(rollover, 128));

        let mut frame = empty_state();
        frame["app_state"]["installed_compatibility_tools"] = json!([
            {
                "flavor": "Luxtorpeda",
                "display_name": "Luxtorpeda (v76.2.0)",
                "directory": "/home/armada/.local/share/Steam/compatibilitytools.d/Luxtorpedav76.2.0",
                "requires_restart": true,
                "used_by_games": []
            },
            {
                "flavor": "Boxtron",
                "display_name": "Boxtron v0.5.4",
                "install_path": "/home/armada/.local/share/Steam/compatibilitytools.d/boxtron-v0.5.4/",
                "requires_restart": true,
                "used_by_games": []
            },
            {
                "flavor": "Luxtorpeda",
                "display_name": "Traversal",
                "directory": "/home/armada/.local/share/Steam/compatibilitytools.d/..",
                "requires_restart": false,
                "used_by_games": []
            }
        ]);
        let catalog = extract_backend_catalog(&frame.to_string()).expect("valid catalog");
        assert_eq!(catalog.installed_tools.len(), 3);
        assert_eq!(catalog.installed_tools[0].directory_name.as_deref(), Some("Luxtorpedav76.2.0"));
        assert_eq!(catalog.installed_tools[1].directory_name.as_deref(), Some("boxtron-v0.5.4"));
        assert_eq!(catalog.installed_tools[2].directory_name, None);
    }
}
