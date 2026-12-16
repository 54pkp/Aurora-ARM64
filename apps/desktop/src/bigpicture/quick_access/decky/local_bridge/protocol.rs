//! K09 first-phase Wine Cellar protocol projection.
//!
//! Nothing is passed through as a raw frame. Client -> backend only a rebuilt
//! read-only `RequestState`; backend -> client only a projected `UpdateState`
//! or a bounded `Notification`. Every field the original frontend reads is
//! validated and rebuilt, unknown fields are dropped, and unsafe URLs, text,
//! numbers, sizes and rates are rejected. All writes (Task, install/uninstall,
//! update checks, cancellation) are refused before any backend write.

use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

pub(super) const MAX_CLIENT_FRAME: usize = 16 * 1024;
pub(super) const MAX_REQUEST_STATE: usize = 64 * 1024;
pub(super) const MAX_BACKEND_FRAME: usize = 2 * 1024 * 1024;
pub(super) const MAX_PROJECTED_STATE: usize = 1024 * 1024;
pub(super) const MAX_NOTIFICATION_CHARS: usize = 512;
pub(super) const MAX_TOOLS: usize = 128;
pub(super) const MAX_FLAVORS: usize = 8;
pub(super) const MAX_RELEASES_PER_FLAVOR: usize = 256;
pub(super) const MAX_RELEASES_TOTAL: usize = 512;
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

const FLAVORS: [&str; 5] = ["Unknown", "ProtonGE", "Luxtorpeda", "Boxtron", "SteamTinkerLaunch"];
const PROGRESS_STATES: [&str; 4] = ["Waiting", "Downloading", "Extracting", "Cancelling"];
const UPDATER_STATES: [&str; 2] = ["Idle", "Checking"];
const GITHUB_HOSTS: [&str; 5] = [
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "raw.githubusercontent.com",
];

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

fn valid_url(value: &str) -> bool {
    if value.len() > MAX_URL_CHARS || value.len() <= "https://".len() || !value.starts_with("https://") {
        return false;
    }
    if value.contains('#') || value.bytes().any(|b| b.is_ascii_control() || b == b'\\' || b == b' ') {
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
    if !GITHUB_HOSTS.contains(&host.as_str()) {
        return false;
    }
    // Only display/compare URLs: reject traversal-looking path segments anyway.
    let path = &rest[end..];
    let path = path.split('?').next().unwrap_or(path);
    if path.split('/').any(|segment| segment == "." || segment == ".." || segment.eq_ignore_ascii_case("%2e%2e")) {
        return false;
    }
    true
}

fn project_release(value: &Value) -> Result<Value, ProtocolError> {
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
    Ok(json!({"url": url, "tag_name": tag, "name": name, "body": body}))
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
}
