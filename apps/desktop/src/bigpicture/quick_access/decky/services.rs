//! Host-owned SteamUI services, read-only snapshots, and validated Aurora-local
//! action parsers. JavaScript may supply a method and arguments, never a source
//! of inventory or settings, and NO handler ever mutates Steam VDF files.
use super::context::{DEMO, GAME, MAX_BYTES, SHORTCUT, title};
use super::loader::standard::HostSafetyPolicy;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::Duration;

const MAX_TOOLS: usize = 128;
const TOOLS: &str = "compatTools";
const MAX_LAUNCH_OPTIONS_BYTES: usize = 2048;
#[allow(dead_code)]
const MAX_FETCH_HEADERS: usize = 32;
#[allow(dead_code)]
const MAX_FETCH_HEADER_BYTES: usize = 8 * 1024;
#[allow(dead_code)]
const MAX_FETCH_BODY_BYTES: usize = 1024 * 1024;
#[allow(dead_code)]
const MAX_FETCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
#[allow(dead_code)]
const MAX_URL_BYTES: usize = 4096;
#[allow(dead_code)]
const MAX_PATH_BYTES: usize = 1024;

/// Shared `reqwest::Client` reused across Decky host `fetchNoCors` requests so
/// TLS sessions and connection pools are not rebuilt per call.
#[allow(dead_code)]
fn shared_http_client() -> Result<&'static reqwest::Client, ServiceError> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::limited(5))
                .timeout(Duration::from_secs(15))
                .build()
                .ok()
        })
        .as_ref()
        .ok_or(ServiceError::Unavailable)
}

/// Sanitize a launch-options command string so plugins like Vela, LSFG, and
/// Armada Control can inspect real launch wrappers (`lsfg %command%`,
/// `MANGOHUD=1 %command%`) while credential-bearing flags or control characters
/// are never leaked.
fn sanitize_launch_options(raw: &str) -> Option<&str> {
    if raw.len() > MAX_LAUNCH_OPTIONS_BYTES {
        return None;
    }
    if raw.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
    }) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    for sensitive in [
        "--login=",
        "password=",
        "passwd=",
        "secret=",
        "token=",
        "api_key=",
        "apikey=",
        "authorization:",
        "bearer ",
        "/run/vela-npu/power",
    ] {
        if lower.contains(sensitive) {
            return None;
        }
    }
    Some(raw)
}

fn validate_resolution_str(text: &str) -> bool {
    let dimension = |d: &str| {
        !d.starts_with('0')
            && d.len() <= 5
            && d.bytes().all(|b| b.is_ascii_digit())
            && d.parse::<u16>().is_ok_and(|v| v != 0)
    };
    matches!(text, "Default" | "Native")
        || text.split_once('x').is_some_and(|(x, y)| dimension(x) && dimension(y))
}

fn app_id(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|id| *id != 0)
}

fn requested_app<'a>(snapshot: &'a Value, args: &Value) -> Option<&'a Value> {
    if args.as_object()?.len() != 1 {
        return None;
    }
    let id = app_id(args.get("appid")?)?;
    let row = if let Some(current) = snapshot.get("game").filter(|g| g.get("appid").and_then(app_id) == Some(id)) {
        current
    } else {
        // context::catalog emits a BTreeMap in AppID order.
        let apps = snapshot.get("apps")?.as_array()?;
        let at = apps
            .binary_search_by_key(&Some(id), |a| a.get("appid").and_then(app_id))
            .ok()?;
        &apps[at]
    };
    if row["hidden"] == true || row["private"] == true {
        return None;
    }
    title(row.get("display_name")?.as_str()?)?;
    Some(row)
}

fn resolution(row: &Value) -> Option<Value> {
    // Only an explicit value from a trusted snapshot can answer this API.
    let raw = row.get("resolution")?;
    if raw.is_null() {
        return Some(Value::Null);
    }
    let text = raw.as_str()?;
    validate_resolution_str(text).then(|| json!(text))
}

fn tool(name: &str, display: &str) -> Option<Value> {
    if name.len() > 96
        || display.len() > 200
        || !name.as_bytes().first()?.is_ascii_alphanumeric()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        || name.contains("..")
    {
        return None;
    }
    Some(json!({"strToolName":title(name)?,"strDisplayName":title(display)?}))
}

fn registered(builds: impl IntoIterator<Item = (String, String)>, verified_root: bool) -> Option<Value> {
    let mut list = Vec::new();
    for (name, display) in builds {
        let Some(item) = tool(&name, &display) else { continue };
        if list
            .iter()
            .any(|v: &Value| v["strToolName"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(&name)))
        {
            continue;
        }
        if list.len() == MAX_TOOLS {
            return None;
        }
        list.push(item);
    }
    // Only advertise an empty tool list when a real Steam root was verified;
    // otherwise an empty discovery result still fails closed as unavailable.
    (!list.is_empty() || verified_root).then_some(Value::Array(list))
}

fn details(snapshot: &Value, row: &Value) -> Option<Value> {
    let id = app_id(row.get("appid")?)?;
    let name = title(row.get("display_name")?.as_str()?)?;
    let mut value = json!({"appid":id,"display_name":name});
    if let Some(kind @ (GAME | DEMO | SHORTCUT)) = row.get("app_type").and_then(app_id) {
        value["app_type"] = json!(kind);
    }
    if let Some(installed) = row["installed"].as_bool() {
        value["installed"] = json!(installed);
    }
    if let Some(opts) = row["launch_options"].as_str().and_then(sanitize_launch_options) {
        value["launch_options"] = json!(opts);
    }
    if let Some(res) = resolution(row) {
        value["resolution"] = res;
    }
    if let Some(name) = row["compat_tool"].as_str()
        && let Some(tool) = find_tool(snapshot.get(TOOLS), name)
    {
        value["compat_tool"] = json!(tool);
    }
    Some(value)
}

/// O(log n) application lookup, no filesystem reads or plugin/backend calls.
/// Return None for an unavailable fact or unsupported command. In particular
/// settingsStore is populated by explicit snapshot values, not an RPC here.
pub(super) fn answer(snapshot: &Value, method: &str, args: &Value) -> Option<Value> {
    match method {
        "get_app_details" => details(snapshot, requested_app(snapshot, args)?),
        "get_resolution" => resolution(requested_app(snapshot, args)?),
        "get_launch_options" => {
            let row = requested_app(snapshot, args)?;
            let opts = row["launch_options"].as_str().and_then(sanitize_launch_options)?;
            Some(json!(opts))
        }
        "get_collections" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot.get("collections").filter(|v| v.is_array()).cloned()
        }
        "get_settings" => {
            let map = args.as_object()?;
            let settings = snapshot.get("settings")?.as_object()?;
            if map.is_empty() {
                Some(Value::Object(settings.clone()))
            } else if map.len() == 1 {
                let key = map.get("key")?.as_str()?;
                settings.get(key).cloned()
            } else {
                None
            }
        }
        "get_downloads" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot.get("downloads").filter(|v| v.is_object() || v.is_array()).cloned()
        }
        "get_power_status" => {
            if !args.as_object()?.is_empty() {
                return None;
            }
            snapshot
                .get("batteryState")
                .or_else(|| snapshot.get("power"))
                .filter(|v| v.is_object())
                .cloned()
        }
        "get_compat_tools" => {
            if !args.as_object()?.is_empty() {
                let row = requested_app(snapshot, args)?;
                // A native-only title may not show Proton choices at all.
                if row["global_compat_tools"] != true
                    || row["installed"] != true
                    || !matches!(row.get("app_type").and_then(app_id), Some(GAME | DEMO))
                {
                    return None;
                }
            }
            let list = snapshot.get(TOOLS)?.as_array()?;
            if list.len() > MAX_TOOLS {
                return None;
            }
            let rows = list
                .iter()
                .map(|item| tool(item.get("strToolName")?.as_str()?, item.get("strDisplayName")?.as_str()?))
                .collect::<Option<Vec<_>>>()?;
            Some(Value::Array(rows))
        }
        _ => None,
    }
}

/// Find only the exact registered name. Aurora's @native and @proton
/// placeholders, default selections, paths and removed tools are not pins.
fn find_tool<'a>(tools: Option<&'a Value>, name: &str) -> Option<&'a str> {
    let rows = tools?.as_array()?;
    if rows.len() > MAX_TOOLS {
        return None;
    }
    rows.iter().find_map(|row| {
        let key = row["strToolName"].as_str()?;
        if key.eq_ignore_ascii_case(name) && tool(key, row["strDisplayName"].as_str()?).is_some() {
            Some(key)
        } else {
            None
        }
    })
}

fn pin<'a>(row: &Value, pins: &BTreeMap<u32, String>, tools: &'a Value) -> Option<&'a str> {
    if row.get("compat_tool").is_some() || !matches!(row.get("app_type").and_then(app_id), Some(GAME | DEMO)) {
        return None;
    }
    let id = app_id(row.get("appid")?)?;
    find_tool(Some(tools), pins.get(&id)?)
}

#[derive(Default)]
struct Bytes(usize);
impl Write for Bytes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn add_tools(snapshot: &mut Value, tools: Value, pins: &BTreeMap<u32, String>, limit: usize) {
    // Bound compact JSON including additions without copying the library.
    let mut bytes = Bytes::default();
    if !snapshot.is_object()
        || snapshot.get(TOOLS).is_some()
        || serde_json::to_writer(&mut bytes, &*snapshot).is_err()
        || serde_json::to_writer(&mut bytes, &tools).is_err()
    {
        return;
    }
    let total = bytes.0.saturating_add(br#","compatTools":"#.len());
    if total > limit {
        return;
    }
    let cost = |row: &Value| pin(row, pins, &tools).map_or(0, |s| br#","compat_tool":"""#.len() + s.len());
    let extra = snapshot["apps"].as_array().into_iter().flatten().map(cost).sum::<usize>() + cost(&snapshot["game"]);
    if extra <= limit - total {
        let apply = |row: &mut Value| {
            if let Some(name) = pin(row, pins, &tools) {
                row["compat_tool"] = json!(name);
            }
        };
        if let Some(game) = snapshot.get_mut("game") {
            apply(game);
        }
        if let Some(apps) = snapshot.get_mut("apps").and_then(Value::as_array_mut) {
            for row in apps {
                apply(row);
            }
        }
    }
    snapshot[TOOLS] = tools;
}

fn has_steam_root() -> bool {
    local::find_steam_root().is_some_and(|root| root.join("steamapps").is_dir())
}

fn eligible(snapshot: &Value) -> bool {
    snapshot.is_object()
        && snapshot["syntheticOnly"] != true
        && snapshot.get(TOOLS).is_none()
        && (snapshot["readOnly"] == true
            || snapshot["apps"].is_array()
            || snapshot["game"].is_object())
}

fn extend_with(
    snapshot: &mut Value,
    verified_root: bool,
    builds: impl IntoIterator<Item = (String, String)>,
    pins: &BTreeMap<u32, String>,
    limit: usize,
) {
    if !eligible(snapshot) {
        return;
    }
    if let Some(tools) = registered(builds, verified_root) {
        add_tools(snapshot, tools, pins, limit);
    }
}

/// Validation/execution error for host-owned Decky service actions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServiceError {
    InvalidArgs,
    ForbiddenTarget,
    Unavailable,
    Timeout,
    Network,
    ResponseTooLarge,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FetchNoCorsRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FetchNoCorsResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FilePickerRequest {
    pub start_path: String,
    pub include_files: bool,
    pub file_regex: Option<String>,
    pub max_depth: Option<u8>,
}

/// Validated, Aurora-local host service actions for `SteamClient.Apps.*`,
/// `Router.Navigate`, `fetchNoCors`, and `openFilePicker`.
///
/// Safety invariant: `SetCompatTool`, `SetResolutionOverride`, and
/// `SetLaunchOptions` target ONLY Aurora-local overrides and NEVER mutate
/// Steam VDF files (`localconfig.vdf`, `config.vdf`, `shortcuts.vdf`).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HostServiceAction {
    SetCompatTool { appid: u32, tool_name: String },
    SetResolutionOverride { appid: u32, resolution: Option<String> },
    SetLaunchOptions { appid: u32, options: String },
    RunGame { appid: u32 },
    NavigateApp { appid: u32 },
    NavigateExternalUrl { url: String },
    OpenFilePicker(FilePickerRequest),
    FetchNoCors(FetchNoCorsRequest),
}

#[allow(dead_code)]
fn validate_http_url(raw: &str, block_loader_port: bool) -> Result<String, ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.chars().any(char::is_control) {
        return Err(ServiceError::InvalidArgs);
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or(ServiceError::ForbiddenTarget)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(ServiceError::ForbiddenTarget);
    }
    if block_loader_port {
        let lower = authority.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "127.0.0.1:1337" | "localhost:1337" | "[::1]:1337" | "0.0.0.0:1337"
        ) {
            return Err(ServiceError::ForbiddenTarget);
        }
    }
    Ok(trimmed.to_owned())
}

#[allow(dead_code)]
fn validate_picker_path(raw: &str) -> Result<String, ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.chars().any(char::is_control)
        || trimmed.contains("..")
    {
        return Err(ServiceError::InvalidArgs);
    }
    if HostSafetyPolicy::is_forbidden_write_path(trimmed) {
        return Err(ServiceError::ForbiddenTarget);
    }
    Ok(trimmed.to_owned())
}

/// Parse and validate a host service action (`SteamClient.Apps.*`,
/// `Router.Navigate`, `fetchNoCors`, `openFilePicker`).
#[allow(dead_code)]
pub(super) fn parse_host_action(method: &str, args: &Value) -> Result<HostServiceAction, ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    match method {
        "set_compat_tool" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let name = obj
                .get("tool_name")
                .or_else(|| obj.get("strToolName"))
                .and_then(Value::as_str)
                .ok_or(ServiceError::InvalidArgs)?;
            if !name.is_empty() && tool(name, name).is_none() {
                return Err(ServiceError::InvalidArgs);
            }
            Ok(HostServiceAction::SetCompatTool {
                appid,
                tool_name: name.to_owned(),
            })
        }
        "set_resolution" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let res = match obj.get("resolution") {
                Some(Value::Null) | None => None,
                Some(Value::String(s)) if validate_resolution_str(s) => Some(s.clone()),
                _ => return Err(ServiceError::InvalidArgs),
            };
            Ok(HostServiceAction::SetResolutionOverride {
                appid,
                resolution: res,
            })
        }
        "set_launch_options" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let raw = obj
                .get("options")
                .or_else(|| obj.get("launch_options"))
                .and_then(Value::as_str)
                .ok_or(ServiceError::InvalidArgs)?;
            let safe = sanitize_launch_options(raw).ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::SetLaunchOptions {
                appid,
                options: safe.to_owned(),
            })
        }
        "run_game" => {
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::RunGame { appid })
        }
        "navigate_app" | "router_navigate" => {
            if let Some(appid) = obj.get("appid").and_then(app_id) {
                return Ok(HostServiceAction::NavigateApp { appid });
            }
            let route = obj.get("route").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let id_str = route
                .strip_prefix("/library/app/")
                .and_then(|rest| rest.split('/').next())
                .ok_or(ServiceError::InvalidArgs)?;
            let appid = id_str
                .parse::<u32>()
                .ok()
                .filter(|&id| id != 0)
                .ok_or(ServiceError::InvalidArgs)?;
            Ok(HostServiceAction::NavigateApp { appid })
        }
        "open_external_url" => {
            let raw = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let url = validate_http_url(raw, true)?;
            Ok(HostServiceAction::NavigateExternalUrl { url })
        }
        "open_file_picker" => {
            let start_path = validate_picker_path(
                obj.get("start_path")
                    .or_else(|| obj.get("startPath"))
                    .and_then(Value::as_str)
                    .unwrap_or("/home"),
            )?;
            let include_files = obj
                .get("include_files")
                .or_else(|| obj.get("includeFiles"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let file_regex = match obj.get("file_regex").or_else(|| obj.get("fileRegex")) {
                Some(Value::String(s)) if !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control) => {
                    Some(s.clone())
                }
                Some(Value::Null) | None => None,
                _ => return Err(ServiceError::InvalidArgs),
            };
            let max_depth = obj
                .get("max_depth")
                .or_else(|| obj.get("maxDepth"))
                .and_then(Value::as_u64)
                .and_then(|n| u8::try_from(n).ok());
            Ok(HostServiceAction::OpenFilePicker(FilePickerRequest {
                start_path,
                include_files,
                file_regex,
                max_depth,
            }))
        }
        "fetch_no_cors" => {
            let raw_url = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let url = validate_http_url(raw_url, true)?;
            let method = obj
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_ascii_uppercase();
            if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE") {
                return Err(ServiceError::InvalidArgs);
            }
            let mut headers = Vec::new();
            let mut header_bytes = 0usize;
            if let Some(hdrs) = obj.get("headers").and_then(Value::as_object) {
                if hdrs.len() > MAX_FETCH_HEADERS {
                    return Err(ServiceError::InvalidArgs);
                }
                for (k, v) in hdrs {
                    let val = v.as_str().ok_or(ServiceError::InvalidArgs)?;
                    if k.is_empty()
                        || k.chars().any(|c| c.is_control() || c == ':')
                        || val.chars().any(char::is_control)
                    {
                        return Err(ServiceError::InvalidArgs);
                    }
                    header_bytes = header_bytes.saturating_add(k.len()).saturating_add(val.len());
                    if header_bytes > MAX_FETCH_HEADER_BYTES {
                        return Err(ServiceError::InvalidArgs);
                    }
                    headers.push((k.clone(), val.to_owned()));
                }
            }
            let body = match obj.get("body") {
                Some(Value::String(s)) if s.len() <= MAX_FETCH_BODY_BYTES => Some(s.clone()),
                Some(Value::Null) | None => None,
                _ => return Err(ServiceError::InvalidArgs),
            };
            Ok(HostServiceAction::FetchNoCors(FetchNoCorsRequest {
                url,
                method,
                headers,
                body,
            }))
        }
        _ => Err(ServiceError::Unavailable),
    }
}

/// Execute a validated `fetchNoCors` request using the shared `OnceLock<reqwest::Client>`
/// with a strict 4 MiB response body cap.
#[allow(dead_code)]
pub(super) async fn execute_fetch_no_cors(req: &FetchNoCorsRequest) -> Result<FetchNoCorsResponse, ServiceError> {
    let client = shared_http_client()?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|_| ServiceError::InvalidArgs)?;
    let mut builder = client.request(method, &req.url);
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(body) = &req.body {
        builder = builder.body(body.clone());
    }
    let mut resp = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            ServiceError::Timeout
        } else {
            ServiceError::Network
        }
    })?;
    let status = resp.status().as_u16();
    let mut headers = BTreeMap::new();
    for (name, val) in resp.headers() {
        if let Ok(s) = val.to_str() {
            headers.insert(name.as_str().to_owned(), s.to_owned());
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            ServiceError::Timeout
        } else {
            ServiceError::Network
        }
    })? {
        if bytes.len().saturating_add(chunk.len()) > MAX_FETCH_RESPONSE_BYTES {
            return Err(ServiceError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(FetchNoCorsResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// Call once on the host's blocking worker before exposing a real plugin.
/// proton_builds checks installed manifests and caches its read-only scan.
/// Never call on a paint or service-request path, or in a fixture session.
pub(super) fn extend(snapshot: &mut Value) {
    if !eligible(snapshot) {
        return;
    }
    extend_with(
        snapshot,
        has_steam_root(),
        client::proton_builds(),
        &client::app_protons(),
        MAX_BYTES,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        let game = json!({"appid":10,"app_type":GAME,"installed":true,"display_name":"游戏","launch_options":"",
            "global_compat_tools":true});
        json!({"readOnly":true,"game":game,"apps":[game,
            {"appid":20,"app_type":GAME,"display_name":"Mixed","installed":true},
            {"appid":30,"app_type":DEMO,"display_name":"Demo","installed":false,"global_compat_tools":true},
            {"appid":40,"app_type":SHORTCUT,"display_name":"Shortcut","global_compat_tools":true,"installed":true},
            {"appid":50,"app_type":GAME,"display_name":"Protected","private":true},
            {"appid":60,"app_type":GAME,"display_name":"Hidden","hidden":true},
        ]})
    }

    fn tools() -> Value {
        registered(
            [
                ("proton_11-arm64".into(), "Proton 11.0 (ARM64)".into()),
                ("GE-Proton10-34".into(), "GE Proton 10".into()),
            ],
            false,
        )
        .unwrap()
    }

    #[test]
    fn only_known_read_methods_accept_exact_typed_arguments() {
        let mut ctx = base();
        add_tools(&mut ctx, tools(), &BTreeMap::new(), MAX_BYTES);
        for method in [
            "set_setting",
            "get_setting",
            "set_launch_options",
            "add_shortcut",
            "run_game",
            "call",
            "get_app_details ",
        ] {
            assert!(answer(&ctx, method, &json!({"appid":10})).is_none());
        }
        for arguments in [
            Value::Null,
            json!([]),
            json!({"appid":"10"}),
            json!({"appid":10.0}),
            json!({"appid":0}),
            json!({"appid":true}),
            json!({"appid":-1}),
            json!({"appid":4294967296u64}),
            json!({"appid":10,"args":[]}),
            json!({"appid":50}),
            json!({"appid":60}),
            json!({"appid":666}),
        ] {
            for method in ["get_app_details", "get_resolution", "get_compat_tools"] {
                assert!(answer(&ctx, method, &arguments).is_none(), "{method} {arguments}");
            }
        }
        assert!(answer(&ctx, "get_app_details", &json!({})).is_none());
        assert!(answer(&ctx, "get_resolution", &json!({})).is_none());
    }

    #[test]
    fn details_return_only_registered_metadata_and_a_verified_empty_launch_field() {
        let mut ctx = base();
        let pins = BTreeMap::from([
            (10, "PROTON_11-arm64".into()),
            (20, "/private/other".into()),
            (40, "GE-Proton10-34".into()),
        ]);
        add_tools(&mut ctx, tools(), &pins, MAX_BYTES);
        assert_eq!(ctx["game"]["compat_tool"], ctx["apps"][0]["compat_tool"]);
        assert!(ctx["apps"][1].get("compat_tool").is_none());
        assert!(ctx["apps"][3].get("compat_tool").is_none());
        assert_eq!(
            answer(&ctx, "get_app_details", &json!({"appid":10})),
            Some(json!({
                "appid":10,"app_type":GAME,"display_name":"游戏","installed":true,"launch_options":"",
                "compat_tool":"proton_11-arm64"
            }))
        );
        ctx["apps"][1]["launch_options"] = json!("--login=private");
        ctx["apps"][1]["compat_tool"] = json!("not-registered");
        ctx["apps"][1]["install_path"] = json!("/private/path");
        ctx["apps"][1]["steam_id"] = json!(123);
        ctx["apps"][1]["icon_url"] = json!("https://site.invalid/private");
        assert_eq!(
            answer(&ctx, "get_app_details", &json!({"appid":20})),
            Some(json!({
                "appid":20,"app_type":GAME,"display_name":"Mixed","installed":true
            }))
        );
        ctx["apps"][1]["display_name"] = json!("hidden/path");
        assert!(answer(&ctx, "get_app_details", &json!({"appid":20})).is_none());
    }

    #[test]
    fn neither_a_monitor_nor_global_settings_are_a_game_resolution_override() {
        let mut ctx = base();
        ctx["screen"] = json!({"width":1920,"height":1080});
        ctx["settings"] = json!({"gamescope_game_resolution_global":"Default"});
        let args = json!({"appid":20});
        assert!(answer(&ctx, "get_resolution", &args).is_none());
        for valid in [json!("Default"), json!("Native"), json!("1280x720"), Value::Null] {
            ctx["apps"][1]["resolution"] = valid.clone();
            assert_eq!(answer(&ctx, "get_resolution", &args), Some(valid));
        }
        for invalid in [
            json!(""),
            json!("native/path"),
            json!("1280x720 --key"),
            json!("0x720"),
            json!("800x70000"),
            json!(false),
        ] {
            ctx["apps"][1]["resolution"] = invalid;
            assert!(answer(&ctx, "get_resolution", &args).is_none());
        }
    }

    #[test]
    fn unverified_compatibility_is_not_inferred_from_the_global_tool_list() {
        let mut ctx = base();
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
        assert!(registered(Vec::new(), false).is_none());
        assert_eq!(registered(Vec::new(), true), Some(json!([])));
        add_tools(&mut ctx, tools(), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), Some(tools()));
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({"appid":10})), Some(tools()));
        for id in [20, 30, 40] {
            assert!(answer(&ctx, "get_compat_tools", &json!({"appid":id})).is_none());
        }
    }

    #[test]
    fn tool_inventory_drops_paths_secrets_and_unbounded_or_duplicate_rows() {
        let rows = registered(
            [
                ("tool".into(), "Tool".into()),
                ("TOOL".into(), "Duplicate".into()),
                ("../bin/p".into(), "Path".into()),
                ("bad".into(), "user@example.invalid".into()),
                ("bad2".into(), "https://site.invalid".into()),
                ("bad3".into(), "SteamID:123456".into()),
                ("@native".into(), "Native".into()),
            ],
            false,
        );
        assert_eq!(rows, Some(json!([{"strToolName":"tool","strDisplayName":"Tool"}])));
        assert!(registered((0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())), false).is_none());
        assert!(registered((0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())), true).is_none());
        let mut ctx = base();
        ctx[TOOLS] = json!([{"strToolName":"tool","strDisplayName":"Tool","path":"/private"}]);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), rows);
        ctx[TOOLS] = json!([]);
        assert_eq!(answer(&ctx, "get_compat_tools", &json!({})), Some(json!([])));
        ctx[TOOLS] = Value::Null;
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
        ctx[TOOLS] = json!([{"strToolName":"bad name","strDisplayName":"Tool"}]);
        assert!(answer(&ctx, "get_compat_tools", &json!({})).is_none());
    }

    #[test]
    fn verified_empty_steam_root_and_omitted_apps_still_add_compat_tools() {
        // Real snapshot shape when `apps` was omitted due to MAX_BYTES and no game is running.
        let omitted_apps = json!({
            "readOnly": true,
            "language": "english",
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false}
        });

        let mut verified_empty = omitted_apps.clone();
        extend_with(&mut verified_empty, true, Vec::new(), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(verified_empty.get(TOOLS), Some(&json!([])));
        assert_eq!(answer(&verified_empty, "get_compat_tools", &json!({})), Some(json!([])));

        let mut unverified_empty = omitted_apps.clone();
        extend_with(&mut unverified_empty, false, Vec::new(), &BTreeMap::new(), MAX_BYTES);
        assert!(unverified_empty.get(TOOLS).is_none());
        assert!(answer(&unverified_empty, "get_compat_tools", &json!({})).is_none());

        let mut populated = omitted_apps.clone();
        extend_with(
            &mut populated,
            true,
            [("GE-Proton10-34".into(), "GE Proton 10".into())],
            &BTreeMap::new(),
            MAX_BYTES,
        );
        assert_eq!(
            answer(&populated, "get_compat_tools", &json!({})),
            Some(json!([{"strToolName":"GE-Proton10-34","strDisplayName":"GE Proton 10"}]))
        );

        // Oversized or over-budget tool lists still fail closed (no compatTools added).
        let mut oversized = omitted_apps.clone();
        extend_with(
            &mut oversized,
            true,
            (0..=MAX_TOOLS).map(|i| (format!("p{i}"), "Proton".into())),
            &BTreeMap::new(),
            MAX_BYTES,
        );
        assert!(oversized.get(TOOLS).is_none());
        assert!(answer(&oversized, "get_compat_tools", &json!({})).is_none());

        let mut over_budget = omitted_apps;
        extend_with(&mut over_budget, true, Vec::new(), &BTreeMap::new(), 16);
        assert!(over_budget.get(TOOLS).is_none());
        assert!(answer(&over_budget, "get_compat_tools", &json!({})).is_none());
    }

    #[test]
    fn fixtures_and_missing_library_data_never_trigger_host_discovery() {
        let mut fixture = base();
        fixture["syntheticOnly"] = json!(true);
        let mut existing = base();
        existing[TOOLS] = tools();
        for original in [fixture, existing, json!({"game":null}), Value::Null] {
            let mut ctx = original.clone();
            extend(&mut ctx);
            assert_eq!(ctx, original);
        }
    }

    #[test]
    fn metadata_and_pins_together_obey_the_snapshot_budget_and_never_replace_existing_data() {
        let pins = BTreeMap::from([(10, "proton_11-arm64".into())]);
        let sized = |limit| {
            let mut ctx = base();
            add_tools(&mut ctx, tools(), &pins, limit);
            ctx
        };
        let full = sized(MAX_BYTES);
        let bytes = serde_json::to_vec(&full).unwrap().len();
        assert_eq!(sized(bytes), full);
        let small = sized(bytes - 1);
        assert!(small.get(TOOLS).is_some());
        assert!(small["game"].get("compat_tool").is_none() && small["apps"][0].get("compat_tool").is_none());
        assert!(serde_json::to_vec(&small).unwrap().len() < bytes);
        let lower = serde_json::to_vec(&small).unwrap().len();
        assert_eq!(sized(lower), small);
        assert_eq!(sized(lower - 1), base());
        let mut existing = full.clone();
        add_tools(&mut existing, json!([]), &BTreeMap::new(), MAX_BYTES);
        assert_eq!(existing, full);
    }

    #[test]
    fn benign_launch_options_are_preserved_while_secrets_are_stripped() {
        let mut ctx = base();
        ctx["apps"][0]["launch_options"] = json!("lsfg %command%");
        ctx["game"]["launch_options"] = json!("lsfg %command%");
        assert_eq!(
            answer(&ctx, "get_launch_options", &json!({"appid": 10})),
            Some(json!("lsfg %command%"))
        );
        let det = answer(&ctx, "get_app_details", &json!({"appid": 10})).unwrap();
        assert_eq!(det["launch_options"], json!("lsfg %command%"));

        // Credential-bearing or NPU-power-path launch options are rejected/stripped.
        ctx["apps"][1]["launch_options"] = json!("--login=secret %command%");
        assert!(answer(&ctx, "get_launch_options", &json!({"appid": 20})).is_none());
        ctx["apps"][1]["launch_options"] = json!("echo 1 > /run/vela-npu/power/mode");
        assert!(answer(&ctx, "get_launch_options", &json!({"appid": 20})).is_none());
    }

    #[test]
    fn snapshot_collections_settings_downloads_and_power_answers_are_read_only() {
        let mut ctx = base();
        ctx["collections"] = json!([{"id": "local-1", "name": "Favorites", "appids": [10]}]);
        ctx["settings"] = json!({"language": "schinese"});
        ctx["downloads"] = json!({"active": []});
        ctx["batteryState"] = json!({"percent": 82, "charging": false});

        assert_eq!(
            answer(&ctx, "get_collections", &json!({})),
            Some(json!([{"id": "local-1", "name": "Favorites", "appids": [10]}]))
        );
        assert!(answer(&ctx, "get_collections", &json!({"extra": 1})).is_none());
        assert_eq!(answer(&ctx, "get_settings", &json!({"key": "language"})), Some(json!("schinese")));
        assert_eq!(answer(&ctx, "get_downloads", &json!({})), Some(json!({"active": []})));
        assert_eq!(
            answer(&ctx, "get_power_status", &json!({})),
            Some(json!({"percent": 82, "charging": false}))
        );
    }

    #[test]
    fn host_service_actions_validate_apps_router_fetch_and_file_picker() {
        assert_eq!(
            parse_host_action("set_compat_tool", &json!({"appid": 10, "tool_name": "GE-Proton10-34"})),
            Ok(HostServiceAction::SetCompatTool {
                appid: 10,
                tool_name: "GE-Proton10-34".into(),
            })
        );
        assert_eq!(
            parse_host_action("set_resolution", &json!({"appid": 10, "resolution": "1920x1080"})),
            Ok(HostServiceAction::SetResolutionOverride {
                appid: 10,
                resolution: Some("1920x1080".into()),
            })
        );
        assert_eq!(
            parse_host_action("set_launch_options", &json!({"appid": 10, "options": "MANGOHUD=1 %command%"})),
            Ok(HostServiceAction::SetLaunchOptions {
                appid: 10,
                options: "MANGOHUD=1 %command%".into(),
            })
        );
        assert_eq!(
            parse_host_action("run_game", &json!({"appid": 10})),
            Ok(HostServiceAction::RunGame { appid: 10 })
        );
        assert_eq!(
            parse_host_action("router_navigate", &json!({"route": "/library/app/400"})),
            Ok(HostServiceAction::NavigateApp { appid: 400 })
        );
        assert_eq!(
            parse_host_action("open_external_url", &json!({"url": "https://example.org/docs"})),
            Ok(HostServiceAction::NavigateExternalUrl {
                url: "https://example.org/docs".into(),
            })
        );
        // Never allow fetchNoCors or open_external_url to target Decky Loader's port 1337 or file://.
        assert_eq!(
            parse_host_action("fetch_no_cors", &json!({"url": "http://127.0.0.1:1337/auth/token"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert_eq!(
            parse_host_action("open_external_url", &json!({"url": "file:///etc/passwd"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert!(parse_host_action(
            "fetch_no_cors",
            &json!({"url": "http://127.0.0.1:9090/version", "method": "GET"})
        )
        .is_ok());
        // File picker blocks traversal, NPU power path, and Steam VDFs.
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"start_path": "/run/vela-npu/power/mode"})),
            Err(ServiceError::ForbiddenTarget)
        );
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"start_path": "/home/deck/../etc"})),
            Err(ServiceError::InvalidArgs)
        );
        assert!(parse_host_action("open_file_picker", &json!({"start_path": "/home/deck/Downloads"})).is_ok());
    }
}
