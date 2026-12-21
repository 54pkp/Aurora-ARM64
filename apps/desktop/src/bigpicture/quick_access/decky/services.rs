//! Host-owned SteamUI services, read-only snapshots, and validated Aurora-local
//! action parsers. JavaScript may supply a method and arguments, never a source
//! of inventory or settings, and NO handler ever mutates Steam VDF files.
use super::context::{DEMO, GAME, MAX_BYTES, SHORTCUT, title};
use super::loader::standard::HostSafetyPolicy;
use super::local_bridge::{LoopbackScheme, LoopbackVerifyError, parse_loopback_target};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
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
const MAX_PICKER_EXTENSIONS: usize = 64;
const MAX_PICKER_EXTENSION_LEN: usize = 32;
const MAX_BACKEND_ARGS: usize = 16;
const MAX_BACKEND_ARGS_BYTES: usize = 64 * 1024;
const MAX_COLLECTION_NAME_CHARS: usize = 128;
const MAX_COLLECTION_SYNC_APPS: usize = 4096;
const MAX_COLLECTION_SYNC_RAW_APPS: usize = 8192;
const MAX_STREAM_ID: u64 = (1u64 << 53) - 1;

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
    pub body_base64: bool,
}

/// Self-contained RFC 4648 standard Base64 encoder (zero extra crate dependencies).
pub(super) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Self-contained RFC 4648 standard Base64 decoder (zero extra crate dependencies)
/// with strict alphabet/padding validation and bounded decoded byte cap.
pub(super) fn decode_base64(input: &str, max_decoded_bytes: usize) -> Result<Vec<u8>, ServiceError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(ServiceError::InvalidArgs);
    }
    let padding = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let expected_len = (bytes.len() / 4) * 3 - padding;
    if expected_len > max_decoded_bytes {
        return Err(ServiceError::InvalidArgs);
    }
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(expected_len);
    let total_chunks = bytes.len() / 4;
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == total_chunks;
        let a = val(chunk[0]).ok_or(ServiceError::InvalidArgs)?;
        let b = val(chunk[1]).ok_or(ServiceError::InvalidArgs)?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (b & 0x0f) != 0 {
                return Err(ServiceError::InvalidArgs);
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(ServiceError::InvalidArgs);
            }
            let c = val(chunk[2]).ok_or(ServiceError::InvalidArgs)?;
            if (c & 0x03) != 0 {
                return Err(ServiceError::InvalidArgs);
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = val(chunk[2]).ok_or(ServiceError::InvalidArgs)?;
            let d = val(chunk[3]).ok_or(ServiceError::InvalidArgs)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

/// Maximum decoded custom artwork payload size (8 MiB).
pub(super) const MAX_CUSTOM_ARTWORK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CustomArtworkRequest {
    pub appid: u32,
    pub asset_type: u8,
    pub slot: &'static str,
    pub ext: &'static str,
    pub bytes: Vec<u8>,
}

pub(super) fn artwork_slot_name(asset_type: u8) -> Option<&'static str> {
    match asset_type {
        0 => Some("capsule"),
        1 => Some("hero"),
        2 => Some("logo"),
        3 => Some("icon"),
        4 => Some("wide"),
        _ => None,
    }
}

pub(super) fn detect_artwork_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

pub(super) fn parse_set_custom_artwork_args(args: &Value) -> Result<CustomArtworkRequest, ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    let appid = obj
        .get("appid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&id| id > 0)
        .ok_or(ServiceError::InvalidArgs)?;
    let asset_type = obj
        .get("asset_type")
        .or_else(|| obj.get("assetType"))
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0);
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    let raw_data = obj
        .get("data")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ServiceError::InvalidArgs)?;
    let b64_payload = if let Some(rest) = raw_data.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',').ok_or(ServiceError::InvalidArgs)?;
        if !meta.to_ascii_lowercase().ends_with(";base64") {
            return Err(ServiceError::InvalidArgs);
        }
        payload
    } else {
        raw_data
    };
    let bytes = decode_base64(b64_payload, MAX_CUSTOM_ARTWORK_BYTES)?;
    let ext = detect_artwork_ext(&bytes).ok_or(ServiceError::InvalidArgs)?;
    Ok(CustomArtworkRequest {
        appid,
        asset_type,
        slot,
        ext,
        bytes,
    })
}

pub(super) fn parse_clear_custom_artwork_args(args: &Value) -> Result<(u32, u8, &'static str), ServiceError> {
    let obj = args.as_object().ok_or(ServiceError::InvalidArgs)?;
    let appid = obj
        .get("appid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&id| id > 0)
        .ok_or(ServiceError::InvalidArgs)?;
    let asset_type = obj
        .get("asset_type")
        .or_else(|| obj.get("assetType"))
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0);
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    Ok((appid, asset_type, slot))
}

/// Strictly Aurora-local custom artwork root (`$XDG_DATA_HOME/aurora/custom-art`).
/// NEVER writes to Steam `userdata/*/config/grid/` or any Steam VDF.
pub(super) fn custom_artwork_root() -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(xdg).join("aurora").join("custom-art"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(
            std::path::PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("aurora")
                .join("custom-art"),
        );
    }
    if let Some(local_app) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(local_app).join("aurora").join("custom-art"));
    }
    None
}

fn ensure_non_symlink_dir(path: &std::path::Path) -> Result<(), ServiceError> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ServiceError::ForbiddenTarget);
        }
        return Ok(());
    }
    std::fs::create_dir_all(path).map_err(|_| ServiceError::Unavailable)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| ServiceError::Unavailable)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ServiceError::ForbiddenTarget);
    }
    Ok(())
}

pub(super) fn save_custom_artwork_at(
    base_dir: &std::path::Path,
    req: &CustomArtworkRequest,
) -> Result<std::path::PathBuf, ServiceError> {
    if req.appid == 0 || req.bytes.is_empty() || req.bytes.len() > MAX_CUSTOM_ARTWORK_BYTES {
        return Err(ServiceError::InvalidArgs);
    }
    let detected = detect_artwork_ext(&req.bytes).ok_or(ServiceError::InvalidArgs)?;
    let slot = artwork_slot_name(req.asset_type).ok_or(ServiceError::InvalidArgs)?;
    ensure_non_symlink_dir(base_dir)?;
    let app_dir = base_dir.join(req.appid.to_string());
    ensure_non_symlink_dir(&app_dir)?;
    let target = app_dir.join(format!("{slot}.{detected}"));
    if let Ok(meta) = std::fs::symlink_metadata(&target)
        && meta.file_type().is_symlink()
    {
        return Err(ServiceError::ForbiddenTarget);
    }
    let tmp = app_dir.join(format!(".{slot}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    #[cfg(target_os = "linux")]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| ServiceError::Unavailable)?
    };
    #[cfg(not(target_os = "linux"))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|_| ServiceError::Unavailable)?;
    use std::io::Write;
    if file.write_all(&req.bytes).is_err() || file.sync_all().is_err() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(ServiceError::Unavailable);
    }
    drop(file);
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(ServiceError::Unavailable);
    }
    for old_ext in ["png", "jpg", "webp"] {
        if old_ext != detected {
            let stale = app_dir.join(format!("{slot}.{old_ext}"));
            if let Ok(meta) = std::fs::symlink_metadata(&stale)
                && !meta.file_type().is_symlink()
                && meta.is_file()
            {
                let _ = std::fs::remove_file(&stale);
            }
        }
    }
    Ok(target)
}

pub(super) fn save_custom_artwork(req: &CustomArtworkRequest) -> Result<String, ServiceError> {
    let root = custom_artwork_root().ok_or(ServiceError::Unavailable)?;
    let path = save_custom_artwork_at(&root, req)?;
    Ok(path.to_string_lossy().into_owned())
}

pub(super) fn clear_custom_artwork_at(
    base_dir: &std::path::Path,
    appid: u32,
    asset_type: u8,
) -> Result<bool, ServiceError> {
    if appid == 0 {
        return Err(ServiceError::InvalidArgs);
    }
    let slot = artwork_slot_name(asset_type).ok_or(ServiceError::InvalidArgs)?;
    let app_dir = base_dir.join(appid.to_string());
    let Ok(dir_meta) = std::fs::symlink_metadata(&app_dir) else {
        return Ok(false);
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(ServiceError::ForbiddenTarget);
    }
    let mut removed = false;
    for ext in ["png", "jpg", "webp"] {
        let path = app_dir.join(format!("{slot}.{ext}"));
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(ServiceError::ForbiddenTarget);
            }
            if meta.is_file() && std::fs::remove_file(&path).is_ok() {
                removed = true;
            }
        }
    }
    Ok(removed)
}

pub(super) fn clear_custom_artwork(appid: u32, asset_type: u8) -> Result<bool, ServiceError> {
    let root = custom_artwork_root().ok_or(ServiceError::Unavailable)?;
    clear_custom_artwork_at(&root, appid, asset_type)
}

/// Prune stale members from an Aurora-local collection so `Save()` after
/// `RemoveApps()` persists exact membership in `collections.json` (NEVER `sharedconfig.vdf`).
pub(super) fn prune_local_collection_members(
    owner: u64,
    name: &str,
    keep_appids: &[u32],
) -> Result<usize, ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Ok(0);
    };
    let key = shelf.id(idx);
    let to_remove: Vec<u32> = shelf.groups()[idx]
        .games
        .iter()
        .copied()
        .filter(|id| !keep_appids.contains(id))
        .collect();
    for appid in to_remove {
        shelf
            .apply(owner, Edit::Set(key, appid, false))
            .map_err(|_| ServiceError::Unavailable)?;
    }
    let remaining = shelf
        .groups()
        .iter()
        .enumerate()
        .find(|(i, _)| shelf.id(*i) == key)
        .map_or(0, |(_, g)| g.games.len());
    Ok(remaining)
}

/// Remove explicit `appids` from an Aurora-local collection (`collections.json` only,
/// NEVER `sharedconfig.vdf`).
pub(super) fn remove_apps_from_local_collection(
    owner: u64,
    name: &str,
    remove_appids: &[u32],
) -> Result<(String, usize), ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Err(ServiceError::InvalidArgs);
    };
    let key = shelf.id(idx);
    for &appid in remove_appids {
        if appid > 0 {
            shelf
                .apply(owner, Edit::Set(key, appid, false))
                .map_err(|_| ServiceError::Unavailable)?;
        }
    }
    let remaining = shelf
        .groups()
        .iter()
        .enumerate()
        .find(|(i, _)| shelf.id(*i) == key)
        .map_or(0, |(_, g)| g.games.len());
    Ok((key.to_string(), remaining))
}

/// Delete an Aurora-local collection (`collections.json` only, NEVER `sharedconfig.vdf`).
pub(super) fn delete_local_collection(owner: u64, name: &str) -> Result<bool, ServiceError> {
    use client::collections::local::{Edit, Shelf};
    if owner == 0 || name.trim().is_empty() {
        return Err(ServiceError::InvalidArgs);
    }
    let mut shelf = Shelf::load(owner).map_err(|_| ServiceError::Unavailable)?;
    let wanted = name.trim().to_lowercase();
    let Some(idx) = shelf
        .groups()
        .iter()
        .position(|g| g.name.to_lowercase() == wanted)
    else {
        return Ok(false);
    };
    let key = shelf.id(idx);
    shelf
        .apply(owner, Edit::Delete(key))
        .map_err(|_| ServiceError::Unavailable)?;
    Ok(true)
}

fn is_binary_content_type(headers: &BTreeMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| {
            let mime = v.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            mime.starts_with("image/")
                || mime.starts_with("audio/")
                || mime.starts_with("video/")
                || mime.starts_with("font/")
                || matches!(
                    mime.as_str(),
                    "application/octet-stream"
                        | "application/zip"
                        | "application/gzip"
                        | "application/pdf"
                        | "application/wasm"
                )
        })
        .unwrap_or(false)
}

pub(super) fn encode_fetch_body(headers: &BTreeMap<String, String>, bytes: &[u8]) -> (String, bool) {
    if is_binary_content_type(headers) {
        return (encode_base64(bytes), true);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), false),
        Err(_) => (encode_base64(bytes), true),
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FilePickerRequest {
    pub selection_type: u8, // 0 = File, 1 = Folder
    pub start_path: String,
    pub include_files: bool,
    pub include_folders: bool,
    pub valid_file_extensions: Vec<String>,
    pub file_regex: Option<String>,
    pub default_hidden: bool,
    pub allow_all_files: bool,
    pub max_depth: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoopbackFetchRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeckyBackendRequest {
    pub route: String,
    pub args: Vec<serde_json::Value>,
    pub requires_confirmation: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CollectionSyncRequest {
    pub name: String,
    pub appids: Vec<u32>,
}

/// Validated, Aurora-local host service actions for `SteamClient.Apps.*`,
/// `Router.Navigate`, `fetchNoCors`, `openFilePicker`, loopback HTTP/streams,
/// allowlisted `DeckyBackend.call`, and Aurora-local collection sync.
///
/// Safety invariant: `SetCompatTool`, `SetResolutionOverride`,
/// `SetLaunchOptions`, and `CollectionSyncLocal` target ONLY Aurora-local
/// storage and NEVER mutate Steam VDF files (`localconfig.vdf`, `config.vdf`,
/// `shortcuts.vdf`, `sharedconfig.vdf`).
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
    LoopbackFetch(LoopbackFetchRequest),
    LoopbackStreamOpen { stream_id: u64, request: LoopbackFetchRequest },
    LoopbackStreamClose { stream_id: u64 },
    DeckyBackendCall(DeckyBackendRequest),
    CollectionSyncLocal(CollectionSyncRequest),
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

fn path_within_prefix(path: &str, prefix: &str) -> bool {
    let base = prefix.trim_end_matches('/');
    !base.is_empty()
        && (path == base
            || (path.starts_with(base) && path.as_bytes().get(base.len()) == Some(&b'/')))
}

fn contains_forbidden_steam_config_segment(normalized_lower: &str) -> bool {
    for segment in ["/.local/share/steam/config", "/.steam/steam/config"] {
        if let Some(idx) = normalized_lower.find(segment) {
            let after = idx + segment.len();
            if after == normalized_lower.len() || normalized_lower.as_bytes().get(after) == Some(&b'/') {
                return true;
            }
        }
    }
    normalized_lower.ends_with(".vdf")
}

fn default_picker_home() -> String {
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if trimmed.starts_with('/')
            && trimmed.len() <= MAX_PATH_BYTES
            && !trimmed.chars().any(char::is_control)
            && !trimmed.contains("..")
        {
            return trimmed.to_owned();
        }
    }
    "/home".to_owned()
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
    let normalized_lower = trimmed.replace('\\', "/").to_ascii_lowercase();
    for blocked in ["/run/vela-npu/power", "/proc", "/sys", "/dev", "/etc"] {
        if path_within_prefix(&normalized_lower, blocked) {
            return Err(ServiceError::ForbiddenTarget);
        }
    }
    if contains_forbidden_steam_config_segment(&normalized_lower) {
        return Err(ServiceError::ForbiddenTarget);
    }
    let within_home_root = path_within_prefix(&normalized_lower, "/home");
    let within_env_home = std::env::var("HOME").ok().is_some_and(|home| {
        let h = home.trim().replace('\\', "/").to_ascii_lowercase();
        h.starts_with('/') && path_within_prefix(&normalized_lower, &h)
    });
    let within_removable_media = path_within_prefix(&normalized_lower, "/run/media")
        || path_within_prefix(&normalized_lower, "/mnt");
    if !within_home_root && !within_env_home && !within_removable_media {
        return Err(ServiceError::ForbiddenTarget);
    }
    Ok(trimmed.to_owned())
}

fn parse_optional_bool(
    obj: &serde_json::Map<String, Value>,
    snake: &str,
    camel: &str,
    default: bool,
) -> Result<bool, ServiceError> {
    match obj.get(snake).or_else(|| obj.get(camel)) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(ServiceError::InvalidArgs),
    }
}

fn parse_http_method_headers_body(
    obj: &serde_json::Map<String, Value>,
) -> Result<(String, Vec<(String, String)>, Option<String>), ServiceError> {
    let method = match obj.get("method") {
        None | Some(Value::Null) => "GET".to_owned(),
        Some(Value::String(s)) => s.trim().to_ascii_uppercase(),
        _ => return Err(ServiceError::InvalidArgs),
    };
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(ServiceError::InvalidArgs);
    }
    let mut headers = Vec::new();
    let mut header_bytes = 0usize;
    let mut push_header = |k: &str, v: &str| -> Result<(), ServiceError> {
        if headers.len() >= MAX_FETCH_HEADERS
            || k.is_empty()
            || k.chars().any(|c| c.is_control() || c == ':')
            || v.chars().any(char::is_control)
        {
            return Err(ServiceError::InvalidArgs);
        }
        header_bytes = header_bytes.saturating_add(k.len()).saturating_add(v.len());
        if header_bytes > MAX_FETCH_HEADER_BYTES {
            return Err(ServiceError::InvalidArgs);
        }
        headers.push((k.to_owned(), v.to_owned()));
        Ok(())
    };
    match obj.get("headers") {
        None | Some(Value::Null) => {}
        Some(Value::Object(hdrs)) => {
            if hdrs.len() > MAX_FETCH_HEADERS {
                return Err(ServiceError::InvalidArgs);
            }
            for (k, v) in hdrs {
                let val = v.as_str().ok_or(ServiceError::InvalidArgs)?;
                push_header(k, val)?;
            }
        }
        Some(Value::Array(pairs)) => {
            if pairs.len() > MAX_FETCH_HEADERS {
                return Err(ServiceError::InvalidArgs);
            }
            for pair in pairs {
                let arr = pair.as_array().ok_or(ServiceError::InvalidArgs)?;
                if arr.len() != 2 {
                    return Err(ServiceError::InvalidArgs);
                }
                let k = arr[0].as_str().ok_or(ServiceError::InvalidArgs)?;
                let v = arr[1].as_str().ok_or(ServiceError::InvalidArgs)?;
                push_header(k, v)?;
            }
        }
        _ => return Err(ServiceError::InvalidArgs),
    }
    let body = match obj.get("body") {
        Some(Value::String(s)) if s.len() <= MAX_FETCH_BODY_BYTES => Some(s.clone()),
        Some(Value::Null) | None => None,
        _ => return Err(ServiceError::InvalidArgs),
    };
    Ok((method, headers, body))
}

fn parse_stream_id(obj: &serde_json::Map<String, Value>) -> Result<u64, ServiceError> {
    let id = obj
        .get("stream_id")
        .or_else(|| obj.get("streamId"))
        .and_then(Value::as_u64)
        .ok_or(ServiceError::InvalidArgs)?;
    if id == 0 || id > MAX_STREAM_ID {
        return Err(ServiceError::InvalidArgs);
    }
    Ok(id)
}

fn parse_loopback_request(obj: &serde_json::Map<String, Value>) -> Result<LoopbackFetchRequest, ServiceError> {
    let raw_url = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
    let target = parse_loopback_target(raw_url).map_err(|err| match err {
        LoopbackVerifyError::ForbiddenPort | LoopbackVerifyError::NonLoopbackHost => ServiceError::ForbiddenTarget,
        _ => ServiceError::InvalidArgs,
    })?;
    if target.scheme != LoopbackScheme::Http {
        return Err(ServiceError::ForbiddenTarget);
    }
    let (method, headers, body) = parse_http_method_headers_body(obj)?;
    Ok(LoopbackFetchRequest {
        url: raw_url.trim().to_owned(),
        method,
        headers,
        body,
    })
}

fn parse_decky_backend_call(obj: &serde_json::Map<String, Value>) -> Result<DeckyBackendRequest, ServiceError> {
    let route = obj
        .get("route")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or(ServiceError::InvalidArgs)?;
    let requires_confirmation = match route {
        "loader/get_plugins" | "utilities/get_user_info" => false,
        "utilities/install_plugin" | "loader/reload_plugin" => true,
        _ => return Err(ServiceError::ForbiddenTarget),
    };
    let args = match obj.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_BACKEND_ARGS {
                return Err(ServiceError::InvalidArgs);
            }
            if HostSafetyPolicy::has_forbidden_npu_path_arg(arr) {
                return Err(ServiceError::ForbiddenTarget);
            }
            let mut bytes = Bytes::default();
            if serde_json::to_writer(&mut bytes, arr).is_err() || bytes.0 > MAX_BACKEND_ARGS_BYTES {
                return Err(ServiceError::InvalidArgs);
            }
            arr.clone()
        }
        _ => return Err(ServiceError::InvalidArgs),
    };
    Ok(DeckyBackendRequest {
        route: route.to_owned(),
        args,
        requires_confirmation,
    })
}

fn has_disallowed_control_or_bidi(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
    })
}

fn parse_collection_sync_local(
    obj: &serde_json::Map<String, Value>,
) -> Result<CollectionSyncRequest, ServiceError> {
    let raw_name = obj.get("name").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
    let trimmed = raw_name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_COLLECTION_NAME_CHARS
        || has_disallowed_control_or_bidi(trimmed)
    {
        return Err(ServiceError::InvalidArgs);
    }
    if HostSafetyPolicy::is_forbidden_write_path(trimmed) {
        return Err(ServiceError::ForbiddenTarget);
    }
    let raw_appids = obj
        .get("appids")
        .and_then(Value::as_array)
        .ok_or(ServiceError::InvalidArgs)?;
    if raw_appids.len() > MAX_COLLECTION_SYNC_RAW_APPS {
        return Err(ServiceError::InvalidArgs);
    }
    let mut seen = BTreeSet::new();
    let mut appids = Vec::with_capacity(raw_appids.len().min(MAX_COLLECTION_SYNC_APPS));
    for item in raw_appids {
        let id = app_id(item).ok_or(ServiceError::InvalidArgs)?;
        if seen.insert(id) {
            if appids.len() >= MAX_COLLECTION_SYNC_APPS {
                return Err(ServiceError::InvalidArgs);
            }
            appids.push(id);
        }
    }
    Ok(CollectionSyncRequest {
        name: trimmed.to_owned(),
        appids,
    })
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
                .get("tool")
                .or_else(|| obj.get("tool_name"))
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
            // Only an explicit null resets the scoped override; a missing or mistyped field is not a reset.
            if obj.len() != 2 {
                return Err(ServiceError::InvalidArgs);
            }
            let appid = obj.get("appid").and_then(app_id).ok_or(ServiceError::InvalidArgs)?;
            let res = match obj.get("resolution") {
                Some(Value::Null) => None,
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
            let selection_type = match obj.get("selection_type").or_else(|| obj.get("selectionType")) {
                None | Some(Value::Null) => 0u8,
                Some(v) => match v.as_u64() {
                    Some(0) => 0u8,
                    Some(1) => 1u8,
                    _ => return Err(ServiceError::InvalidArgs),
                },
            };
            let raw_start = match obj.get("start_path").or_else(|| obj.get("startPath")) {
                None | Some(Value::Null) => default_picker_home(),
                Some(Value::String(s)) if s.trim().is_empty() => default_picker_home(),
                Some(Value::String(s)) => s.clone(),
                _ => return Err(ServiceError::InvalidArgs),
            };
            let start_path = validate_picker_path(&raw_start)?;
            let include_files = parse_optional_bool(obj, "include_files", "includeFiles", true)?;
            let include_folders = parse_optional_bool(obj, "include_folders", "includeFolders", true)?;
            let valid_file_extensions = match obj
                .get("valid_file_extensions")
                .or_else(|| obj.get("validFileExtensions"))
            {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(arr)) => {
                    if arr.len() > MAX_PICKER_EXTENSIONS {
                        return Err(ServiceError::InvalidArgs);
                    }
                    let mut exts = Vec::with_capacity(arr.len());
                    for item in arr {
                        let s = item.as_str().ok_or(ServiceError::InvalidArgs)?.trim();
                        if s.is_empty()
                            || s.len() > MAX_PICKER_EXTENSION_LEN
                            || s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\'))
                            || s.contains("..")
                        {
                            return Err(ServiceError::InvalidArgs);
                        }
                        exts.push(s.to_owned());
                    }
                    exts
                }
                _ => return Err(ServiceError::InvalidArgs),
            };
            let file_regex = match obj.get("file_regex").or_else(|| obj.get("fileRegex")) {
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::String(s)) if s.len() <= 256 && !s.chars().any(char::is_control) => {
                    Some(s.clone())
                }
                Some(Value::Null) | None => None,
                _ => return Err(ServiceError::InvalidArgs),
            };
            let default_hidden = parse_optional_bool(obj, "default_hidden", "defaultHidden", false)?;
            let allow_all_files = parse_optional_bool(obj, "allow_all_files", "allowAllFiles", true)?;
            let max_depth = match obj
                .get("max_depth")
                .or_else(|| obj.get("maxDepth"))
                .or_else(|| obj.get("max"))
            {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let n = v.as_u64().ok_or(ServiceError::InvalidArgs)?;
                    Some(u8::try_from(n).map_err(|_| ServiceError::InvalidArgs)?)
                }
            };
            Ok(HostServiceAction::OpenFilePicker(FilePickerRequest {
                selection_type,
                start_path,
                include_files,
                include_folders,
                valid_file_extensions,
                file_regex,
                default_hidden,
                allow_all_files,
                max_depth,
            }))
        }
        "fetch_no_cors" => {
            let raw_url = obj.get("url").and_then(Value::as_str).ok_or(ServiceError::InvalidArgs)?;
            let url = validate_http_url(raw_url, true)?;
            let (method, headers, body) = parse_http_method_headers_body(obj)?;
            Ok(HostServiceAction::FetchNoCors(FetchNoCorsRequest {
                url,
                method,
                headers,
                body,
            }))
        }
        "loopback_fetch" => Ok(HostServiceAction::LoopbackFetch(parse_loopback_request(obj)?)),
        "loopback_stream_open" => {
            let stream_id = parse_stream_id(obj)?;
            let request = parse_loopback_request(obj)?;
            Ok(HostServiceAction::LoopbackStreamOpen { stream_id, request })
        }
        "loopback_stream_close" => {
            let stream_id = parse_stream_id(obj)?;
            Ok(HostServiceAction::LoopbackStreamClose { stream_id })
        }
        "decky_backend_call" => Ok(HostServiceAction::DeckyBackendCall(parse_decky_backend_call(obj)?)),
        "collection_sync_local" => Ok(HostServiceAction::CollectionSyncLocal(
            parse_collection_sync_local(obj)?,
        )),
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
    let (body, body_base64) = encode_fetch_body(&headers, &bytes);
    Ok(FetchNoCorsResponse {
        status,
        headers,
        body,
        body_base64,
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
    let apply_resolution = |row: &mut Value| {
        if row.get("resolution").is_some()
            || row["private"] == true
            || row["hidden"] == true
        {
            return;
        }
        let Some(appid) = row.get("appid").and_then(app_id) else {
            return;
        };
        if let Some(res) = client::runtime_config::get(appid).resolution_override
            && validate_resolution_str(&res)
        {
            row["resolution"] = json!(res);
        }
    };
    if let Some(game) = snapshot.get_mut("game") {
        apply_resolution(game);
    }
    if let Some(apps) = snapshot.get_mut("apps").and_then(Value::as_array_mut) {
        for row in apps {
            apply_resolution(row);
        }
    }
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
    fn resolution_reset_must_explicitly_name_one_app() {
        for args in [
            json!({"appid": 11}),
            json!({"appid": 11, "resoluton": null}),
            json!({"appid": 11, "resolution": null, "global": true}),
            json!({"appid": 0, "resolution": null}),
        ] {
            assert_eq!(parse_host_action("set_resolution", &args), Err(ServiceError::InvalidArgs));
        }
        assert_eq!(
            parse_host_action("set_resolution", &json!({"appid": 11, "resolution": null})),
            Ok(HostServiceAction::SetResolutionOverride { appid: 11, resolution: None })
        );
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
            parse_host_action("set_compat_tool", &json!({"appid": 10, "tool": "GE-Proton10-34"})),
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

    #[test]
    fn open_file_picker_parses_nine_arg_contract_and_blocks_sensitive_paths() {
        let parsed = parse_host_action(
            "open_file_picker",
            &json!({
                "selectionType": 1,
                "startPath": "/home/deck/Downloads",
                "includeFiles": false,
                "includeFolders": true,
                "fileRegex": "^.*\\.yaml$",
                "validFileExtensions": ["yaml", "yml", "json"],
                "defaultHidden": true,
                "allowAllFiles": false,
                "max": 4
            }),
        )
        .unwrap();
        assert_eq!(
            parsed,
            HostServiceAction::OpenFilePicker(FilePickerRequest {
                selection_type: 1,
                start_path: "/home/deck/Downloads".into(),
                include_files: false,
                include_folders: true,
                valid_file_extensions: vec!["yaml".into(), "yml".into(), "json".into()],
                file_regex: Some("^.*\\.yaml$".into()),
                default_hidden: true,
                allow_all_files: false,
                max_depth: Some(4),
            })
        );

        // Strictly deny /run/vela-npu/power/, Steam config dirs, VDFs, and non-$HOME roots.
        for forbidden in [
            "/run/vela-npu/power",
            "/run/vela-npu/power/profile",
            "/home/deck/.local/share/Steam/config",
            "/home/deck/.local/share/Steam/config/loginusers.vdf",
            "/home/deck/.steam/steam/config/localconfig.vdf",
            "/etc/passwd",
        ] {
            assert_eq!(
                parse_host_action("open_file_picker", &json!({"startPath": forbidden})),
                Err(ServiceError::ForbiddenTarget),
                "path must be rejected: {forbidden}"
            );
        }

        // Invalid selectionType or extension traversal fails closed.
        assert_eq!(
            parse_host_action("open_file_picker", &json!({"selectionType": 2, "startPath": "/home/deck"})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action(
                "open_file_picker",
                &json!({"startPath": "/home/deck", "validFileExtensions": ["../sh"]})
            ),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn loopback_fetch_and_stream_actions_enforce_loopback_and_port_1337_redline() {
        let fetched = parse_host_action(
            "loopback_fetch",
            &json!({
                "url": "http://127.0.0.1:9090/proxies",
                "method": "PATCH",
                "headers": {"Content-Type": "application/json"},
                "body": "{\"name\":\"DIRECT\"}"
            }),
        )
        .unwrap();
        assert_eq!(
            fetched,
            HostServiceAction::LoopbackFetch(LoopbackFetchRequest {
                url: "http://127.0.0.1:9090/proxies".into(),
                method: "PATCH".into(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: Some("{\"name\":\"DIRECT\"}".into()),
            })
        );

        let opened = parse_host_action(
            "loopback_stream_open",
            &json!({
                "streamId": 42,
                "url": "http://localhost:9090/traffic",
                "method": "GET"
            }),
        )
        .unwrap();
        assert_eq!(
            opened,
            HostServiceAction::LoopbackStreamOpen {
                stream_id: 42,
                request: LoopbackFetchRequest {
                    url: "http://localhost:9090/traffic".into(),
                    method: "GET".into(),
                    headers: vec![],
                    body: None,
                },
            }
        );

        assert_eq!(
            parse_host_action("loopback_stream_close", &json!({"streamId": 42})),
            Ok(HostServiceAction::LoopbackStreamClose { stream_id: 42 })
        );

        // Hard blocks: port 1337, privileged ports, external hosts, ws:// scheme, zero streamId.
        for blocked in [
            "http://127.0.0.1:1337/auth/token",
            "http://localhost:1337/plugins",
            "http://[::1]:1337/ws",
            "http://127.0.0.1:80/status",
            "http://example.com:9090/status",
            "ws://127.0.0.1:9090/traffic",
        ] {
            assert_eq!(
                parse_host_action("loopback_fetch", &json!({"url": blocked})),
                Err(ServiceError::ForbiddenTarget),
                "loopback URL must be blocked: {blocked}"
            );
        }
        assert_eq!(
            parse_host_action("loopback_stream_close", &json!({"streamId": 0})),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn decky_backend_call_enforces_strict_route_allowlist_and_npu_arg_redline() {
        assert_eq!(
            parse_host_action("decky_backend_call", &json!({"route": "loader/get_plugins", "args": []})),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "loader/get_plugins".into(),
                args: vec![],
                requires_confirmation: false,
            }))
        );
        assert_eq!(
            parse_host_action("decky_backend_call", &json!({"route": "utilities/get_user_info"})),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "utilities/get_user_info".into(),
                args: vec![],
                requires_confirmation: false,
            }))
        );
        assert_eq!(
            parse_host_action(
                "decky_backend_call",
                &json!({"route": "utilities/install_plugin", "args": ["https://example.invalid/p.zip"]})
            ),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "utilities/install_plugin".into(),
                args: vec![json!("https://example.invalid/p.zip")],
                requires_confirmation: true,
            }))
        );
        assert_eq!(
            parse_host_action(
                "decky_backend_call",
                &json!({"route": "loader/reload_plugin", "args": ["Demo"]})
            ),
            Ok(HostServiceAction::DeckyBackendCall(DeckyBackendRequest {
                route: "loader/reload_plugin".into(),
                args: vec![json!("Demo")],
                requires_confirmation: true,
            }))
        );

        for forbidden_route in [
            "loader/uninstall_plugin",
            "utilities/exec",
            "settings/set",
            "npu/set_npu_profile",
            "../loader/get_plugins",
        ] {
            assert_eq!(
                parse_host_action("decky_backend_call", &json!({"route": forbidden_route})),
                Err(ServiceError::ForbiddenTarget),
                "arbitrary route must be rejected: {forbidden_route}"
            );
        }

        // NPU power path in args is forbidden even on allowlisted routes.
        assert_eq!(
            parse_host_action(
                "decky_backend_call",
                &json!({"route": "loader/reload_plugin", "args": ["/run/vela-npu/power/mode"]})
            ),
            Err(ServiceError::ForbiddenTarget)
        );
    }

    #[test]
    fn collection_sync_local_validates_name_caps_and_deduplicates_appids() {
        let name_128 = "A".repeat(128);
        let parsed = parse_host_action(
            "collection_sync_local",
            &json!({"name": format!("  {name_128}  "), "appids": [400, 10, 400, 20]}),
        )
        .unwrap();
        assert_eq!(
            parsed,
            HostServiceAction::CollectionSyncLocal(CollectionSyncRequest {
                name: name_128,
                appids: vec![400, 10, 20],
            })
        );

        // Reject > 128 chars, empty, control chars, zero appid, and > 4096 unique appids.
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "A".repeat(129), "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "   ", "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Bad\nName", "appids": [10]})),
            Err(ServiceError::InvalidArgs)
        );
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Zero", "appids": [10, 0]})),
            Err(ServiceError::InvalidArgs)
        );
        let too_many: Vec<u32> = (1..=4097).collect();
        assert_eq!(
            parse_host_action("collection_sync_local", &json!({"name": "Big", "appids": too_many})),
            Err(ServiceError::InvalidArgs)
        );
    }

    #[test]
    fn inline_rfc4648_base64_and_binary_fetch_no_cors_encoding() {
        // RFC 4648 §10 test vectors.
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");

        // Plain UTF-8 JSON/text stays unencoded with body_base64 = false.
        let text_headers = BTreeMap::from([("content-type".into(), "application/json; charset=utf-8".into())]);
        let (body, is_b64) = encode_fetch_body(&text_headers, br#"{"ok":true}"#);
        assert!(!is_b64);
        assert_eq!(body, r#"{"ok":true}"#);

        // Image content-type or arbitrary binary bytes emit RFC 4648 base64 with body_base64 = true.
        let png_headers = BTreeMap::from([("Content-Type".into(), "image/png".into())]);
        let png_magic = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let (b64_body, is_b64_png) = encode_fetch_body(&png_headers, &png_magic);
        assert!(is_b64_png);
        assert_eq!(b64_body, "iVBORw0KGgo=");

        // Invalid UTF-8 even with text/plain falls back to base64 safely.
        let plain_headers = BTreeMap::from([("content-type".into(), "text/plain".into())]);
        let (invalid_utf8, is_b64_raw) = encode_fetch_body(&plain_headers, &[0xff, 0xfe, 0x00]);
        assert!(is_b64_raw);
        assert_eq!(invalid_utf8, "//4A");

        // Inline RFC 4648 decoder round-trip & §10 vectors.
        for (plain, encoded) in [
            (b"".as_slice(), ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(decode_base64(encoded, 64).unwrap(), plain);
        }
        assert_eq!(decode_base64("iVBORw0KGgo=", 64).unwrap(), png_magic);
        assert!(decode_base64("not!base64==", 64).is_err());
        assert!(decode_base64("Zm9v", 2).is_err());
    }

    #[test]
    fn steamgriddb_custom_artwork_validates_magic_bytes_size_and_writes_aurora_local_only() {
        let tmp = tempfile::tempdir().unwrap();
        let png = [0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01];
        let req = parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": format!("data:image/png;base64,{}", encode_base64(&png)),
        }))
        .unwrap();
        assert_eq!(req.appid, 70300);
        assert_eq!(req.slot, "capsule");
        assert_eq!(req.ext, "png");
        let saved = save_custom_artwork_at(tmp.path(), &req).unwrap();
        assert_eq!(saved, tmp.path().join("70300").join("capsule.png"));
        assert_eq!(std::fs::read(&saved).unwrap(), png);

        // Replacing with WEBP removes stale PNG in the same slot.
        let webp = *b"RIFF\x10\x00\x00\x00WEBP";
        let req_webp = parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": encode_base64(&webp),
        }))
        .unwrap();
        let saved_webp = save_custom_artwork_at(tmp.path(), &req_webp).unwrap();
        assert_eq!(saved_webp, tmp.path().join("70300").join("capsule.webp"));
        assert!(!saved.exists());

        // Clear removes the slot cleanly.
        assert!(clear_custom_artwork_at(tmp.path(), 70300, 0).unwrap());
        assert!(!saved_webp.exists());

        // Invalid appid, non-image magic bytes, and unknown asset_type are rejected.
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 0,
            "asset_type": 0,
            "data": encode_base64(&png),
        }))
        .is_err());
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 0,
            "data": encode_base64(b"<html>not an image</html>"),
        }))
        .is_err());
        assert!(parse_set_custom_artwork_args(&json!({
            "appid": 70300,
            "asset_type": 9,
            "data": encode_base64(&png),
        }))
        .is_err());
    }
}
