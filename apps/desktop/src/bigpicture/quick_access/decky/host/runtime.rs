//! The page can request a method on its own plugin, never select a Loader
//! path, an identity or an authorization. Keep its lifetime tied to the tab.
use super::super::{
    bundle::{self, Bundle},
    grants,
    inventory::Plugin,
    local_bridge::{
        self, BridgeCommand, BridgeOutput, BridgeStatus, LoopbackHttpRequest, LoopbackHttpStreams,
        LoopbackStreamEvent, Prepared,
    },
    loader::{
        self,
        standard::{self, Access, Approval, Session},
    },
    native_modal, redaction, renderer, services,
};
use super::{Action, Notice, Review, ReviewKind, shortcuts, t};
use crate::bigpicture::system::process_guard;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};
mod turnip_read_ingress;
#[cfg(test)]
mod turnip_read_opt_in;

use tokio::{
    sync::mpsc,
    time::{sleep_until, timeout},
};
const LSFG_PLUGIN: &str = "LSFG-VK + SGSR";
const ARMADA_PLUGIN: &str = "Armada Control";
const ODIN_LAYER_FILES: [&str; 5] = [
    "VkLayer_LSFGVK_ARM64_frame_generation.json",
    "VkLayer_LSFG_SGSR.json",
    "VkLayer_MAKO_render.json",
    "VkLayer_VELA_npu.json",
    "VkLayer_VELA_npu_20_sr.json",
];

/// Presentation-only warning. This never grants or denies any Loader action;
/// the Loader policy remains authoritative when lane 07 is applied.
fn may_stop_ssh(method: &str) -> bool {
    let m = method.to_ascii_lowercase();
    let mut tokens = m.split('_');
    tokens.clone().any(|t| matches!(t, "ssh" | "sshd"))
        && tokens.any(|t| matches!(t, "stop" | "disable" | "toggle" | "set" | "restart"))
}

fn target_game(game: &GameTarget) -> Option<u32> {
    if let (Some(a), Some(b)) = (game.running_appid, game.viewed_appid)
        && a != b
    {
        return None;
    }
    let id = u32::try_from(game.running_appid.or(game.viewed_appid)?).ok()?;
    (id != 0).then_some(id)
}

/// Wave 50: the host snapshot is only for the confirmed running game that is
/// also the game whose page is open. Library/browsing views (`viewed_appid`
/// alone) and a suspended/launcher-only running id never qualify; unlike
/// `target_game` there is no `or` fallback between the two ids.
fn lsfg_active_game(game: &GameTarget) -> Option<u32> {
    let running = game.running_appid?;
    if Some(running) != game.viewed_appid {
        return None;
    }
    let id = u32::try_from(running).ok()?;
    (id != 0).then_some(id)
}

fn scoped_game(info: &Value) -> Option<u32> {
    target_game(&GameTarget::from_snapshot(info))
}

fn guarded_rpc(method: &str, args: &[Value], info: &Value) -> bool {
    let pid = info["runtime"]["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
    process_guard::is_protected_termination_rpc(method, args, &process_guard::ProcessContext::current(pid)).is_some()
}

fn safe_fps(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite() && (0.0..=9999.0).contains(n))
}

fn lsfg_panel_args(args: &[Value], current: Option<u32>) -> Option<u32> {
    let [id] = args else { return None };
    let id = u32::try_from(id.as_u64()?).ok()?;
    (id == 0 || Some(id) == current).then_some(id)
}

// ---------------------------------------------------------------------------
// Wave 50 — side-effect-free LSFG per-game snapshot.
//
// The installed plugin's `get_panel_state` calls `_ensure_vela`, may persist
// `vela_active_hint`, runs the global schema migration, rescans DLLs and
// returns every other game's override details. The default capability
// therefore never calls it: the host reads the same persisted files (without
// migrating or writing anything) and projects only the current game.
// Hardware calibration, thermal and CPU-boost readouts are not re-implemented
// in this slice and are reported as unavailable rather than guessed.
// ---------------------------------------------------------------------------
const LSFG_SCHEMA_VERSION: u64 = 3;
const LSFG_STATE_FILE_LIMIT: u64 = 256 * 1024;
const LSFG_DEFAULT_PROFILE: &str = r#"{"cpu_boost_enabled":true,"dll_path":"","fg_backend":"lsfg","fg_enabled":true,"flow_scale":0.75,"fp16_enabled":true,"low_latency_pacing":false,"multiplier":2,"odin_batch_4x":false,"odin_model":"r38_h1","odin_paired_4x":false,"panel_height":1080,"panel_width":1920,"passthrough_only":false,"performance_mode":true,"phase_fifo_pacing":false,"pipeline_order":"post_fg","r25_outer_all":false,"r25_phase_horizon":false,"r31_tail_admission":false,"scale_mode":"auto","schema_version":3,"sgsr_edge_dir":true,"sgsr_enabled":true,"sgsr_sharpness":2.0,"smooth_divisor_pacing":false,"steam_tamer_enabled":true,"thermal_target_c":95,"ui_language":"zh","uncapped_present":false,"vela_active_hint":false,"vela_override_sgsr":false}"#;
const LSFG_PROFILE_KEYS: &[&str] = &[
    "r31_tail_admission", "r25_phase_horizon", "fg_backend", "odin_model", "fg_enabled",
    "multiplier", "performance_mode", "fp16_enabled", "passthrough_only", "flow_scale",
    "uncapped_present", "smooth_divisor_pacing", "low_latency_pacing", "phase_fifo_pacing",
    "odin_paired_4x", "odin_batch_4x", "r25_outer_all", "sgsr_enabled", "sgsr_sharpness",
    "sgsr_edge_dir", "scale_mode", "pipeline_order", "vela_override_sgsr",
    "cpu_boost_enabled", "thermal_target_c", "steam_tamer_enabled", "vela_active_hint",
    "panel_width", "panel_height", "schema_version", "ui_language",
];
const LSFG_SECTIONS: [(&str, &[&str]); 3] = [
    ("lsfg", &[
        "r31_tail_admission", "r25_phase_horizon", "fg_backend", "odin_model", "fg_enabled",
        "multiplier", "performance_mode", "fp16_enabled", "passthrough_only", "flow_scale",
        "uncapped_present", "smooth_divisor_pacing", "low_latency_pacing", "phase_fifo_pacing",
        "odin_paired_4x", "odin_batch_4x",
    ]),
    ("sgsr", &[
        "r25_outer_all", "sgsr_enabled", "sgsr_sharpness", "sgsr_edge_dir", "scale_mode",
        "pipeline_order", "vela_override_sgsr",
    ]),
    ("opt", &["cpu_boost_enabled", "thermal_target_c", "steam_tamer_enabled"]),
];

fn lsfg_read_json(path: &std::path::Path) -> Option<Value> {
    // Never follow a symlinked config file. Only the file itself is checked:
    // Aurora's own home may be reached through a platform-level symlink.
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > LSFG_STATE_FILE_LIMIT {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > LSFG_STATE_FILE_LIMIT {
        return None;
    }
    serde_json::from_slice::<Value>(&bytes).ok()
}

fn lsfg_same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// Port of the plugin's `sanitize_profile`, limited to the fields the UI
/// needs. Unknown keys are dropped; type mismatches fall back to the base.
fn lsfg_sanitize(raw: Option<&Value>, base: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    let Some(raw) = raw.and_then(Value::as_object) else { return Value::Object(out); };
    const BOOLS: &[&str] = &[
        "r31_tail_admission", "r25_phase_horizon", "r25_outer_all", "fg_enabled",
        "performance_mode", "fp16_enabled", "passthrough_only", "sgsr_enabled",
        "sgsr_edge_dir", "cpu_boost_enabled", "steam_tamer_enabled", "uncapped_present",
        "smooth_divisor_pacing", "low_latency_pacing", "phase_fifo_pacing",
        "odin_paired_4x", "odin_batch_4x", "vela_override_sgsr", "vela_active_hint",
    ];
    for key in BOOLS {
        if let Some(v) = raw.get(*key).and_then(Value::as_bool) {
            out.insert((*key).into(), Value::Bool(v));
        }
    }
    if let Some(v) = raw.get("multiplier").and_then(Value::as_i64) {
        out.insert("multiplier".into(), json!(v.clamp(2, 4)));
    }
    if let Some(v) = raw.get("flow_scale").and_then(Value::as_f64) {
        out.insert("flow_scale".into(), json!(((v.clamp(0.25, 1.0) * 100.0).round()) / 100.0));
    }
    if let Some(v) = raw.get("sgsr_sharpness").and_then(Value::as_f64) {
        out.insert("sgsr_sharpness".into(), json!(((v.clamp(0.0, 2.0) * 100.0).round()) / 100.0));
    }
    if let Some(v) = raw.get("fg_backend").and_then(Value::as_str)
        && matches!(v, "lsfg" | "odin")
    {
        out.insert("fg_backend".into(), json!(v));
    }
    if let Some(v) = raw.get("odin_model").and_then(Value::as_str)
        && matches!(v, "r1" | "pyramid" | "visibility" | "subpixel" | "joint" | "aperture"
            | "thin_visibility" | "thin_center" | "phase_line_fast" | "phase_line_quality"
            | "phase_line_balanced" | "r20_narrow" | "r22_hinge" | "r38_h1" | "motion_contour")
    {
        out.insert("odin_model".into(), json!(v));
    }
    if let Some(v) = raw.get("scale_mode").and_then(Value::as_str)
        && matches!(v, "auto" | "540p" | "720p" | "810p" | "900p" | "off")
    {
        out.insert("scale_mode".into(), json!(v));
    }
    if let Some(v) = raw.get("pipeline_order").and_then(Value::as_str)
        && matches!(v, "post_fg" | "pre_fg")
    {
        out.insert("pipeline_order".into(), json!(v));
    }
    if let Some(v) = raw.get("ui_language").and_then(Value::as_str)
        && matches!(v, "zh" | "en")
    {
        out.insert("ui_language".into(), json!(v));
    }
    if let Some(v) = raw.get("panel_width").and_then(Value::as_i64) {
        out.insert("panel_width".into(), json!(v.max(640)));
    }
    if let Some(v) = raw.get("panel_height").and_then(Value::as_i64) {
        out.insert("panel_height".into(), json!(v.max(360)));
    }
    if let Some(v) = raw.get("dll_path").and_then(Value::as_str) {
        out.insert("dll_path".into(), json!(v.trim()));
    }
    if let Some(v) = raw.get("thermal_target_c") {
        let target = match v {
            Value::Null => Some(Value::Null),
            Value::Number(n) => n.as_i64().map(|n| json!(n.clamp(90, 125))),
            _ => None,
        };
        if let Some(target) = target {
            out.insert("thermal_target_c".into(), target);
        }
    }
    out.insert("schema_version".into(), json!(LSFG_SCHEMA_VERSION));
    Value::Object(out)
}

/// Port of `get_section_overrides`: explicit `override_*` keys win; otherwise
/// infer by comparing the sanitized per-game profile with the global one.
fn lsfg_section_overrides(raw: &Value, global: &Value) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    if let Some(stored) = raw.as_object()
        && ["lsfg", "sgsr", "opt"]
            .iter()
            .any(|sec| stored.contains_key(&format!("override_{sec}")))
    {
        for (sec, _) in LSFG_SECTIONS {
            let on = stored
                .get(&format!("override_{sec}"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            out.insert(sec.into(), Value::Bool(on));
        }
        return out;
    }
    let san = lsfg_sanitize(Some(raw), global);
    let mut any = false;
    for (sec, keys) in LSFG_SECTIONS {
        let on = keys.iter().any(|key| {
            let a = san.get(*key).unwrap_or(&Value::Null);
            let b = global.get(*key).unwrap_or(&Value::Null);
            !lsfg_same(a, b)
        });
        any |= on;
        out.insert(sec.into(), Value::Bool(on));
    }
    if !any {
        out.insert("lsfg".into(), Value::Bool(true));
    }
    out
}

fn lsfg_effective_for_app(
    raw: &Value, global: &Value, ov: &serde_json::Map<String, Value>,
) -> Value {
    let san = lsfg_sanitize(Some(raw), global);
    let mut merged = global.as_object().cloned().unwrap_or_default();
    for (sec, keys) in LSFG_SECTIONS {
        if ov.get(sec).and_then(Value::as_bool).unwrap_or(false) {
            for key in keys {
                if let Some(v) = san.get(*key) {
                    merged.insert((*key).into(), v.clone());
                }
            }
        }
    }
    if let Some(hint) = raw.get("vela_active_hint").and_then(Value::as_bool) {
        merged.insert("vela_active_hint".into(), Value::Bool(hint));
    }
    Value::Object(merged)
}

fn lsfg_unavailable_panel() -> Value {
    json!({
        "supported": false, "panel_model": "", "connector": "", "resolution": "",
        "live": {"frame_len_120": null, "frame_len_60": null},
        "saved": {"frame_len_120": null, "frame_len_60": null},
        "defaults": {"frame_len_120": null, "frame_len_60": null},
        "last_error": null, "stock_uncalibrated_120": null,
        "is_calibrated": false, "is_saved": false,
        "measured_hz": null, "measured_at": null, "active_attr": null
    })
}

fn lsfg_runtime_status(home: &std::path::Path) -> Value {
    let active = lsfg_read_json(&home.join(".local/share/lsfg-vk-sgsr/active.json"));
    let active_version = active
        .as_ref()
        .and_then(|a| a.get("active_version"))
        .and_then(Value::as_str)
        .filter(|s| s.len() <= 64)
        .unwrap_or("")
        .to_owned();
    let layer_so = active
        .as_ref()
        .and_then(|a| a.get("layer_so"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .filter(|s| std::path::Path::new(s).is_file());
    let manifest_ok = home
        .join(".local/share/vulkan/implicit_layer.d/VkLayer_LSFG_SGSR.json")
        .is_file();
    json!({
        "ready": layer_so.is_some() && manifest_ok,
        "active_version": active_version,
        "manifest_registered": manifest_ok,
    })
}

fn lsfg_dll_state(profile: &Value) -> Value {
    let raw = profile.get("dll_path").and_then(Value::as_str).unwrap_or("");
    let path = std::path::Path::new(raw);
    let found = !raw.is_empty() && path.is_file();
    let filename = if found {
        path.file_name().and_then(|n| n.to_str()).unwrap_or("lsfg-vk.dll")
    } else {
        "lsfg-vk.dll"
    };
    let filename: String = filename.chars().filter(|c| !c.is_control()).take(128).collect();
    json!({"found": found, "filename": filename})
}

/// Read-only port of `vela_detector.detect_vela_for_app` (display only; this
/// never authorizes a Vela helper or a write).
fn lsfg_vela_state(home: &std::path::Path, appid: u32) -> Value {
    let plugins = home.join("homebrew/plugins");
    let settings = home.join("homebrew/settings");
    let mut installed = false;
    let mut version: Option<String> = None;
    for name in ["Vela", "upscale", "Upscale"] {
        let pkg = lsfg_read_json(&plugins.join(name).join("package.json"));
        let plg = lsfg_read_json(&plugins.join(name).join("plugin.json"));
        if let (Some(pkg), Some(plg)) = (pkg, plg) {
            let plg_name = plg.get("name").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            if matches!(plg_name.as_str(), "vela" | "upscale") {
                installed = true;
                version = pkg.get("version").and_then(Value::as_str).map(|s| s.chars().take(32).collect());
                break;
            }
        }
    }
    if !installed
        && (["Vela", "upscale", "Upscale"].iter().any(|n| settings.join(n).is_dir())
            || home.join(".local/share/vela/bin/vela-launch").is_file())
    {
        installed = true;
    }
    let mut active = false;
    let mut mode: Option<&'static str> = None;
    let mut model: Option<String> = None;
    let aid = appid.to_string();
    for name in ["Vela", "upscale", "Upscale"] {
        let sdir = settings.join(name);
        if !sdir.is_dir() {
            continue;
        }
        if let Some(kit) = lsfg_read_json(&sdir.join("kits").join(&aid).join("launch.json")) {
            if kit.get("on").and_then(Value::as_bool) == Some(true) {
                active = true;
                mode = Some("ingame_kit");
                break;
            }
            return json!({
                "vela_installed": installed, "active_for_game": false, "mode": null,
                "model": null, "vela_version": version,
            });
        }
        if let Some(ag) = lsfg_read_json(&sdir.join("anygame").join(format!("{aid}.json")))
            && ag.get("on").and_then(Value::as_bool) == Some(true)
        {
            active = true;
            mode = Some("anygame_layer");
            model = ag.get("opts").and_then(Value::as_object)
                .and_then(|o| o.get("filter")).and_then(Value::as_str)
                .map(|s| s.chars().take(64).collect());
            break;
        }
        if let Some(up) = lsfg_read_json(&sdir.join("upscale.json"))
            && up.get("sgsr3").and_then(Value::as_array)
                .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(aid.as_str())))
        {
            active = true;
            mode = Some("sgsr3_list");
            break;
        }
    }
    if active && model.is_none() {
        if let Some(live) = lsfg_read_json(&settings.join("Vela").join("live").join(format!("{aid}.json")))
            && let Some(m) = live.get("model").and_then(Value::as_str)
        {
            model = Some(m.chars().take(64).collect());
        }
    }
    json!({
        "vela_installed": installed, "active_for_game": active, "mode": mode,
        "model": model, "vela_version": version,
    })
}

const LSFG_HOST_STATUS_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(4);

#[cfg(any(test, target_os = "linux"))]
fn lsfg_host_status_is_current(
    since: std::time::SystemTime,
    stamp: std::time::SystemTime,
    now: std::time::SystemTime,
) -> bool {
    // The host's current view has an observation boundary, not a trusted
    // native launch revision. Refuse the coarse second crossing that boundary.
    stamp.duration_since(std::time::UNIX_EPOCH).ok()
        .zip(since.duration_since(std::time::UNIX_EPOCH).ok())
        .is_some_and(|(stamp, since)| stamp.as_secs() > since.as_secs())
        && now.duration_since(stamp).is_ok_and(|age| age <= LSFG_HOST_STATUS_MAX_AGE)
}

#[cfg(any(test, target_os = "linux"))]
fn lsfg_host_telemetry_from_receipt(
    appid: u32, since: std::time::SystemTime, stamp: std::time::SystemTime,
    now: std::time::SystemTime, raw: &[u8],
) -> Option<Value> {
    if appid == 0 || !lsfg_host_status_is_current(since, stamp, now) { return None; }
    let mut value: Value = serde_json::from_slice(raw).ok()?;
    let object = value.as_object_mut()?;
    if object.get("app_id").and_then(Value::as_str) != Some(appid.to_string().as_str()) {
        return None;
    }
    if object.get("launch_revision").is_some_and(|revision|
        revision.as_u64().is_none_or(|revision| revision == 0))
    {
        return None;
    }
    // A configured multiplier belongs to profile state, not a measured rate
    // in a host snapshot with no two-receipt generation evidence.
    object.remove("multiplier");
    let fg = object.get("fg_active").and_then(Value::as_bool) == Some(true);
    if !fg {
        object.remove("output_fps");
    }
    // The native LayerReport keeps measured output FPS for an active layer,
    // but not a retained generation counter in bypass. Legacy reports omit
    // the passthrough flag; a present malformed flag cannot prove generation.
    let generating = fg && matches!(object.get("passthrough_active").map(Value::as_bool),
        None | Some(Some(false)));
    if !generating || object.get("actual_gen_frames").and_then(Value::as_u64).is_none() {
        object.remove("actual_gen_frames");
    }
    for key in ["native_fps", "output_fps"] {
        let rate = object.get(key).and_then(Value::as_f64)
            .and_then(crate::bigpicture::quick_access::framegen_status::measured_layer_mfps);
        match rate {
            Some(mfps) => { object.insert(key.into(), json!(f64::from(mfps) / 1000.0)); }
            None => { object.remove(key); }
        }
    }
    Some(value)
}

fn lsfg_live_telemetry(appid: u32, since_ms: u64) -> Option<Value> {
    #[cfg(target_os = "linux")]
    {
        if since_ms == 0 { return None; }
        let since = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(since_ms))?;
        let (stamp, raw) = crate::bigpicture::quick_access::framegen_status::read_layer_status_bytes(
            appid, since, LSFG_HOST_STATUS_MAX_AGE,
        )?;
        lsfg_host_telemetry_from_receipt(appid, since, stamp, std::time::SystemTime::now(), &raw)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (appid, since_ms);
        None
    }
}

fn lsfg_system_snapshot() -> Value {
    let mut kb: BTreeMap<String, f64> = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(key) = parts.next() else { continue };
            let Some(value) = parts.next().and_then(|v| v.parse::<f64>().ok()) else { continue };
            kb.insert(key.trim_end_matches(':').to_owned(), value);
        }
    }
    let round1 = |v: f64| (v * 10.0).round() / 10.0;
    let total_mb = round1(kb.get("MemTotal").copied().unwrap_or(0.0) / 1024.0);
    let avail_mb = round1(kb.get("MemAvailable").or_else(|| kb.get("MemFree")).copied().unwrap_or(0.0) / 1024.0);
    let used_mb = round1((total_mb - avail_mb).max(0.0));
    let cached_mb = round1((kb.get("Cached").copied().unwrap_or(0.0) + kb.get("SReclaimable").copied().unwrap_or(0.0)) / 1024.0);
    let used_pct = if total_mb > 0.0 { round1(used_mb / total_mb * 100.0) } else { 0.0 };
    json!({
        "memory": {
            "total_mb": total_mb, "avail_mb": avail_mb, "used_mb": used_mb,
            "used_pct": used_pct, "cached_mb": cached_mb
        },
        "tamed_thread_count": 0,
        "last_cleanup": null
    })
}

fn lsfg_project_profile(raw: &Value) -> Option<Value> {
    let map = raw.as_object()?;
    let mut out = serde_json::Map::new();
    for key in LSFG_PROFILE_KEYS {
        let Some(value) = map.get(*key) else { continue };
        let ok = match value {
            Value::Bool(_) | Value::Null => true,
            Value::Number(n) => n.as_f64().is_some_and(|f| f.is_finite() && f.abs() <= 1e12),
            Value::String(s) => match *key {
                "fg_backend" | "odin_model" | "scale_mode" | "pipeline_order" => {
                    lsfg_token(s)
                }
                "ui_language" => s == "zh" || s == "en",
                _ => false,
            },
            _ => false,
        };
        if ok {
            out.insert((*key).into(), value.clone());
        }
    }
    Some(Value::Object(out))
}

fn lsfg_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

// The layer's status-<appid>.json is an external file. Only the fields the
// plugin's UI actually consumes are projected, each with its own type/range
// check; unknown keys (names, paths, free text) are dropped.
const LSFG_TELEMETRY_NUMBERS: &[&str] = &[
    "native_fps", "output_fps", "multiplier", "sgsr_sharpness", "native_frametime_ms",
    "output_frametime_ms", "output_frametime_p95_ms", "present_latency_ms",
    "output_height", "output_width", "post_fg_height", "post_fg_width",
    "render_height", "render_width", "r31_tail_admissions", "r31_tail_requested",
];
const LSFG_TELEMETRY_BOOLS: &[&str] = &[
    "fg_active", "sgsr_active", "low_latency_pacing_active", "lsfg_fp16_active",
    "panel_divisor_pacing_active", "passthrough_active", "phase_fifo_active",
    "sgsr_fp16_active", "vela_detected", "vela_yielded_sgsr",
];
const LSFG_TELEMETRY_STRINGS: &[&str] = &[
    "fg_backend", "skip_reason", "odin_model", "odin_paired_4x_reason",
    "odin_batch_4x_reason", "r20_fusion_route", "r22_fusion_route",
];

fn lsfg_project_telemetry(raw: Option<&Value>, appid: u32) -> Value {
    let Some(obj) = raw.and_then(Value::as_object) else { return Value::Null };
    // `app_id` is the identity gate: it must name the current game exactly as
    // a number or a decimal string. A missing/mismatched id is never shown.
    let matches = match obj.get("app_id") {
        Some(Value::String(s)) => s == &appid.to_string(),
        Some(Value::Number(n)) => n.as_u64() == Some(u64::from(appid)),
        _ => false,
    };
    if !matches { return Value::Null; }
    let mut out = serde_json::Map::new();
    out.insert("app_id".into(), json!(appid));
    for key in LSFG_TELEMETRY_NUMBERS {
        let Some(value) = obj.get(*key) else { continue };
        if let Some(n) = value.as_i64() {
            if n.abs() <= 1_000_000_000_000 { out.insert((*key).into(), json!(n)); }
        } else if let Some(n) = value.as_f64()
            && n.is_finite() && n.abs() <= 1e12
        {
            out.insert((*key).into(), json!(n));
        }
    }
    for key in LSFG_TELEMETRY_BOOLS {
        if let Some(value) = obj.get(*key).and_then(Value::as_bool) {
            out.insert((*key).into(), Value::Bool(value));
        }
    }
    for key in LSFG_TELEMETRY_STRINGS {
        if let Some(value) = obj.get(*key).and_then(Value::as_str)
            && lsfg_token(value)
        {
            out.insert((*key).into(), json!(value));
        }
    }
    Value::Object(out)
}

fn lsfg_project_cpu_boost(raw: Option<&Value>) -> Value {
    let map = raw.and_then(Value::as_object);
    let threads: Vec<Value> = map
        .and_then(|m| m.get("boosted_threads"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(64)
                .filter_map(|t| {
                    let t = t.as_object()?;
                    Some(json!({
                        "comm": t.get("comm").and_then(Value::as_str).unwrap_or("").chars().take(64).collect::<String>(),
                        "tid": t.get("tid").and_then(Value::as_u64)?,
                        "cpu": t.get("cpu").and_then(Value::as_u64)?
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "supported": map.and_then(|m| m.get("supported")).and_then(Value::as_bool).unwrap_or(false),
        "active": map.and_then(|m| m.get("active")).and_then(Value::as_bool).unwrap_or(false),
        "boosted_threads": threads
    })
}

fn lsfg_project_scalars(raw: Option<&Value>, keys: &[&str]) -> serde_json::Map<String, Value> {
    let map = raw.and_then(Value::as_object);
    let mut out = serde_json::Map::new();
    for key in keys {
        let value = match map.and_then(|m| m.get(*key)) {
            Some(Value::Bool(b)) => Value::Bool(*b),
            Some(Value::Number(n)) => Value::Number(n.clone()),
            Some(Value::String(s)) if s.len() <= 128 && !s.contains('\0') => Value::String(s.clone()),
            _ => Value::Null,
        };
        out.insert((*key).into(), value);
    }
    out
}

fn lsfg_project_thermal(raw: Option<&Value>) -> Value {
    let mut out = lsfg_project_scalars(raw, &[
        "pkg_temp_c", "hotspot_temp_c", "prime_cur_mhz", "prime_max_mhz", "throttle_step",
        "throttle_max", "trip0_c", "target_c", "last_error",
    ]);
    out.insert("supported".into(), json!(raw.and_then(|v| v.get("supported")).and_then(Value::as_bool).unwrap_or(false)));
    Value::Object(out)
}

fn lsfg_project_system_opt(raw: Option<&Value>) -> Value {
    let map = raw.and_then(Value::as_object);
    let mem = map.and_then(|m| m.get("memory")).and_then(Value::as_object);
    let mut memory = serde_json::Map::new();
    for key in ["total_mb", "avail_mb", "used_mb", "used_pct", "cached_mb"] {
        let value = match mem.and_then(|m| m.get(key)) {
            Some(Value::Number(n)) => Value::Number(n.clone()),
            _ => Value::Null,
        };
        memory.insert(key.into(), value);
    }
    json!({
        "memory": memory,
        "tamed_thread_count": map.and_then(|m| m.get("tamed_thread_count")).and_then(Value::as_u64).unwrap_or(0),
        "last_cleanup": null
    })
}

fn lsfg_project_panel(raw: Option<&Value>) -> Value {
    let mut out = lsfg_unavailable_panel();
    let Some(map) = raw.and_then(Value::as_object) else { return out };
    if let Some(obj) = out.as_object_mut() {
        for key in ["panel_model", "connector", "resolution", "last_error"] {
            if let Some(Value::String(s)) = map.get(key)
                && s.len() <= 128
            {
                obj.insert(key.into(), json!(s));
            }
        }
        for key in ["stock_uncalibrated_120", "measured_hz", "measured_at"] {
            if let Some(Value::Number(n)) = map.get(key) {
                obj.insert(key.into(), Value::Number(n.clone()));
            }
        }
        for key in ["supported", "is_calibrated", "is_saved"] {
            if let Some(Value::Bool(b)) = map.get(key) {
                obj.insert(key.into(), Value::Bool(*b));
            }
        }
        if let Some(active) = map.get("active_attr").and_then(Value::as_str)
            && matches!(active, "frame_len_120" | "frame_len_60")
        {
            obj.insert("active_attr".into(), json!(active));
        }
        for group in ["live", "saved", "defaults"] {
            if let Some(Value::Object(g)) = map.get(group) {
                let mut picked = serde_json::Map::new();
                for attr in ["frame_len_120", "frame_len_60"] {
                    let value = match g.get(attr) {
                        Some(Value::Number(n)) => Value::Number(n.clone()),
                        _ => Value::Null,
                    };
                    picked.insert(attr.into(), value);
                }
                obj.insert(group.into(), Value::Object(picked));
            }
        }
    }
    out
}

/// Project a real plugin `get_panel_state` reply (from a native-confirmed
/// setter or a strict-mode confirmation) down to the same current-game-only
/// shape as the host snapshot. Returns `None` instead of exposing an
/// unexpected reply.
fn project_lsfg_state(raw: &Value, appid: u32) -> Option<Value> {
    if appid == 0 { return None; }
    let raw = raw.as_object()?;
    if raw.get("app_id").and_then(Value::as_u64) != Some(u64::from(appid)) {
        return None;
    }
    let profile = lsfg_project_profile(raw.get("profile")?)?;
    let global_profile = lsfg_project_profile(raw.get("global_profile")?)?;
    let ov = raw.get("section_overrides")?.as_object()?;
    let section_overrides = json!({
        "lsfg": ov.get("lsfg").and_then(Value::as_bool).unwrap_or(false),
        "sgsr": ov.get("sgsr").and_then(Value::as_bool).unwrap_or(false),
        "opt": ov.get("opt").and_then(Value::as_bool).unwrap_or(false),
    });
    let rt = raw.get("runtime").and_then(Value::as_object);
    let runtime = json!({
        "ready": rt.and_then(|m| m.get("ready")).and_then(Value::as_bool).unwrap_or(false),
        "active_version": rt.and_then(|m| m.get("active_version")).and_then(Value::as_str)
            .filter(|s| s.len() <= 64).unwrap_or(""),
        "manifest_registered": rt.and_then(|m| m.get("manifest_registered")).and_then(Value::as_bool).unwrap_or(false),
    });
    let dll_raw = raw.get("dll").and_then(Value::as_object);
    let dll = json!({
        "found": dll_raw.and_then(|m| m.get("found")).and_then(Value::as_bool).unwrap_or(false),
        "filename": dll_raw.and_then(|m| m.get("filename")).and_then(Value::as_str)
            .filter(|s| s.len() <= 128 && !s.contains('\0')).unwrap_or("lsfg-vk.dll"),
    });
    let vela_raw = raw.get("vela").and_then(Value::as_object);
    let vela = json!({
        "vela_installed": vela_raw.and_then(|m| m.get("vela_installed")).and_then(Value::as_bool).unwrap_or(false),
        "active_for_game": vela_raw.and_then(|m| m.get("active_for_game")).and_then(Value::as_bool).unwrap_or(false),
        "model": vela_raw.and_then(|m| m.get("model")).and_then(Value::as_str).filter(|s| s.len() <= 64).map(Value::from).unwrap_or(Value::Null),
        "vela_version": vela_raw.and_then(|m| m.get("vela_version")).and_then(Value::as_str).filter(|s| s.len() <= 32).map(Value::from).unwrap_or(Value::Null),
        "mode": vela_raw.and_then(|m| m.get("mode")).and_then(Value::as_str).filter(|s| s.len() <= 32).map(Value::from).unwrap_or(Value::Null),
    });
    let details: Vec<Value> = raw.get("override_details").and_then(Value::as_array).map(|arr| {
        arr.iter().filter_map(|item| {
            let item = item.as_object()?;
            if item.get("app_id").and_then(Value::as_u64) != Some(u64::from(appid)) { return None; }
            Some(json!({
                "app_id": appid,
                "name": "",
                "override_lsfg": item.get("override_lsfg").and_then(Value::as_bool).unwrap_or(false),
                "override_sgsr": item.get("override_sgsr").and_then(Value::as_bool).unwrap_or(false),
                "override_opt": item.get("override_opt").and_then(Value::as_bool).unwrap_or(false),
                "profile": lsfg_project_profile(item.get("profile")?)?,
            }))
        }).collect()
    }).unwrap_or_default();
    let overrides: Vec<Value> = raw.get("overrides").and_then(Value::as_array)
        .map(|a| a.iter().filter(|v| v.as_str() == Some(appid.to_string().as_str())).cloned().collect())
        .unwrap_or_default();
    Some(json!({
        "app_id": appid,
        "app_name": "",
        "running_app_id": appid,
        "has_app_override": raw.get("has_app_override").and_then(Value::as_bool).unwrap_or(false),
        "section_overrides": section_overrides,
        "ui_language": raw.get("ui_language").and_then(Value::as_str).filter(|s| matches!(*s, "zh" | "en")).unwrap_or("zh"),
        "runtime": runtime,
        "dll": dll,
        "vela": vela,
        "vela_enhancer": json!({}),
        "profile": profile,
        "global_profile": global_profile,
        "telemetry": lsfg_project_telemetry(raw.get("telemetry"), appid),
        "cpu_boost": lsfg_project_cpu_boost(raw.get("cpu_boost")),
        "thermal": lsfg_project_thermal(raw.get("thermal")),
        "system_opt": lsfg_project_system_opt(raw.get("system_opt")),
        "overrides": overrides,
        "override_details": details,
        "panel": lsfg_project_panel(raw.get("panel")),
        "panel_frame_len_120": raw.get("panel_frame_len_120").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null),
    }))
}

/// Host-built snapshot for `get_panel_state([current_game])`. Pure file reads:
/// no migration, no writes, no DLL scan, no Vela helper and no other game's
/// profile. Returns `None` on any unexpected schema so the caller falls back
/// to the existing native confirmation path instead of guessing.
fn lsfg_snapshot_at(
    home: &std::path::Path, appid: u32, read_telemetry: impl FnOnce() -> Option<Value>,
) -> Option<Value> {
    if appid == 0 { return None; }
    let config = home.join(".config/lsfg-vk-sgsr");
    if config.symlink_metadata().is_ok_and(|m| !m.is_dir()) { return None; }
    let defaults: Value = serde_json::from_str(LSFG_DEFAULT_PROFILE).ok()?;
    let global_raw = lsfg_read_json(&config.join("global.json"))?;
    if global_raw.as_object()?.get("schema_version").and_then(Value::as_u64)? < LSFG_SCHEMA_VERSION {
        // The plugin's own read would migrate this file. Never do that here.
        return None;
    }
    let global = lsfg_sanitize(Some(&global_raw), &defaults);
    let profiles = config.join("profiles");
    if profiles.symlink_metadata().is_ok_and(|m| !m.is_dir()) { return None; }
    let profile_raw = lsfg_read_json(&profiles.join(format!("{appid}.json")));
    let (section_overrides, effective) = match profile_raw.as_ref() {
        Some(raw) => {
            let ov = lsfg_section_overrides(raw, &global);
            let eff = lsfg_effective_for_app(raw, &global, &ov);
            (ov, eff)
        }
        None => {
            let mut ov = serde_json::Map::new();
            for (sec, _) in LSFG_SECTIONS {
                ov.insert(sec.into(), Value::Bool(false));
            }
            (ov, global.clone())
        }
    };
    let has_override = section_overrides.values().any(|v| v.as_bool() == Some(true));
    let profile = lsfg_project_profile(&effective)?;
    let global_profile = lsfg_project_profile(&global)?;
    let override_details = if has_override {
        vec![json!({
            "app_id": appid,
            "name": "",
            "override_lsfg": section_overrides.get("lsfg").and_then(Value::as_bool).unwrap_or(false),
            "override_sgsr": section_overrides.get("sgsr").and_then(Value::as_bool).unwrap_or(false),
            "override_opt": section_overrides.get("opt").and_then(Value::as_bool).unwrap_or(false),
            "profile": profile,
        })]
    } else {
        Vec::new()
    };
    let overrides = if has_override { vec![json!(appid.to_string())] } else { Vec::new() };
    let telemetry = read_telemetry();
    Some(json!({
        "app_id": appid,
        "app_name": "",
        "running_app_id": appid,
        "has_app_override": has_override,
        "section_overrides": Value::Object(section_overrides),
        "ui_language": global.get("ui_language").cloned().unwrap_or(json!("zh")),
        "runtime": lsfg_runtime_status(home),
        "dll": lsfg_dll_state(&effective),
        "vela": lsfg_vela_state(home, appid),
        "vela_enhancer": json!({}),
        "profile": profile,
        "global_profile": global_profile,
        "telemetry": lsfg_project_telemetry(telemetry.as_ref(), appid),
        "cpu_boost": json!({"supported": false, "active": false, "boosted_threads": []}),
        "thermal": lsfg_project_thermal(None),
        "system_opt": lsfg_system_snapshot(),
        "overrides": overrides,
        "override_details": override_details,
        "panel": lsfg_unavailable_panel(),
        "panel_frame_len_120": null,
    }))
}

fn lsfg_snapshot(appid: u32, since_ms: u64) -> Option<Value> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)?;
    lsfg_snapshot_at(&home, appid, || lsfg_live_telemetry(appid, since_ms))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnipIntent { Read, Auto, Sysmem, Gmem }

impl TurnipIntent {
    fn label(self) -> &'static str {
        match self { Self::Read => "read", Self::Auto => "auto", Self::Sysmem => "sysmem", Self::Gmem => "gmem" }
    }
}

// Empty read operations have no app id in their payload: bind reads as well as
// writes to the game on the native sheet, independently of the context fence.
fn confirmed_turnip(req: &Request, approval: &Approval, source: &str, current: Option<u32>) -> Option<(u32, TurnipIntent)> {
    let RequestTarget::CrossPlugin { target_plugin, legacy, turnip_game: Some(appid) } = &req.target else { return None };
    if req.method != "patch_tweaks" || !matches!(approval, Approval::Confirmed(_)) || current != Some(*appid) {
        return None;
    }
    Some((*appid, turnip_intent(source, target_plugin, *legacy, current, &req.args)?))
}

/// Only the pinned host identity and *current* game may enter this adapter.
/// The positional protocol is patch_tweaks([op]); all other knobs are rejected.
fn turnip_intent(source: &str, target: &str, legacy: bool, game: Option<u32>, args: &[Value]) -> Option<TurnipIntent> {
    if source != LSFG_PLUGIN || target != ARMADA_PLUGIN || legacy { return None; }
    let appid = game.filter(|id| *id != 0)?;
    let [Value::Array(ops)] = args else { return None };
    if ops.is_empty() { return Some(TurnipIntent::Read); }
    let [Value::Object(op)] = ops.as_slice() else { return None };
    if op.len() != 2 || op.get("path")? != &json!(["games", appid.to_string(), "env", "TU_DEBUG"]) {
        return None;
    }
    if op.get("remove") == Some(&Value::Bool(true)) { return Some(TurnipIntent::Auto); }
    let raw = op.get("value")?.as_str()?;
    if raw.len() > 96 || !raw.is_ascii() || raw.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let mut chosen = None;
    let mut noubwc = false;
    for flag in raw.split([',', ' ']).filter(|v| !v.is_empty()) {
        if flag.eq_ignore_ascii_case("noubwc") {
            if noubwc { return None; }
            noubwc = true;
            continue;
        }
        let next = match flag {
            "sysmem" => TurnipIntent::Sysmem,
            "gmem" => TurnipIntent::Gmem,
            "auto" => TurnipIntent::Auto,
            _ => return None,
        };
        if chosen.replace(next).is_some() { return None; }
    }
    if !raw.is_empty() && chosen.is_none() && !noubwc { return None; }
    Some(chosen.unwrap_or(TurnipIntent::Auto))
}

// A successful Loader exchange may still contain a backend failure, or a full
// Armada configuration. Check the acknowledged leaf and project only selector data.
fn turnip_write_ack(appid: u32, expected: Option<&Value>, ack: &Value) -> Option<Value> {
    let object = ack.as_object()?;
    if ["success", "ok"].iter().any(|k| object.get(*k).is_some_and(|v| v != &Value::Bool(true)))
        || object.get("error").is_some_and(|e| !e.is_null()) {
        return None;
    }
    let tweaks = object.get("tweaks")?.as_object()?;
    let games = tweaks.get("games")?.as_object()?;
    let game = games.get(&appid.to_string()).unwrap_or(&Value::Null);
    if !game.is_null() && !game.is_object() { return None; }
    let own = match game.get("env") {
        Some(env) => env.as_object()?.get("TU_DEBUG"),
        None => None,
    };
    if own != expected { return None; }
    let global = match tweaks.get("global") {
        Some(g) => match g.as_object()?.get("env") {
            Some(e) => e.as_object()?.get("TU_DEBUG"),
            None => None,
        },
        None => None,
    };
    armada_selector(appid, global, game)
}

fn clock_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .ok().and_then(|d| u64::try_from(d.as_millis()).ok()).unwrap_or(0)
}

/// Loader status events are asynchronous and do not carry the host's generation.
/// Require a matching game and fresh capture; publish only known manifest names
/// and complete measured rate pairs, never old Vela control/state payloads.
fn filter_lsfg_report(name: &str, args: &mut Vec<Value>, game: Option<u32>, since: u64, now_ms: u64) -> bool {
    let lower = name.to_ascii_lowercase();
    let rate_report = ["framegen", "fps", "telemetry"].iter().any(|s| lower.contains(*s));
    let label = rate_report || lower.contains("layer");
    let fields = args.first().and_then(Value::as_object).is_some_and(|m|
        ["layers","layer","native_fps","output_fps","reported_layers"].iter().any(|k| m.contains_key(*k)));
    if !label && !fields { return true; }
    let (Some(game), [sample]) = (game, args.as_slice()) else { return false };
    let Some(ts) = sample["sampled_at_ms"].as_u64() else { return false };
    if ts < since || sample["appid"].as_u64() != Some(u64::from(game))
        || !now_ms.checked_sub(ts).is_some_and(|ms| ms <= 3_000)
    { return false; }
    let mut reported = BTreeSet::new();
    for key in ["layers", "reported_layers", "layer"] {
        let mut record = |value: &Value| {
            if let Some(name) = value.as_str() && ODIN_LAYER_FILES.contains(&name) { reported.insert(name.to_owned()); }
        };
        match &sample[key] {
            Value::Array(v) if v.len() <= 32 => { for item in v { record(item); } }
            v @ Value::String(_) => record(v),
            Value::Null => {}
            _ => return false,
        }
    }
    let mut report = json!({"appid": game, "sampled_at_ms": ts, "reported_layers": reported});
    match (safe_fps(&sample["native_fps"]), safe_fps(&sample["output_fps"])) {
        (Some(native), Some(output)) => {
            report["native_fps"] = json!(native);
            report["output_fps"] = json!(output);
        }
        _ if rate_report || sample.get("native_fps").is_some() || sample.get("output_fps").is_some() => {
            return false;
        }
        _ => {} // A layer-only report carries no FPS keys.
    }
    *args = vec![report];
    true
}

// Reject a visibly changing input rather than returning a partial observation.
// This is not provenance of either Armada incarnation or the combined revision.
fn same_armada_selector_file(expected: &std::fs::Metadata, seen: &std::fs::Metadata) -> bool {
    if !seen.is_file() || expected.len() != seen.len() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (expected.dev(), expected.ino(), expected.mtime(), expected.mtime_nsec(),
            expected.ctime(), expected.ctime_nsec())
            == (seen.dev(), seen.ino(), seen.mtime(), seen.mtime_nsec(),
                seen.ctime(), seen.ctime_nsec())
    }
    #[cfg(not(unix))]
    {
        matches!((expected.modified(), seen.modified()), (Ok(a), Ok(b)) if a == b)
    }
}

/// Read only known regular local Armada files. Preserve the overlay semantics:
/// global.env is replaced if present and a later games object replaces the map.
/// The JS side gets a *single selector*, never the complete Armada settings.
fn read_armada_selector(appid: u32) -> Option<Value> {
    use std::io::Read;
    use std::path::Path;
    const LIMIT: u64 = 512 * 1024;
    let mut found = false;
    let mut global: Option<Value> = None;
    let mut game = Value::Null;
    for file in ["/usr/share/armada/game-tweaks.json", "/etc/armada/game-tweaks.json"] {
        let path = Path::new(file);
        // Reject symlinked configuration directories as well as symlinked files.
        if path.ancestors().skip(1).any(|dir| dir.symlink_metadata().is_ok_and(|m| !m.is_dir())) {
            return None;
        }
        let meta = match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= LIMIT => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return None,
        };
        let f = std::fs::File::open(path).ok()?;
        if !same_armada_selector_file(&meta, &f.metadata().ok()?) {
            return None;
        }
        let mut buf = Vec::new();
        (&f).take(LIMIT + 1).read_to_end(&mut buf).ok()?;
        if buf.len() as u64 != meta.len()
            || !same_armada_selector_file(&meta, &f.metadata().ok()?)
            || !same_armada_selector_file(&meta, &path.symlink_metadata().ok()?)
        {
            return None;
        }
        let json: Value = serde_json::from_slice(&buf).ok()?;
        let map = json.as_object()?;
        found = true;
        if let Some(g) = map.get("global") {
            if let Some(env) = g.as_object()?.get("env") { global = env.as_object()?.get("TU_DEBUG").cloned(); }
        }
        if let Some(games) = map.get("games") {
            game = games.as_object()?.get(&appid.to_string()).cloned().unwrap_or(Value::Null);
        }
    }
    if !found { return None; }
    armada_selector(appid, global.as_ref(), &game)
}

// Never expose the complete patch_tweaks reply/configuration to the caller.
fn armada_selector(appid: u32, global: Option<&Value>, game: &Value) -> Option<Value> {
    let game = if game.is_null() { None } else { Some(game.as_object()?) };
    let disabled = match game.and_then(|m| m.get("enabled")) {
        Some(Value::Bool(enabled)) => !enabled, None => false, _ => return None,
    };
    let own = match game.and_then(|m| m.get("env")) {
        Some(v) => v.as_object()?.get("TU_DEBUG"), None => None,
    };
    fn project(raw: Option<&Value>) -> Option<Value> {
        let mut env = serde_json::Map::new();
        let value = match raw {
            None => return Some(Value::Object(env)),
            Some(Value::Null) => Value::Null,
            Some(Value::String(s)) if s.len() <= 8192 && !s.contains('\0') => {
                let mut sysmem = false;
                let mut gmem = false;
                for flag in s.split(|c: char| c == ',' || c.is_whitespace()) {
                    match flag { "sysmem" => sysmem = true, "gmem" => gmem = true, _ => {} }
                }
                let mode = match (sysmem, gmem) {
                    (true, false) => "sysmem", (false, true) => "gmem",
                    (false, false) => "", (true, true) => return None,
                };
                json!(mode)
            }
            _ => return None,
        };
        env.insert("TU_DEBUG".to_owned(), value);
        Some(Value::Object(env))
    }
    let mut games = serde_json::Map::new();
    if game.is_some() {
        games.insert(appid.to_string(), json!({"enabled":!disabled, "env":project(own)?}));
    }
    Some(json!({"read_only":true, "selector_only":true, "tweaks":{"global":{"env":project(global)?},"games":games}}))
}

const REVIEW: Duration = Duration::from_secs(30);
const PENDING: usize = 16;
const DENIED_LIMIT: usize = 64;
// Each additional question needs time on the one trusted input surface.
// Bound the whole queue even under constant arrivals (REVIEW <= REVIEW_MAX < ENTRY_MAX).
// The JS watchdog leaves another 18 seconds to dispatch, run a 10 second Loader operation and reply.
const REVIEW_STEP: Duration = Duration::from_secs(5);
const REVIEW_MAX: Duration = Duration::from_secs(92);
const ENTRY_MAX: Duration = Duration::from_secs(110);
const MAX_ID: u64 = (1 << 53) - 1;
const FAULT_BACKOFF_BASE: Duration = Duration::from_millis(500);
const FAULT_BACKOFF_MAX: Duration = Duration::from_secs(30);
const FAULT_BACKOFF_MAX_SHIFT: u32 = 6;
const MAX_TRACKED_PLUGINS: usize = 256;

pub(super) type ServiceDispatchFuture = Pin<Box<dyn Future<Output = Result<Value, &'static str>> + Send>>;
pub(super) type ServiceDispatchFn = Arc<dyn Fn(&str, &Value) -> Option<ServiceDispatchFuture> + Send + Sync>;
pub(super) type FaultReportFn = Arc<dyn Fn(&str, bool) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct RuntimeHooks {
    /// Native presentation only; a standalone renderer fixture needs no skin service.
    pub live_theme_css: Option<fn(&egui::Context) -> String>,
    pub consent: grants::ConsentMode,
    pub service_dispatch: Option<ServiceDispatchFn>,
    pub on_fault: Option<FaultReportFn>,
}

const MAX_STORAGE_BYTES: usize = 256 * 1024;
const MAX_STORAGE_KEYS: usize = 512;
const MAX_STORAGE_KEY_LEN: usize = 512;
static STORAGE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static STORAGE_IO_LOCK: Mutex<()> = Mutex::new(());
static NEXT_VIEW_TOKEN: AtomicU64 = AtomicU64::new(1);

const MAX_LOOPBACK_HTTP_HEADERS: usize = 32;
const MAX_LOOPBACK_HTTP_HEADER_BYTES: usize = 8 * 1024;
const MAX_LOOPBACK_HTTP_BODY_BYTES: usize = 1024 * 1024;
const MAX_COLLECTION_SYNC_APPIDS: usize = 4096;
const MAX_COLLECTION_SYNC_NAME_CHARS: usize = 128;

fn read_live_theme_and_lock(ctx: &egui::Context, read_css: Option<fn(&egui::Context) -> String>) -> (String, bool) {
    let theme_css = match read_css {
        Some(read) => read(ctx),
        None => ctx.data(|d| d.get_temp::<String>(egui::Id::unique(native_modal::LIVE_THEME_CTX_KEY)))
            .unwrap_or_default(),
    };
    let lock_screen = ctx
        .data(|d| {
            d.get_temp::<bool>(egui::Id::unique(native_modal::LIVE_LOCK_CTX_KEY))
                .or_else(|| d.get_temp::<bool>(egui::Id::unique(native_modal::LOCK_SCREEN_CTX_KEY)))
        })
        .unwrap_or(false);
    (theme_css, lock_screen)
}

#[allow(clippy::too_many_arguments)]
async fn push_live_theme_and_lock<'a>(
    client: &Client,
    next_css: String,
    next_lock: bool,
    publish_css: bool,
    last_theme_css: &mut String,
    last_lock_screen: &mut bool,
    projection: &mut services::tech::ViewLease,
    view_token: u64,
    install_prompt_qa: &mut Option<InstallPromptQa<'a>>,
    fence_closed: bool,
    write: &mpsc::Sender<Value>,
) -> R<()> {
    if (next_lock || fence_closed)
        && let Some(mut trace) = install_prompt_qa.take()
    {
        trace.retire(if next_lock { "locked" } else { "fence_closed" });
    }
    // A hidden view still receives lock/revocation state. Do not consume a
    // theme revision before its next successful show.
    let css_diff = (publish_css && next_css != *last_theme_css).then(|| {
        last_theme_css.clone_from(&next_css);
        next_css
    });
    let lock_diff = (next_lock != *last_lock_screen).then(|| {
        if next_lock {
            projection.cancel_native(None);
            if let Some(hub) = client.modal_hub.clone() {
                hub.cancel_for_view(view_token);
            }
        }
        *last_lock_screen = next_lock;
        next_lock
    });
    if let Some(cmd) = renderer::live_state_update_command(css_diff, lock_diff) {
        send(write, cmd).await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn sync_live_theme_and_lock<'a>(
    client: &Client,
    read_css: Option<fn(&egui::Context) -> String>,
    publish_css: bool,
    last_theme_css: &mut String,
    last_lock_screen: &mut bool,
    projection: &mut services::tech::ViewLease,
    view_token: u64,
    install_prompt_qa: &mut Option<InstallPromptQa<'a>>,
    fence_closed: bool,
    write: &mpsc::Sender<Value>,
) -> R<()> {
    let (next_css, next_lock) = read_live_theme_and_lock(&client.ctx, read_css);
    push_live_theme_and_lock(
        client,
        next_css,
        next_lock,
        publish_css,
        last_theme_css,
        last_lock_screen,
        projection,
        view_token,
        install_prompt_qa,
        fence_closed,
        write,
    )
    .await
}

// The real production interval and the deterministic fixture drive the same
// select branch. A fixture completes a tick only after all of that branch's
// state and outbound writes have been processed.
enum LiveSyncTick {
    Interval(tokio::time::Interval),
    #[cfg(test)]
    Manual(mpsc::Receiver<tokio::sync::oneshot::Sender<()>>),
}

impl LiveSyncTick {
    fn realtime() -> Self {
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self::Interval(interval)
    }

    async fn next(&mut self) -> Option<tokio::sync::oneshot::Sender<()>> {
        match self {
            Self::Interval(interval) => {
                interval.tick().await;
                None
            }
            #[cfg(test)]
            Self::Manual(ticks) => match ticks.recv().await {
                Some(done) => Some(done),
                None => std::future::pending().await,
            },
        }
    }
}

/// Default (non-strict) full local allow: consent-only native sheets
/// (collection sync/remove, custom artwork, backend route) are confirmed
/// immediately instead of being shown. Functional pickers (open_file_picker)
/// keep using the real modal and strict mode keeps every sheet.
fn consent_modal(
    hub: &native_modal::NativeModalHub,
    view_token: u64,
    kind: native_modal::NativeModalKind,
    allow_all: bool,
) -> Option<tokio::sync::oneshot::Receiver<native_modal::NativeModalOutcome>> {
    if allow_all {
        return hub.confirm_current_view(view_token);
    }
    hub.request(view_token, kind)
}

fn parse_loopback_http_request(args: &Value) -> Result<LoopbackHttpRequest, &'static str> {
    let obj = args.as_object().ok_or_else(|| t!("Cannot review this request"))?;
    let raw_url = obj
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| t!("Cannot review this request"))?;
    let target = local_bridge::parse_loopback_target(raw_url)
        .map_err(|_| t!("Loopback daemon request blocked by safety policy."))?;
    if target.scheme != local_bridge::LoopbackScheme::Http {
        return Err(t!("Loopback daemon request blocked by safety policy."));
    }
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err(t!("Cannot review this request"));
    }
    let mut headers = Vec::new();
    let mut header_bytes = 0usize;
    if let Some(hdrs) = obj.get("headers").and_then(Value::as_object) {
        if hdrs.len() > MAX_LOOPBACK_HTTP_HEADERS {
            return Err(t!("Cannot review this request"));
        }
        for (k, v) in hdrs {
            let val = v.as_str().ok_or_else(|| t!("Cannot review this request"))?;
            if k.is_empty() || k.chars().any(|c| c.is_control() || c == ':') || val.chars().any(char::is_control) {
                return Err(t!("Cannot review this request"));
            }
            header_bytes = header_bytes.saturating_add(k.len()).saturating_add(val.len());
            if header_bytes > MAX_LOOPBACK_HTTP_HEADER_BYTES {
                return Err(t!("Cannot review this request"));
            }
            headers.push((k.clone(), val.to_owned()));
        }
    }
    let body = match obj.get("body") {
        Some(Value::String(s)) if s.len() <= MAX_LOOPBACK_HTTP_BODY_BYTES => Some(s.clone()),
        Some(Value::Null) | None => None,
        _ => return Err(t!("Cannot review this request")),
    };
    let host = if target.host == "::1" {
        "[::1]"
    } else {
        target.host.as_str()
    };
    let url = format!("http://{host}:{}{}", target.port, target.path);
    Ok(LoopbackHttpRequest {
        url,
        method,
        headers,
        body,
    })
}

fn loopback_headers_json(headers: &[(String, String)]) -> Value {
    let mut map = serde_json::Map::with_capacity(headers.len());
    for (k, v) in headers {
        map.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(map)
}

fn parse_collection_sync_args(args: &Value) -> Result<(String, Vec<u32>), &'static str> {
    let obj = args.as_object().ok_or_else(|| t!("Cannot review this request"))?;
    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| t!("Cannot review this request"))?;
    let name_len = raw_name.chars().count();
    if name_len == 0
        || name_len > MAX_COLLECTION_SYNC_NAME_CHARS
        || raw_name.chars().any(|c| {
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
    {
        return Err(t!("Cannot review this request"));
    }
    let raw_appids = obj
        .get("appids")
        .and_then(Value::as_array)
        .ok_or_else(|| t!("Cannot review this request"))?;
    if raw_appids.len() > MAX_COLLECTION_SYNC_APPIDS {
        return Err(t!("Cannot review this request"));
    }
    let mut seen = BTreeSet::new();
    let mut appids = Vec::with_capacity(raw_appids.len());
    for item in raw_appids {
        let id = item
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&id| id != 0)
            .ok_or_else(|| t!("Cannot review this request"))?;
        if seen.insert(id) {
            appids.push(id);
        }
    }
    Ok((raw_name.to_owned(), appids))
}

fn refresh_collections_snapshot(info: &mut Value, reply: &Value, synced_appids: &[u32]) -> Option<Value> {
    let shelf_id = reply.get("id")?.as_str()?.trim();
    let name = reply.get("name")?.as_str()?.trim();
    if shelf_id.is_empty() || name.is_empty() {
        return None;
    }
    let scope = info.get("accountScope")?.clone();
    if !scope.is_string() {
        return None;
    }
    let apps = info.get("apps")?.clone();
    let apps_arr = apps.as_array()?;
    let mut visible = BTreeSet::new();
    for app in apps_arr {
        let Some(appid) = app.get("appid").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()) else {
            continue;
        };
        if appid == 0
            || app.get("hidden").and_then(Value::as_bool).unwrap_or(false)
            || app.get("private").and_then(Value::as_bool).unwrap_or(false)
            || app
                .get("display_name")
                .and_then(Value::as_str)
                .map_or(true, |s| s.trim().is_empty())
        {
            continue;
        }
        visible.insert(appid);
    }
    let cols = info
        .as_object_mut()?
        .entry("collections")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()?;
    let lower_name = name.to_lowercase();
    let existing_idx = cols.iter().position(|row| {
        row.get("id").and_then(Value::as_str) == Some(shelf_id)
            || row
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.to_lowercase() == lower_name)
    });
    let mut members = BTreeSet::new();
    if let Some(idx) = existing_idx
        && let Some(prev) = cols[idx].get("appids").and_then(Value::as_array)
    {
        for item in prev {
            if let Some(id) = item.as_u64().and_then(|v| u32::try_from(v).ok())
                && visible.contains(&id)
            {
                members.insert(id);
            }
        }
    }
    for &id in synced_appids {
        if visible.contains(&id) {
            members.insert(id);
        }
    }
    let updated_row = json!({
        "id": shelf_id,
        "name": name,
        "appids": members.into_iter().collect::<Vec<u32>>(),
    });
    if let Some(idx) = existing_idx {
        cols[idx] = updated_row;
    } else {
        cols.push(updated_row);
    }
    let cols_snapshot = Value::Array(cols.clone());
    Some(json!({
        "accountScope": scope,
        "apps": apps,
        "collections": cols_snapshot,
    }))
}

/// A Tech receipt is the exact persisted result, never a union with the old
/// renderer row. The caller publishes this only after sending that RPC reply.
fn refresh_native_collection_projection(info: &mut Value, id: &str, row: Value) -> Option<Value> {
    let scope = info.get("accountScope")?.as_str()?.to_owned();
    let apps = info.get("apps")?.as_array()?.clone();
    let mut cols = info.get("collections")?.as_array()?.clone();
    let mut matching = cols.iter().enumerate().filter(|(_, row)| row["id"].as_str() == Some(id));
    let old = matching.next().map(|(index, _)| index);
    if matching.next().is_some() { return None; }
    drop(matching);
    if let Some(index) = old {
        if row.is_null() { cols.remove(index); } else { cols[index] = row; }
    } else if !row.is_null() {
        if cols.len() >= 256 { return None; }
        cols.push(row);
    }
    let collections = Value::Array(cols);
    info["collections"] = collections.clone();
    Some(json!({"accountScope":scope, "apps":apps, "collections":collections}))
}

async fn send_native_collection_commit(
    tx: &mpsc::Sender<Value>, info: &mut Value, request: u64, value: Value,
) -> R<()> {
    let receipt = value.get("receipt").filter(|v| v.is_object()).ok_or(Fault::Renderer)?;
    let shelf_id = receipt["id"].as_str().ok_or(Fault::Renderer)?;
    let row = value.get("projection").ok_or(Fault::Renderer)?;
    // Updating first would replace JS records and reject the pending RPC.
    reply(tx, request, Ok(receipt.clone())).await?;
    if let Some(snapshot) = refresh_native_collection_projection(info, shelf_id, row.clone()) {
        send(tx, json!({"action":"update","data":snapshot})).await?;
    }
    Ok(())
}

fn parse_decky_backend_args(args: &Value) -> Result<(String, Vec<Value>), &'static str> {
    parse_decky_backend_args_with(args, false)
}

/// The generic bridge cannot start or decide unowned install transactions.
/// Strict mode additionally enforces its backend route allowlist.
fn parse_decky_backend_args_with(
    args: &Value, allow_any_route: bool,
) -> Result<(String, Vec<Value>), &'static str> {
    let obj = args.as_object().ok_or_else(|| t!("Cannot review this request"))?;
    let route = obj
        .get("route")
        .and_then(Value::as_str)
        .ok_or_else(|| t!("Cannot review this request"))?;
    let call_args = match obj.get("args") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Null) | None => Vec::new(),
        _ => return Err(t!("Cannot review this request")),
    };
    if standard::is_unbound_install_route(route) {
        return Err(t!("Permission denied"));
    }
    if !allow_any_route {
        loader::manage::validate_backend_call(route, &call_args).map_err(|_| t!("Permission denied"))?;
    }
    Ok((route.to_owned(), call_args))
}

fn sanitize_storage_filename(plugin_name: &str) -> Option<String> {
    let trimmed = plugin_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut safe = String::with_capacity(trimmed.len().min(96) + 5);
    for ch in trimmed.chars() {
        if safe.len() >= 96 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            safe.push(ch);
        } else {
            safe.push('_');
        }
    }
    let safe = safe.trim_matches('.');
    if safe.is_empty() || safe == "." || safe == ".." {
        return None;
    }
    Some(format!("{safe}.json"))
}

fn default_storage_dir() -> Option<std::path::PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(xdg).join("aurora").join("decky-storage"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(
            std::path::PathBuf::from(home)
                .join(".config")
                .join("aurora")
                .join("decky-storage"),
        );
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(appdata).join("aurora").join("decky-storage"));
    }
    None
}

fn load_plugin_storage(dir: &std::path::Path, plugin_name: &str) -> serde_json::Map<String, Value> {
    let Some(file_name) = sanitize_storage_filename(plugin_name) else {
        return serde_json::Map::new();
    };
    let path = dir.join(file_name);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return serde_json::Map::new();
    };
    if !meta.is_file() || meta.len() > MAX_STORAGE_BYTES as u64 {
        return serde_json::Map::new();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return serde_json::Map::new();
    };
    if bytes.len() > MAX_STORAGE_BYTES {
        return serde_json::Map::new();
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) if map.len() <= MAX_STORAGE_KEYS => map,
        _ => serde_json::Map::new(),
    }
}

fn write_plugin_storage_atomic(
    dir: &std::path::Path,
    plugin_name: &str,
    map: &serde_json::Map<String, Value>,
) -> bool {
    let Some(file_name) = sanitize_storage_filename(plugin_name) else {
        return false;
    };
    if map.len() > MAX_STORAGE_KEYS {
        return false;
    }
    let Ok(bytes) = serde_json::to_vec(map) else {
        return false;
    };
    if bytes.len() > MAX_STORAGE_BYTES {
        return false;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let seq = STORAGE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
    let dst = dir.join(file_name);
    let write_ok = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if write_ok.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, &dst).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn apply_storage_sync(dir: &std::path::Path, plugin_name: &str, msg: &Value) -> bool {
    let Some(op) = msg["op"].as_str() else {
        return false;
    };
    let _guard = STORAGE_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = load_plugin_storage(dir, plugin_name);
    match op {
        "set" => {
            let Some(key) = msg["key"]
                .as_str()
                .filter(|k| !k.is_empty() && k.len() <= MAX_STORAGE_KEY_LEN && !k.chars().any(char::is_control))
            else {
                return false;
            };
            if !map.contains_key(key) && map.len() >= MAX_STORAGE_KEYS {
                return false;
            }
            let value = msg
                .get("value")
                .or_else(|| msg.get("val"))
                .cloned()
                .unwrap_or(Value::Null);
            map.insert(key.to_owned(), value);
        }
        "remove" => {
            let Some(key) = msg["key"].as_str().filter(|k| !k.is_empty() && k.len() <= MAX_STORAGE_KEY_LEN) else {
                return false;
            };
            map.remove(key);
        }
        "clear" => {
            map.clear();
        }
        _ => return false,
    }
    write_plugin_storage_atomic(dir, plugin_name, &map)
}

enum CallError {
    Loader(loader::Failure),
    Service(&'static str),
}

type CallFuture<'a> = Pin<Box<dyn Future<Output = (u64, Result<Value, CallError>)> + Send + 'a>>;

pub(super) struct Client {
    pub modal_hub: Option<native_modal::NativeModalHub>,
    pub view_read_only: Arc<AtomicBool>,
    pub events: mpsc::Sender<Notice>,
    pub ctx: egui::Context,
    pub frames: std::sync::Arc<std::sync::Mutex<Option<renderer::PaintFrame>>>,
}

impl Client {
    pub(super) fn post(&self, event: Notice) -> Result<(), Fault> {
        self.events.try_send(event).map_err(|_| Fault::Renderer)?;
        self.ctx.request_repaint();
        Ok(())
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(in super::super) enum Fault {
    Source,
    Renderer,
    Loader(loader::Failure),
}
type R<T> = Result<T, Fault>;

impl Fault {
    fn is_recoverable(self) -> bool {
        matches!(
            self,
            Self::Renderer
                | Self::Loader(
                    loader::Failure::Timeout
                        | loader::Failure::Interrupted
                        | loader::Failure::Unreachable
                        | loader::Failure::NoLoader
                        | loader::Failure::Busy
                )
        )
    }

    fn is_verified_lifecycle_fault(self) -> bool {
        matches!(
            self,
            Self::Loader(loader::Failure::Unavailable | loader::Failure::Version)
        )
    }

    /// Every plugin fault isolates and tears down only the failing view so QAM
    /// focus is always released back to the host drawer.
    #[cfg(test)]
    fn releases_qam_focus(self) -> bool {
        let _ = self;
        true
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PluginHealth {
    Healthy,
    Backoff {
        consecutive_faults: u32,
        last_fault: Fault,
        retry_after: Instant,
        recoverable: bool,
    },
    Recoverable {
        consecutive_faults: u32,
        last_fault: Fault,
    },
}

#[derive(Clone, Copy, Debug)]
struct PluginFaultEntry {
    consecutive_faults: u32,
    last_fault: Fault,
    retry_after: Instant,
}

/// Per-plugin fault isolation and bounded exponential backoff. A crash,
/// mount/paint hang, or disconnect in one plugin never affects sibling
/// plugins, prevents busy-loop reconnect storms, and cleanly marks the plugin
/// recoverable once its backoff window elapses.
struct PluginRecovery {
    entries: BTreeMap<String, PluginFaultEntry>,
}

static PLUGIN_RECOVERY: Mutex<PluginRecovery> = Mutex::new(PluginRecovery::new());

impl PluginRecovery {
    const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    fn delay_for(consecutive_faults: u32) -> Duration {
        if consecutive_faults == 0 {
            return Duration::ZERO;
        }
        let shift = consecutive_faults.saturating_sub(1).min(FAULT_BACKOFF_MAX_SHIFT);
        FAULT_BACKOFF_BASE
            .saturating_mul(1u32 << shift)
            .min(FAULT_BACKOFF_MAX)
    }

    fn check_attach(&self, plugin_name: &str, now: Instant) -> Result<(), Fault> {
        if let Some(entry) = self.entries.get(plugin_name)
            && now < entry.retry_after
        {
            return Err(if entry.last_fault.is_recoverable() {
                Fault::Loader(loader::Failure::Busy)
            } else {
                entry.last_fault
            });
        }
        Ok(())
    }

    fn record_fault(&mut self, plugin_name: &str, fault: Fault, now: Instant) -> Duration {
        let consecutive_faults = self
            .entries
            .get(plugin_name)
            .map_or(1, |entry| entry.consecutive_faults.saturating_add(1));
        let delay = Self::delay_for(consecutive_faults);
        if !self.entries.contains_key(plugin_name)
            && self.entries.len() >= MAX_TRACKED_PLUGINS
            && let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.retry_after)
                .map(|(name, _)| name.clone())
        {
            self.entries.remove(&evict_key);
        }
        self.entries.insert(
            plugin_name.to_owned(),
            PluginFaultEntry {
                consecutive_faults,
                last_fault: fault,
                retry_after: now + delay,
            },
        );
        delay
    }

    fn record_healthy(&mut self, plugin_name: &str) {
        self.entries.remove(plugin_name);
    }

    fn clear_recoverable(&mut self) {
        self.entries
            .retain(|_, entry| !entry.last_fault.is_recoverable());
    }

    fn clear_verified_lifecycle(&mut self, plugin_name: &str) {
        if self
            .entries
            .get(plugin_name)
            .is_some_and(|entry| entry.last_fault.is_verified_lifecycle_fault())
        {
            self.entries.remove(plugin_name);
        }
    }

    #[cfg(test)]
    fn status(&self, plugin_name: &str, now: Instant) -> PluginHealth {
        match self.entries.get(plugin_name) {
            None => PluginHealth::Healthy,
            Some(entry) if now < entry.retry_after => PluginHealth::Backoff {
                consecutive_faults: entry.consecutive_faults,
                last_fault: entry.last_fault,
                retry_after: entry.retry_after,
                recoverable: entry.last_fault.is_recoverable(),
            },
            Some(entry) => PluginHealth::Recoverable {
                consecutive_faults: entry.consecutive_faults,
                last_fault: entry.last_fault,
            },
        }
    }
}

fn check_plugin_attach(plugin_name: &str) -> Result<(), Fault> {
    let registry = PLUGIN_RECOVERY.lock().unwrap_or_else(|poison| poison.into_inner());
    registry.check_attach(plugin_name, Instant::now())
}

fn record_plugin_fault(plugin_name: &str, fault: Fault) {
    PLUGIN_RECOVERY.lock().unwrap_or_else(|poison| poison.into_inner())
        .record_fault(plugin_name, fault, Instant::now());
}

fn record_plugin_healthy(plugin_name: &str) {
    PLUGIN_RECOVERY.lock().unwrap_or_else(|poison| poison.into_inner()).record_healthy(plugin_name);
}

/// Reset per-plugin recovery backoff for the isolated `odin3-decky-host-check`
/// harness, which exercises intentional fault cases sequentially against the
/// same synthetic plugin name.
#[allow(dead_code)]
pub(super) fn clear_plugin_recovery(plugin_name: &str) {
    record_plugin_healthy(plugin_name);
}

/// Reset per-plugin recovery backoff for recoverable runtime/loader faults
/// (such as renderer stops or Decky Loader disconnects/restarts) when the user
/// explicitly invokes "Reconnect Decky". Non-recoverable faults (`Fault::Source`,
/// `Failure::Steam`, etc.) are strictly preserved.
pub(super) fn clear_recoverable_plugin_recovery() {
    PLUGIN_RECOVERY
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear_recoverable();
}

/// Narrowly clears stale reload/disable/version lifecycle faults
/// (`Fault::Loader(Failure::Unavailable | Failure::Version)`) for one
/// verified `Status::Loaded` plugin whose installed and loaded versions
/// match. Never clears `Fault::Source`, recoverable/other faults, sibling
/// plugins, or HealthGuard quarantine.
pub(super) fn clear_verified_lifecycle_backoff(plugin_name: &str) {
    PLUGIN_RECOVERY
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear_verified_lifecycle(plugin_name);
}

#[cfg(test)]
pub(super) fn record_plugin_fault_for_test(plugin_name: &str, fault: Fault) {
    record_plugin_fault(plugin_name, fault);
}

#[cfg(test)]
pub(super) fn check_plugin_attach_for_test(plugin_name: &str) -> Result<(), Fault> {
    check_plugin_attach(plugin_name)
}

enum RequestTarget {
    Loader,
    LoaderLegacy,
    CrossPlugin { target_plugin: String, legacy: bool, turnip_game: Option<u32> },
    HostService { service_method: String, service_args: Value },
    Shortcut(shortcuts::Operation),
}

struct Request {
    id: u64,
    method: String,
    args: Vec<Value>,
    target: RequestTarget,
}
struct Wait {
    until: Instant,
    persistent: bool,
    basis: Option<u64>,
    context_gen: u64,
    req: Request,
}
struct Queue {
    last_id: u64,
    confirmed: u64,
    context_gen: u64,
    pending: BTreeMap<u64, Wait>,
    // Requests explicitly denied in this open view. K06: the same method and
    // exact arguments must not re-open a sheet until the plugin is reopened.
    denied: VecDeque<(String, Vec<Value>)>,
}
impl Default for Queue {
    fn default() -> Self {
        Self {
            last_id: 0,
            confirmed: 0,
            context_gen: 1,
            pending: BTreeMap::new(),
            denied: VecDeque::new(),
        }
    }
}
impl Queue {
    fn id(&mut self, msg: &Value) -> R<u64> {
        let id = msg["id"]
            .as_u64()
            .filter(|id| *id > self.last_id && *id <= MAX_ID)
            .ok_or(Fault::Renderer)?;
        self.last_id = id;
        Ok(id)
    }
    // Confirmations are numbered when the user decides, not when the Loader
    // call starts, so dispatch order can be enforced by the caller.
    fn next_approval(&mut self) -> (u64, Approval) {
        self.confirmed += 1;
        let seq = self.confirmed;
        (seq, Approval::Confirmed(seq))
    }
    fn is_denied(&self, method: &str, args: &[Value]) -> bool {
        self.denied.iter().any(|(m, a)| m == method && a.as_slice() == args)
    }
    fn deny(&mut self, method: &str, args: &[Value]) -> Vec<u64> {
        if !self.is_denied(method, args) {
            if self.denied.len() >= DENIED_LIMIT {
                self.denied.pop_front();
            }
            self.denied.push_back((method.to_owned(), args.to_vec()));
        }
        let duplicates: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, w)| w.req.method == method && w.req.args.as_slice() == args)
            .map(|(&id, _)| id)
            .collect();
        for id in &duplicates {
            self.pending.remove(id);
        }
        duplicates
    }
    #[cfg(test)]
    fn ask(&mut self, req: Request, now: Instant) -> Option<Review> {
        self.ask_with(req, now, false)
    }
    #[cfg(test)]
    fn ask_with(&mut self, req: Request, now: Instant, persistent: bool) -> Option<Review> {
        let pretty = reviewable(&req.args)?;
        self.ask_checked(req, pretty, now, persistent, None)
    }
    fn ask_checked(
        &mut self,
        req: Request,
        pretty: String,
        now: Instant,
        persistent: bool,
        basis: Option<u64>,
    ) -> Option<Review> {
        if self.pending.len() >= PENDING || self.is_denied(&req.method, &req.args) {
            return None;
        }
        let until = match self.pending.last_key_value() {
            None => now + REVIEW,
            Some((_, prior)) => (now + REVIEW).max(prior.until + REVIEW_STEP).min(now + REVIEW_MAX),
        };
        // Compute the URL display copy from complete arguments, never from a truncated preview.
        // The request below retains its exact arguments for approval matching and dispatch.
        let pretty = if req.method == "open_external_url" {
            redaction::external_url_args_display(&req.args)
        } else if may_stop_ssh(&req.method) {
            format!("{}\n{pretty}", t!("Stopping SSH may disconnect active sessions."))
        } else {
            pretty
        };
        let review = Review {
            id: req.id,
            method: req.method.clone(),
            args: pretty,
            until,
            persistent,
            kind: ReviewKind::Request,
        };
        self.pending.insert(req.id, Wait {
            until,
            persistent,
            basis,
            context_gen: self.context_gen,
            req,
        });
        Some(review)
    }
    /// P09b.09 / P09b.10: Prepare a redacted diagnostic report preview and
    /// replace the pending request arguments with the redacted payload. Always
    /// non-persistent (never eligible for Always allow).
    fn ask_report_preview(&mut self, mut req: Request, now: Instant) -> Option<Review> {
        let (redacted_args, preview) = redaction::redact_report_args(&req.args)?;
        req.args = redacted_args;
        if self.pending.len() >= PENDING || self.is_denied(&req.method, &req.args) {
            return None;
        }
        let until = match self.pending.last_key_value() {
            None => now + REVIEW,
            Some((_, prior)) => (now + REVIEW).max(prior.until + REVIEW_STEP).min(now + REVIEW_MAX),
        };
        let review = Review {
            id: req.id,
            method: req.method.clone(),
            args: preview.preview_text,
            until,
            persistent: false,
            kind: ReviewKind::ReportPreview {
                summary: preview.summary,
            },
        };
        self.pending.insert(req.id, Wait {
            until,
            persistent: false,
            basis: None,
            context_gen: self.context_gen,
            req,
        });
        Some(review)
    }
    /// P01b.08: Remove all pending update/upgrade review requests when an
    /// upgrade confirmation is cancelled so zero upgrade RPCs remain pending.
    fn cancel_upgrade_pending(&mut self) -> Vec<u64> {
        let ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, w)| redaction::is_update_or_upgrade_method(&w.req.method))
            .map(|(&id, _)| id)
            .collect();
        for id in &ids {
            self.pending.remove(id);
        }
        ids
    }
    fn cancel(&mut self, msg: &Value) -> R<u64> {
        let id = msg["id"]
            .as_u64()
            .filter(|id| (1..=self.last_id).contains(id))
            .ok_or(Fault::Renderer)?;
        self.pending.remove(&id);
        Ok(id)
    }
    fn decide(&mut self, id: u64, allow: bool, now: Instant) -> Option<(Request, Option<Approval>)> {
        let wait = self.pending.remove(&id)?;
        let approval =
            (allow && now < wait.until && wait.context_gen == self.context_gen).then(|| self.next_approval().1);
        Some((wait.req, approval))
    }
    fn approve_matching(&mut self, method: &str, args: &[Value], now: Instant) -> Vec<(Request, Option<Approval>)> {
        let matching_ids: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, w)| {
                matches!(w.req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy)
                    && w.req.method == method
                    && w.req.args.as_slice() == args
            })
            .map(|(&id, _)| id)
            .collect();
        let mut out = Vec::with_capacity(matching_ids.len());
        for id in matching_ids {
            if let Some(wait) = self.pending.remove(&id) {
                let approval = (now < wait.until && wait.context_gen == self.context_gen)
                    .then(|| self.next_approval().1);
                out.push((wait.req, approval));
            }
        }
        out
    }
    fn session_candidates(&self, eligible: impl Fn(&Request) -> bool) -> Vec<u64> {
        self.pending.iter().filter_map(|(&id, w)| {
            (matches!(w.req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy)
                && w.context_gen == self.context_gen && !self.is_denied(&w.req.method, &w.req.args)
                && eligible(&w.req)).then_some(id)
        }).collect()
    }

    fn take_remember(
        &mut self,
        id: u64,
        now: Instant,
    ) -> Option<(Request, Option<(Instant, bool, Option<u64>)>)> {
        let wait = self.pending.remove(&id)?;
        let fresh = (now < wait.until && wait.context_gen == self.context_gen)
            .then_some((wait.until, wait.persistent, wait.basis));
        Some((wait.req, fresh))
    }
    fn clear_pending(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pending).into_keys().collect()
    }
    fn on_context_change(&mut self, new_gen: u64, clear_denied: bool) -> Vec<u64> {
        self.context_gen = new_gen;
        if clear_denied {
            self.denied.clear();
        }
        self.clear_pending()
    }
}

// Confirmation tokens are also dispatch tickets. A token is reserved when the
// user decides, but the Loader call starts only in token order, so a slow
// "Always allow" save can never let a later approval overtake an earlier one.
enum ApprovalSlot {
    Pending { context_gen: u64 },
    Ready(Request, Approval, u64),
    Failed,
}

struct Approvals {
    slots: BTreeMap<u64, ApprovalSlot>,
    by_id: BTreeMap<u64, u64>,
    next: u64,
    context_gen: u64,
}

impl Default for Approvals {
    fn default() -> Self {
        Self {
            slots: BTreeMap::new(),
            by_id: BTreeMap::new(),
            next: 1,
            context_gen: 1,
        }
    }
}

impl Approvals {
    fn reserve(&mut self, id: u64, seq: u64) {
        debug_assert!(seq >= self.next && !self.slots.contains_key(&seq));
        self.slots.insert(
            seq,
            ApprovalSlot::Pending {
                context_gen: self.context_gen,
            },
        );
        self.by_id.insert(id, seq);
    }
    fn start(&mut self, id: u64, seq: u64, req: Request, approval: Approval) {
        debug_assert!(seq >= self.next && !self.slots.contains_key(&seq));
        self.slots
            .insert(seq, ApprovalSlot::Ready(req, approval, self.context_gen));
        self.by_id.insert(id, seq);
    }
    fn complete(&mut self, seq: u64, req: Request, approval: Approval) {
        let pending_gen = match self.slots.get(&seq) {
            Some(ApprovalSlot::Pending { context_gen }) => Some(*context_gen),
            _ => None,
        };
        if let Some(context_gen) = pending_gen {
            if context_gen == self.context_gen {
                self.slots
                    .insert(seq, ApprovalSlot::Ready(req, approval, context_gen));
            } else {
                self.by_id.remove(&req.id);
                self.slots.insert(seq, ApprovalSlot::Failed);
            }
        }
    }
    // A token that was reserved but can never run must still occupy its slot
    // so the dispatch barrier advances past it.
    fn skip(&mut self, seq: u64) {
        self.slots.insert(seq, ApprovalSlot::Failed);
    }
    fn cancel_id(&mut self, id: u64) -> bool {
        let Some(seq) = self.by_id.remove(&id) else {
            return false;
        };
        if !matches!(self.slots.get(&seq), Some(ApprovalSlot::Failed)) {
            self.slots.insert(seq, ApprovalSlot::Failed);
        }
        true
    }
    fn cancel_matching(&mut self, method: &str, args: &[Value]) -> Vec<u64> {
        let found: Vec<(u64, u64)> = self
            .slots
            .iter()
            .filter_map(|(seq, slot)| match slot {
                ApprovalSlot::Ready(req, _, _) if req.method == method && req.args.as_slice() == args => {
                    Some((*seq, req.id))
                }
                _ => None,
            })
            .collect();
        for (seq, id) in &found {
            self.slots.insert(*seq, ApprovalSlot::Failed);
            self.by_id.remove(id);
        }
        found.into_iter().map(|(_, id)| id).collect()
    }
    /// P01b.08: Cancel all queued update/upgrade approvals when an upgrade
    /// confirmation is cancelled.
    fn cancel_upgrade_pending(&mut self) -> Vec<u64> {
        let found: Vec<(u64, u64)> = self
            .slots
            .iter()
            .filter_map(|(seq, slot)| match slot {
                ApprovalSlot::Ready(req, _, _) if redaction::is_update_or_upgrade_method(&req.method) => {
                    Some((*seq, req.id))
                }
                _ => None,
            })
            .collect();
        for (seq, id) in &found {
            self.slots.insert(*seq, ApprovalSlot::Failed);
            self.by_id.remove(id);
        }
        found.into_iter().map(|(_, id)| id).collect()
    }
    fn cancel_all(&mut self) -> Vec<u64> {
        for slot in self.slots.values_mut() {
            if !matches!(slot, ApprovalSlot::Failed) {
                *slot = ApprovalSlot::Failed;
            }
        }
        std::mem::take(&mut self.by_id).into_keys().collect()
    }
    fn on_context_change(&mut self, new_gen: u64) -> Vec<u64> {
        self.context_gen = new_gen;
        self.cancel_all()
    }
    fn take_ready(&mut self) -> Option<(Request, Approval)> {
        loop {
            match self.slots.get(&self.next) {
                None | Some(ApprovalSlot::Pending { .. }) => return None,
                Some(ApprovalSlot::Failed) => {
                    self.slots.remove(&self.next);
                    self.next += 1;
                }
                Some(ApprovalSlot::Ready(..)) => {
                    let slot = self.slots.remove(&self.next).expect("approval slot exists");
                    self.next += 1;
                    if let ApprovalSlot::Ready(req, approval, slot_gen) = slot {
                        self.by_id.remove(&req.id);
                        if slot_gen == self.context_gen {
                            return Some((req, approval));
                        }
                    }
                }
            }
        }
    }
    fn pending_len(&self) -> usize {
        self.slots.values().filter(|slot| !matches!(slot, ApprovalSlot::Failed)).count()
    }
}

// Format RPC arguments for native review with a 64 KiB cap (replacing the
// legacy 512-char hard rejection) while still rejecting bidi/zero-width chars.
fn reviewable(args: &[Value]) -> Option<String> {
    standard::format_reviewable_args(args)
}

async fn send(tx: &mpsc::Sender<Value>, msg: Value) -> R<()> {
    timeout(Duration::from_secs(2), tx.send(msg))
        .await
        .map_err(|_| Fault::Renderer)?
        .map_err(|_| Fault::Renderer)
}

// Opt-in evidence only. Never copy or log a payload, plugin string or error.
struct ArmadaQaTrace {
    view: u64,
    count: u8,
    seq: u64,
    pending: BTreeMap<u64, (u64, Option<ArmadaQaNativeReceipt>)>,
    ui: Option<ArmadaQaUi>,
    ui_enabled: bool,
}

// Terminal errors are not successful loader results. Keep the classification
// separate so a later renderer hint (or duplicate native receipt) cannot turn
// a local rejection into a positive support observation.
#[derive(Clone, Copy)]
enum ArmadaQaNativeReceipt {
    LoaderSupport(&'static str),
    Failure,
}

#[derive(Clone, Copy)]
enum ArmadaQaHostReject {
    QueueCapacity,
    AccessDenied,
    PriorDenial,
    ReviewUnavailable,
}

struct ArmadaQaUi {
    id: u64,
    generation: u64,
    settled: bool,
    seen: u8,
}

impl ArmadaQaTrace {
    fn record(&mut self, id: u64, generation: u64, stage: &'static str, class: &'static str) {
        self.seq += 1;
        tracing::info!(target: "aurora::qa::p02b05",
            view = self.view, generation, id, seq = self.seq, stage, class,
            "get_device_config");
    }

    fn request(&mut self, req: &Request, generation: u64) {
        if req.method != "get_device_config" {
            return;
        }
        // Superseding/overlapping (including untracked over-cap) requests
        // invalidate the UI witness. Never attribute a prior render to a new ID.
        self.ui = None;
        if self.count >= 16 { return; }
        self.count += 1;
        let class = match (&req.target, req.args.is_empty()) {
            (RequestTarget::LoaderLegacy, true) => "legacy-noargs",
            (RequestTarget::Loader, true) => "positional-noargs",
            _ => "other",
        };
        if self.ui_enabled && class != "other" && !self.pending.values().any(|(issued, _)| *issued == generation) {
            self.ui = Some(ArmadaQaUi { id: req.id, generation, settled: false, seen: 0 });
        }
        self.pending.insert(req.id, (generation, None));
        self.record(req.id, generation, "request", class);
    }

    fn native_result(&mut self, id: u64, generation: u64, result: &Result<Value, CallError>) {
        let Some((issued, native_class)) = self.pending.get_mut(&id) else { return; };
        if *issued != generation || native_class.is_some() {
            return;
        }
        let (stage, class, receipt) = match result {
            Ok(v) => {
                let class = armada_support_class(v);
                ("loader", class, ArmadaQaNativeReceipt::LoaderSupport(class))
            }
            Err(CallError::Loader(loader::Failure::Timeout)) => ("loader", "timeout", ArmadaQaNativeReceipt::Failure),
            Err(CallError::Loader(_)) => ("loader", "error", ArmadaQaNativeReceipt::Failure),
            Err(CallError::Service(_)) => ("host", "error", ArmadaQaNativeReceipt::Failure),
        };
        *native_class = Some(receipt);
        self.record(id, generation, stage, class);
    }

    fn host_reject(&mut self, id: u64, generation: u64, reason: ArmadaQaHostReject) {
        let Some((issued, native_class)) = self.pending.get_mut(&id) else { return; };
        if *issued != generation || native_class.is_some() {
            return;
        }
        *native_class = Some(ArmadaQaNativeReceipt::Failure);
        let class = match reason {
            ArmadaQaHostReject::QueueCapacity => "queue-capacity",
            ArmadaQaHostReject::AccessDenied => "access-denied",
            ArmadaQaHostReject::PriorDenial => "prior-denial",
            ArmadaQaHostReject::ReviewUnavailable => "review-unavailable",
        };
        // Record only an actual rejection at its existing host branch, never
        // imply execution in Loader or copy a localized reply/error string.
        self.record(id, generation, "host", class);
    }

    fn renderer_result(&mut self, msg: &Value, generation: u64) {
        let Some(id) = msg["id"].as_u64() else { return; };
        let Some(&(issued, native_class)) = self.pending.get(&id) else { return; };
        let saw_loader = matches!(native_class, Some(ArmadaQaNativeReceipt::LoaderSupport(_)));
        if issued != generation {
            return;
        }
        let class = match msg["class"].as_str() {
            Some("true") if saw_loader => "true",
            Some("false") if saw_loader => "false",
            Some("missing") if saw_loader => "missing",
            Some("wrong-type") if saw_loader => "wrong-type",
            Some("not-object") if saw_loader => "not-object",
            Some("error") => "error",
            Some("invalid") => "invalid",
            Some("timeout") => "timeout",
            _ => return,
        };
        self.pending.remove(&id);
        if self.ui.as_ref().is_some_and(|ui| ui.id == id && ui.generation == generation) {
            if matches!(native_class, Some(ArmadaQaNativeReceipt::LoaderSupport("true"))) && class == "true" {
                if let Some(ui) = self.ui.as_mut() { ui.settled = true; }
            } else {
                self.ui = None;
            }
        }
        self.record(id, generation, "renderer", class);
    }

    fn ui_result(&mut self, msg: &Value, generation: u64) {
        let Some(id) = msg["id"].as_u64() else { return; };
        let Some(ui) = self.ui.as_mut() else { return; };
        if ui.id != id || ui.generation != generation || !ui.settled { return; }
        let (class, bit) = match msg["class"].as_str() {
            Some("loaded-true") => ("loaded-true", 1),
            Some("loaded-false") => ("loaded-false", 2),
            Some("loaded-other") => ("loaded-other", 4),
            Some("panel-true") if ui.seen & 1 != 0 => ("panel-true", 8),
            Some("panel-false") if ui.seen & 1 != 0 => ("panel-false", 16),
            Some("panel-other") if ui.seen & 1 != 0 => ("panel-other", 32),
            Some("row-built") if ui.seen & 8 != 0 => ("row-built", 64),
            Some("row-layout-present") if ui.seen & 64 != 0 => ("row-layout-present", 128),
            _ => return,
        };
        if ui.seen & bit != 0 { return; }
        ui.seen |= bit;
        // Fixed vocabulary only. A renderer hint is not device capability or
        // a physical-screen receipt and may never authorize any work.
        self.record(id, generation, "ui", class);
    }

    fn clear_context(&mut self) {
        self.pending.clear();
        self.ui = None;
    }
}

fn armada_qa_host_reject(trace: &mut Option<ArmadaQaTrace>, id: u64, generation: u64, reason: ArmadaQaHostReject) {
    if let Some(trace) = trace.as_mut() {
        trace.host_reject(id, generation, reason);
    }
}

fn armada_support_class(value: &Value) -> &'static str {
    let Some(object) = value.as_object() else { return "not-object"; };
    match object.get("panelCalibrationSupported") {
        Some(Value::Bool(true)) => "true",
        Some(Value::Bool(false)) => "false",
        Some(_) => "wrong-type",
        None => "missing",
    }
}

async fn reply(tx: &mpsc::Sender<Value>, id: u64, result: Result<Value, &'static str>) -> R<()> {
    let data = match result {
        Ok(v) => json!({"id":id,"result":v}),
        Err(why) => json!({"id":id,"error":why}),
    };
    send(tx, json!({"action":"reply","data":data})).await
}

// Keep the actual futures, not spawned tasks. Dropping one closes its
// oneshot receiver immediately. The Loader worker skips queued calls with
// closed receivers and checks again before sending a validated request.
async fn completed<F: Future + ?Sized>(calls: &mut BTreeMap<u64, Pin<Box<F>>>) -> (u64, F::Output) {
    poll_fn(|cx| {
        for (&id, future) in calls.iter_mut() {
            if let Poll::Ready(answer) = future.as_mut().poll(cx) {
                return Poll::Ready((id, answer));
            }
        }
        Poll::Pending
    })
    .await
}

// Reviewed first-screen query, not an instruction to check for updates. On
// Vela 0.25.1 auto=true (also the default) may contact GitHub and write the
// cache; false returns the existing state. Never rewrite an explicit update
// action, a mounted-page request or a different identity/argument shape.
fn initial_vela_poll(mounted: bool, method: &str, args: &[Value]) -> bool {
    !mounted && method == "update_state" && matches!(args, [] | [Value::Bool(_)])
}

// These getters log the raw config, subscription URLs or a caller-selected
// value inside the backend, before a host response filter could redact it.
fn clash_logs_private(method: &str) -> bool {
    matches!(method, "get_config" | "get_subscription_list" | "get_config_value")
}

fn clash_http_path(req: &LoopbackHttpRequest) -> Option<String> {
    let t = local_bridge::parse_loopback_target(&req.url).ok()?;
    (t.scheme == local_bridge::LoopbackScheme::Http && t.port == 9090
        && req.method == "GET" && req.body.is_none()
        && matches!(t.path.as_str(), "/version" | "/configs" | "/proxies" | "/traffic" | "/connections"))
        .then_some(t.path)
}

// The installed backend imports helpers outside the fingerprinted plugin bundle.
// A native Allow-once may invoke it; a generic Confirmed ticket (including
// a session/saved grant) must not. Response filtering is not authorization.
fn reviewed_armada_initial(plugin: &Plugin, req: &Request) -> bool {
    plugin.name == ARMADA_PLUGIN
        && plugin.version.as_deref() == Some("0.1.0")
        && plugin.loaded_version == plugin.version
        && plugin.api_version == Some(1)
        && plugin.status == super::super::inventory::Status::Loaded
        && matches!(req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy)
        && req.method == "get_initial_config" && req.args.is_empty()
}

fn armada_initial_sequence(plugin: &Plugin, req: &Request, approval: &Approval) -> Option<u64> {
    match approval {
        Approval::ExplicitConfirm(seq) | Approval::Confirmed(seq)
            if reviewed_armada_initial(plugin, req) =>
        {
            Some(*seq)
        }
        _ => None,
    }
}

fn rpc<'a>(session: &'a Session, req: Request, approval: Approval, plugin: &Plugin, info: &Value) -> CallFuture<'a> {
    let source = plugin.name.as_str();
    let id = req.id;
    let current = scoped_game(info);
    if matches!(approval, Approval::Allow) {
        // Default (non-strict) full local allow. Bypass every legacy shape,
        // NPU, protected-termination, cross-plugin, Clash, Armada/LSFG special
        // gate and response projection: the plugin's exact method and args
        // reach the Loader. Strict mode never creates Approval::Allow.
        return Box::pin(async move {
            let res = match req.target {
                RequestTarget::LoaderLegacy => {
                    let kwargs = req.args.into_iter().next().unwrap_or_else(|| json!({}));
                    session.call_legacy(&req.method, kwargs, Approval::Allow).await
                        .map_err(CallError::Loader)
                }
                RequestTarget::CrossPlugin { target_plugin, legacy, .. } => session
                    .call_plugin(&target_plugin, &req.method, req.args, legacy, Approval::Allow)
                    .await
                    .map_err(CallError::Loader),
                _ => session
                    .call(&req.method, req.args, Approval::Allow)
                    .await
                    .map_err(CallError::Loader),
            };
            (id, res)
        });
    }
    let lsfg_source = source == LSFG_PLUGIN;
    if guarded_rpc(&req.method, &req.args, info) {
        return Box::pin(async move { (id, Err(CallError::Service(t!("Permission denied")))) });
    }
    let own = matches!(&req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy);
    if let RequestTarget::CrossPlugin { target_plugin, .. } = &req.target
        && (source == LSFG_PLUGIN || target_plugin == ARMADA_PLUGIN || req.method == "patch_tweaks"
            || (target_plugin == LSFG_PLUGIN && req.method == "get_panel_state"))
    {
        let intent = confirmed_turnip(&req, &approval, source, current);
        return Box::pin(async move {
            let result = match intent {
                Some((appid, TurnipIntent::Read)) => tokio::task::spawn_blocking(move || {
                    read_armada_selector(appid)
                }).await.ok().flatten().ok_or(CallError::Service(t!("Aurora service unavailable"))),
                Some((appid, TurnipIntent::Auto | TurnipIntent::Sysmem | TurnipIntent::Gmem)) => {
                    // Exactly one fixed RPC. Never replay it or issue a compensating write.
                    let expected = req.args[0][0].get("value").cloned();
                    session.call_plugin(ARMADA_PLUGIN, "patch_tweaks", req.args, false, approval).await
                        .map_err(CallError::Loader)
                        .and_then(|ack| turnip_write_ack(appid, expected.as_ref(), &ack)
                            .ok_or(CallError::Service(t!("Turnip change could not be verified. Check the setting before retrying."))))
                }
                None => Err(CallError::Service(t!("Permission denied"))),
            };
            (id, result)
        });
    }
    let clash = source == redaction::CLASH_PLUGIN || matches!(&req.target,
        RequestTarget::CrossPlugin {target_plugin,..} if target_plugin == redaction::CLASH_PLUGIN);
    if own && source == redaction::CLASH_PLUGIN && req.method == "get_config" && req.args.is_empty() {
        // Do not call get_config: its own backend logs the entire secret.
        // get_core_status only reads the child process' return code; all
        // other configuration fields stay unknown (absent), not guessed.
        return Box::pin(async move {
            let result = session.call("get_core_status",Vec::new(),approval).await.map_err(CallError::Loader)
                .and_then(|v| v.as_bool().map(|b| json!({"status":b}))
                    .ok_or(CallError::Service(t!("Aurora service unavailable"))));
            (id,result)
        });
    }
    if clash && (clash_logs_private(&req.method)
        || (!matches!(req.method.as_str(),"get_core_status"|"get_version"|"get_dashboard_list")
            && !(own && redaction::clash_control_ack(&req.method)
                && matches!(approval, Approval::Confirmed(_) | Approval::LocalAction(_))))
        || (!own && source == redaction::CLASH_PLUGIN)) {
        return Box::pin(async move { (id,Err(CallError::Service(t!("Permission denied")))) });
    }
    let armada = own && source == ARMADA_PLUGIN && req.method == "get_initial_config";
    let approval = if armada {
        let Some(seq) = armada_initial_sequence(plugin, &req, &approval)
            .filter(|_| session.access(&req.method, &req.args) == Access::Confirm)
        else {
            return Box::pin(async move { (id, Err(CallError::Service(t!("Permission denied")))) });
        };
        // Convert only this fresh decision at this exact endpoint. The generic
        // Loader still verifies sequence, arguments, current access and binding.
        Approval::Confirmed(seq)
    } else { approval };
    let cached_vela = own && source == "Vela" && req.method == "update_state"
        && matches!(req.args.as_slice(),[Value::Bool(false)]);
    let method = req.method;
    let args = req.args;
    let target = req.target;
    Box::pin(async move {
        let res = match target {
            RequestTarget::LoaderLegacy => {
                let kwargs = args.into_iter().next().unwrap_or_else(|| json!({}));
                session
                    .call_legacy(&method, kwargs, approval)
                    .await
                    .map_err(CallError::Loader)
            }
            RequestTarget::CrossPlugin { target_plugin, legacy, .. } => session
                .call_plugin(&target_plugin, &method, args, legacy, approval)
                .await
                .map_err(CallError::Loader),
            _ => session
                .call(&method, args, approval)
                .await
                .map_err(CallError::Loader),
        };
        let res = if armada {
            res.and_then(|raw| {
                let value = redaction::sanitize_armada_initial_config(&raw);
                if value.is_null() { Err(CallError::Service(t!("Aurora service unavailable"))) }
                else { Ok(value) }
            })
        } else if clash {
            res.and_then(|v| {
                let projected = redaction::project_clash_response(&method,&v);
                let expected_null = matches!(method.as_str(),"restart_core"|"cancel_upgrade"|"set_external_status") && v.is_null();
                if projected.is_null() && !expected_null { Err(CallError::Service(t!("Aurora service unavailable"))) }
                else { Ok(projected) }
            })
        } else if cached_vela {
            res.and_then(|v| {
                if v["ok"].as_bool() != Some(true) || !v["data"].is_object() {
                    return Err(CallError::Service(t!("Aurora service unavailable")));
                }
                let mut data = json!({"source":"local_cache","cache_only":true});
                for k in ["available","enabled","managed_by_store"] {
                    if let Some(b)=v["data"][k].as_bool() { data[k]=Value::Bool(b); }
                }
                for k in ["current","latest"] {
                    let ver=redaction::project_clash_response("get_version",&v["data"][k]);
                    if !ver.is_null() { data[k]=ver; }
                }
                if let Some(n)=v["data"]["checked_at"].as_u64() { data["checked_at"]=n.into(); }
                Ok(json!({"ok":true,"data":data}))
            })
        } else if lsfg_source && own
            && matches!(method.as_str(), "get_panel_state" | "set_section_override" | "update_settings")
        {
            // Wave 50: the setters (and a natively confirmed getter) return a
            // complete plugin state. Project it to the same current-game-only
            // shape as the host snapshot: no other games, no paths, no
            // hardware/telemetry fields the audited surface does not need.
            res.and_then(|raw| {
                let game = current
                    .or_else(|| raw.get("app_id").and_then(Value::as_u64).and_then(|id| u32::try_from(id).ok()))
                    .filter(|id| *id != 0);
                game.and_then(|game| project_lsfg_state(&raw, game))
                    .ok_or(CallError::Service(t!("Aurora service unavailable")))
            })
        } else { res };
        (id, res)
    })
}

fn run_shortcut_op<'a>(ctx: shortcuts::Context, id: u64, op: shortcuts::Operation) -> CallFuture<'a> {
    Box::pin(async move {
        let res = tokio::task::spawn_blocking(move || ctx.execute(op))
            .await
            .unwrap_or(Err(shortcuts::Error::Storage))
            .map_err(|err| CallError::Service(err.client_message()));
        (id, res)
    })
}

/// P01a.08: Format a Decky plugin RPC log or diagnostic dump with strict
/// redaction of proxy URLs, subscription URLs, Bearer/secret tokens, WebDAV
/// credentials, and Authorization headers.
#[allow(dead_code)] // Also available to explicit diagnostic dump callers.
pub(in super::super) fn format_rpc_log(plugin: &str, method: &str, args: &[Value], detail: Option<&str>) -> String {
    redaction::format_rpc_diagnostic(plugin, method, args, detail)
}

fn can_dispatch_confirm(
    req: &Request,
    session: Option<&Session>,
    shortcut_ctx: Option<&shortcuts::Context>,
    npu_locked: bool,
) -> bool {
    if npu_locked
        || standard::HostSafetyPolicy::reserved_npu_method(&req.method)
        || standard::HostSafetyPolicy::has_forbidden_npu_path_arg(&req.args)
        || process_guard::is_protected_termination_rpc(
            &req.method,
            &req.args,
            &process_guard::ProcessContext::current(None),
        )
        .is_some()
    {
        return false;
    }
    match &req.target {
        RequestTarget::Loader | RequestTarget::LoaderLegacy => {
            session.is_some_and(|s| s.access(&req.method, &req.args) == Access::Confirm)
        }
        RequestTarget::CrossPlugin { target_plugin, .. } => {
            session.is_some()
                && !standard::HostSafetyPolicy::is_npu_plugin(target_plugin)
                && standard::HostSafetyPolicy::valid_method_name(&req.method)
        }
        RequestTarget::HostService { .. } => true,
        RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
    }
}

async fn next(session: Option<&Session>) -> Result<standard::Event, loader::Failure> {
    match session {
        None => std::future::pending().await,
        Some(s) => s.next_event().await,
    }
}

async fn next_install_prompt(
    session: Option<&Session>,
) -> Result<standard::InstallPromptTicket, loader::Failure> {
    match session {
        None => std::future::pending().await,
        Some(s) => s.next_install_prompt().await,
    }
}

async fn poll_install_prompt(
    task: &mut Option<
        Pin<Box<dyn Future<Output = Result<standard::InstallDecisionReceipt, loader::Failure>> + Send + '_>>,
    >,
) -> Result<standard::InstallDecisionReceipt, loader::Failure> {
    match task.as_mut() {
        Some(fut) => fut.await,
        None => std::future::pending().await,
    }
}

#[derive(Clone)]
struct GrantState {
    owner: u64,
    plugin: Plugin,
    bundle: Arc<Bundle>,
    fingerprint: String,
    scope: grants::Scope,
    policy_epoch: Option<Option<u64>>,
}

impl GrantState {
    fn session_candidate(&self, req: &Request) -> bool {
        matches!(req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy)
            && self.scope.session_eligible(&req.method, &req.args)
    }
    fn policy_read(&self, req: &Request, fence: &ContextFence, view: &ViewGen) -> Option<grants::LocalReadPermit> {
        if !matches!(&req.target, RequestTarget::Loader) || fence.closed || fence.owner != Some(self.owner) {
            return None;
        }
        // Clash's get_config never reaches its backend: rpc() substitutes the
        // reviewed boolean getter for it. Mint the default read permit for
        // that substitute so the same substitution also works without a
        // repeated native prompt.
        let (method, args) = if self.plugin.name == "Decky Clash ARM64"
            && req.method == "get_config" && req.args.is_empty()
        {
            ("get_core_status", &[][..])
        } else {
            (req.method.as_str(), req.args.as_slice())
        };
        self.scope.local_read_permit(
            self.owner, &self.plugin, Arc::clone(&self.bundle), self.policy_epoch?,
            view.shared(), view.active(), Instant::now() + REVIEW_MAX, method, args,
        )
    }

    /// Default (non-strict) capability authorization for one exact own-plugin
    /// action. Only a real host-opened local view with a live Loader session
    /// reaches this (fixture/preview/synthetic/ownerless never have a scope),
    /// and `policy_epoch` is withheld in strict mode, so strict never mints a
    /// permit. The permit is single-use and revalidated again at dispatch.
    fn policy_action(
        &self, req: &Request, fence: &ContextFence, view: &ViewGen,
    ) -> Option<grants::LocalActionPermit> {
        // Legacy API v0 kwargs calls keep their existing native review: the
        // legacy dispatcher refuses action tickets outright.
        if !matches!(&req.target, RequestTarget::Loader)
            || fence.closed || fence.owner != Some(self.owner)
        {
            return None;
        }
        let target = fence.target();
        let permit = self.scope.local_action_permit(
            self.owner, &self.plugin, Arc::clone(&self.bundle), self.policy_epoch?,
            view.shared(), view.active(), fence.generation(),
            target.running_appid, target.viewed_appid,
            Instant::now() + REVIEW_MAX, &req.method, &req.args,
        )?;
        permit.matches_context(fence.generation(), target.running_appid, target.viewed_appid)
            .then_some(permit)
    }

    /// The reviewed install anchor: the live content fingerprint must still be
    /// the exact fingerprint recorded when the owner's view grant was created
    /// (and this scope must have been built from that same fingerprint), and
    /// the revocation epoch snapshot must still equal the store. A changed,
    /// unknown or revoked package never gets the host snapshot.
    fn lsfg_live_identity(&self) -> bool {
        self.bundle.grant_fingerprint().is_some_and(|live| {
            live == self.fingerprint && self.scope.code_matches(&live)
        }) && self.scope.policy_epoch() == self.policy_epoch
    }

    /// Wave 50: the host-side LSFG snapshot is only for the verified active
    /// game in a live local view whose default (non-strict) policy epoch is
    /// present. `running_appid == viewed_appid == Some(game)` is required: a
    /// viewed-only (library browsing) id never qualifies. It never mints a
    /// Loader ticket, so there is nothing to spend and no side-effectful
    /// plugin getter behind it.
    fn lsfg_snapshot_game(&self, req: &Request, fence: &ContextFence) -> Option<u32> {
        if !matches!(&req.target, RequestTarget::Loader)
            || fence.closed
            || fence.owner != Some(self.owner)
            || self.policy_epoch.is_none()
        {
            return None;
        }
        let game = lsfg_active_game(fence.target())?;
        if !self.lsfg_live_identity() {
            return None;
        }
        self.scope
            .lsfg_panel_snapshot_eligible(self.owner, &self.plugin, &req.args, Some(game))
            .then_some(game)
    }

    fn trusted_now(&self, req: &Request, trusted: &grants::SessionGrants) -> bool {
        self.session_candidate(req) && self.plugin.api_version.is_some_and(|api| {
            self.bundle.grant_fingerprint().is_some_and(|live| live == self.fingerprint
                && trusted.is_plugin_session_trusted(&self.scope, &self.plugin, &live, api))
        })
    }
}

/// Post-await revalidation for the Wave 50 host snapshot: the view generation
/// captured before the blocking read must be unchanged and the same request
/// must still be eligible (owner, running == viewed == game, strict epoch,
/// live bundle fingerprint and revocation epoch).
fn lsfg_snapshot_still_current(
    grant: Option<&GrantState>, req: &Request, fence: &ContextFence, view: &ViewGen,
    view_at_start: u64, game: u32,
) -> bool {
    view.active() == view_at_start
        && grant.is_some_and(|g| g.lsfg_snapshot_game(req, fence) == Some(game))
}

/// Decide the reply of one eligible host-snapshot attempt. `Err(())` always
/// means "reply unavailable" and never "continue to the native confirmation":
/// for this exact shape the side-effectful plugin getter must not be reachable
/// through an approved fallback.
fn lsfg_snapshot_outcome(built: Option<Value>, still_current: bool) -> Result<Value, ()> {
    match (still_current, built) {
        (true, Some(value)) => Ok(value),
        _ => Err(()),
    }
}

// Power confirmation is intentionally distinct from can_dispatch_confirm,
// which is used for reusable grants. Only the typed native route may write.
fn per_request_power(name: &str, req: &Request, session: &Session) -> bool {
    power_confirm_route(req, standard::HostSafetyPolicy::npu_writer_available(),
        || grants::audited_npu_write(name, &req.method, &req.args),
        || session.access(&req.method, &req.args))
}

fn power_confirm_route(req: &Request, writer: bool, audited: impl FnOnce() -> bool,
    access: impl FnOnce() -> Access) -> bool {
    matches!(req.target, RequestTarget::Loader) && writer && audited() && access() == Access::Confirm
}

fn explicit_power_decision(action: &Action, req: &Request, power_view: bool, checked: impl FnOnce() -> bool) -> bool {
    matches!(action, Action::Decide(id, true) if *id == req.id)
        && matches!(req.target, RequestTarget::Loader)
        && power_view && checked()
}

fn power_view_attested(name: &str, session: &Session) -> bool {
    let example = match name {
        "Odin3 NPU Power" => ("set_npu_profile", json!("balanced")),
        "Vela" => ("set_npu_power_mode", json!("auto")),
        _ => return false,
    };
    // Check permission on a typed example; never dispatch it. The real request
    // still receives a separate type, bundle, version and writer check.
    per_request_power(name, &Request { id: 0, method: example.0.into(),
        args: vec![example.1], target: RequestTarget::Loader }, session)
}

struct ViewGen {
    current: Arc<AtomicU64>,
}

impl ViewGen {
    fn new() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(1)),
        }
    }
    fn active(&self) -> u64 {
        self.current.load(Ordering::Acquire)
    }
    fn advance(&self) {
        self.current.fetch_add(1, Ordering::AcqRel);
    }
    fn shared(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.current)
    }
}

impl Drop for ViewGen {
    fn drop(&mut self) {
        self.advance();
    }
}

// A permanent save is only valid while its review window, its view
// generation, the host side of the channel and an explicit cancel flag all
// still agree. Every check happens under the same lock that commits the file.
#[derive(Clone)]
struct SaveToken {
    until: Instant,
    events: mpsc::Sender<Notice>,
    generation: Arc<AtomicU64>,
    expected_gen: u64,
    cancelled: Arc<AtomicBool>,
}

impl SaveToken {
    fn is_valid(&self) -> bool {
        self.is_valid_at(Instant::now())
    }

    fn is_valid_at(&self, now: Instant) -> bool {
        now < self.until
            && !self.events.is_closed()
            && self.generation.load(Ordering::Acquire) == self.expected_gen
            && !self.cancelled.load(Ordering::Acquire)
    }
}

struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    armed: bool,
}

impl CancelOnDrop {
    fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self { cancelled, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

enum CheckOutcome {
    Allowed,
    Ask,
    Invalidated,
}

enum SaveOutcome {
    Saved { created: bool },
    Failed,
    Invalidated,
    Revoked,
    Stale,
    CleanupFailed,
}

enum GrantOp {
    Check {
        req: Request,
        pretty: String,
        generation: u64,
        basis: Option<u64>,
        outcome: CheckOutcome,
    },
    Save {
        req: Request,
        deadline: Instant,
        generation: u64,
        outcome: SaveOutcome,
        grant: GrantState,
        seq: u64,
        approval: Approval,
    },
}

// Runs off the UI thread: recompute the verified content fingerprint and look
// up an exact saved record. The page never supplies the fingerprint or owner.
#[allow(clippy::too_many_arguments)]
fn check_grant(
    grant: GrantState,
    req: Request,
    pretty: String,
    expected_gen: u64,
    cancelled: Arc<AtomicBool>,
    events: mpsc::Sender<Notice>,
    generation: Arc<AtomicU64>,
) -> Pin<Box<dyn Future<Output = GrantOp> + Send>> {
    let mut guard = CancelOnDrop::new(Arc::clone(&cancelled));
    Box::pin(async move {
        let method = req.method.clone();
        let args = req.args.clone();
        let (outcome, basis) = tokio::task::spawn_blocking(move || {
            if events.is_closed()
                || cancelled.load(Ordering::Acquire)
                || generation.load(Ordering::Acquire) != expected_gen
            {
                return (CheckOutcome::Ask, None);
            }
            let outcome = match grant.bundle.grant_fingerprint() {
                Some(live_fp) if live_fp == grant.fingerprint => {
                    if grant.scope
                            .allowed_verified(grant.owner, &grant.plugin, &live_fp, &method, &args)
                    {
                        CheckOutcome::Allowed
                    } else {
                        CheckOutcome::Ask
                    }
                }
                _ => CheckOutcome::Invalidated,
            };
            // Capture the basis with the review, not when the user later clicks
            // Always allow. A revocation/denial that lands between the sheet
            // appearing and the click then makes this save Stale instead of
            // being bypassed by a newly-read epoch.
            let basis = if matches!(outcome, CheckOutcome::Ask) {
                grant.scope.bindable(&method, &args).then(|| grant.scope.epoch()).flatten()
            } else {
                None
            };
            (outcome, basis)
        })
        .await
        .unwrap_or((CheckOutcome::Invalidated, None));
        guard.disarm();
        GrantOp::Check {
            req,
            pretty,
            generation: expected_gen,
            basis,
            outcome,
        }
    })
}

// Runs off the UI thread: verify the fingerprint, capture the revocation epoch
// the user approved against, and commit only if the token is still valid at
// the final check immediately before the atomic rename.
#[allow(clippy::too_many_arguments)]
fn save_grant(
    grant: GrantState,
    req: Request,
    approval: Approval,
    seq: u64,
    token: SaveToken,
    basis: u64,
    deadline: Instant,
) -> Pin<Box<dyn Future<Output = GrantOp> + Send>> {
    let mut guard = CancelOnDrop::new(Arc::clone(&token.cancelled));
    let expected_gen = token.expected_gen;
    let rollback = grant.clone();
    Box::pin(async move {
        let method = req.method.clone();
        let args = req.args.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            if !token.is_valid() {
                return SaveOutcome::Revoked;
            }
            let Some(live_fp) = grant.bundle.grant_fingerprint() else {
                return SaveOutcome::Invalidated;
            };
            if live_fp != grant.fingerprint
                || !grant.scope.matches_binding(grant.owner, &grant.plugin, &live_fp)
            {
                return SaveOutcome::Invalidated;
            }
            if !token.is_valid() {
                return SaveOutcome::Revoked;
            }
            match grant.scope.remember(&method, &args, basis, || token.is_valid()) {
                Ok(grants::Saved::Added) => {
                    // A close/revoke can race the last check before rename.
                    // If the view or deadline went away after the commit, undo
                    // the record so nothing survives an invalidated approval.
                    if token.is_valid() {
                        SaveOutcome::Saved { created: true }
                    } else {
                        cleanup_outcome(grant.scope.revoke_method_outcome(&method, &args))
                    }
                }
                Ok(grants::Saved::Existing) => {
                    if token.is_valid() {
                        SaveOutcome::Saved { created: false }
                    } else {
                        SaveOutcome::Revoked
                    }
                }
                Err(grants::RememberError::Stale) => SaveOutcome::Stale,
                Err(grants::RememberError::Failed) => {
                    if !token.is_valid() {
                        SaveOutcome::Revoked
                    } else {
                        SaveOutcome::Failed
                    }
                }
            }
        })
        .await
        .unwrap_or(SaveOutcome::Failed);
        guard.disarm();
        GrantOp::Save {
            req,
            deadline,
            generation: expected_gen,
            outcome,
            grant: rollback,
            seq,
            approval,
        }
    })
}

// Roll back a record this approval created when the Loader call cannot run.
fn cleanup_outcome(outcome: grants::RevokeOutcome) -> SaveOutcome {
    match outcome {
        grants::RevokeOutcome::Failed => SaveOutcome::CleanupFailed,
        grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound => SaveOutcome::Revoked,
    }
}

fn is_cleanup_failure(outcome: grants::RevokeOutcome) -> bool {
    matches!(outcome, grants::RevokeOutcome::Failed)
}

fn invalidate_grants<T>(grants: &mut Option<T>, view_gen: &ViewGen) -> bool {
    if grants.take().is_some() {
        view_gen.advance();
        true
    } else {
        false
    }
}

async fn revoke_saved(grant: &GrantState, method: &str, args: &[Value]) -> grants::RevokeOutcome {
    let grant = grant.clone();
    let method = method.to_owned();
    let args = args.to_vec();
    tokio::task::spawn_blocking(move || grant.scope.revoke_method_outcome(&method, &args))
        .await
        .unwrap_or(grants::RevokeOutcome::Failed)
}

// Also covers parse errors and cancellation of the whole serve future; neither
// is guaranteed to pass through the explicit teardown branches.
struct ModalLease(Option<native_modal::NativeModalHub>, u64);
impl Drop for ModalLease {
    fn drop(&mut self) {
        if let Some(hub) = &self.0 { hub.retire_for_view(self.1); }
    }
}

/// One native-only observation lease per verified Session and original view
/// generation. No renderer message supplies any field or may re-arm it.
/// A terminal record is not proof that the log was complete or authentic.
struct InstallPromptQa<'a> {
    session: &'a Session,
    view: u64,
    generation: u64,
    seq: u8,
    last: standard::InstallPromptObservation,
    retired: bool,
}

impl<'a> InstallPromptQa<'a> {
    fn begin(session: &'a Session, view: u64, generation: u64) -> Option<Self> {
        if !session.arm_install_prompt_observation() {
            return None;
        }
        let mut lease = Self {
            session, view, generation, seq: 0, last: standard::InstallPromptObservation::default(),
            retired: false,
        };
        lease.record("armed", "scope_start", true, 0);
        Some(lease)
    }

    fn record(&mut self, phase: &'static str, reason: &'static str, tail_known: bool, tail_unassigned: u8) {
        // At most 1 arm + 32 increasing samples + 1 terminal.
        self.seq += 1;
        tracing::info!(target: "aurora::qa::p09b07",
            view = self.view, generation = self.generation, seq = self.seq, phase, reason,
            total = self.last.total, five_field_shape = self.last.five_field_shape,
            during_rpc = self.last.during_rpc, capped = self.last.capped(),
            tail_known, tail_unassigned, gate_open = false, ownership_proven = false,
            "passive_prompt");
    }

    fn sample(&mut self) {
        if self.retired { return; }
        let Some(trace) = self.session.install_prompt_observation() else {
            self.retire("observer_lost");
            return;
        };
        if !trace.follows(self.last) {
            self.retire("counter_fault");
        } else if trace.total > self.last.total {
            self.last = trace;
            self.record("prompt_discarded", "sample", true, 0);
        }
    }

    fn retire(&mut self, reason: &'static str) {
        if self.retired { return; }
        self.retired = true;
        // An observation can race the context switch, lock or renderer exit.
        // Never relabel those unconsumed observations as the old generation
        // (or as the new view). Report only an unassigned tail count.
        let tail = self.session.retire_install_prompt_observation()
            .filter(|trace| trace.follows(self.last))
            .map(|trace| trace.total - self.last.total);
        let known = tail.is_some() && !matches!(reason, "counter_fault" | "observer_lost" | "session_lost");
        self.record("retired", reason, known, if known { tail.unwrap_or(0) } else { 0 });
    }
}

impl Drop for InstallPromptQa<'_> {
    fn drop(&mut self) {
        // Every scope exit that drops the lease (including error/abort) retires it.
        // If the WS ring already closed, tail_known=false, not zero evidence.
        self.retire("scope_end");
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct BridgeViewState {
    alive: bool,
    retire_notice_pending: bool,
}

impl BridgeViewState {
    async fn post_retirement(&mut self, client: &Client) {
        if !self.retire_notice_pending {
            return;
        }
        // Wait for capacity as a select branch, not inside the retirement
        // path. A full notice queue must not fault the view or lose expiry.
        let expired = client.events.send(Notice::Expired(local_bridge::REVIEW_ID)).await.is_ok();
        self.retire_notice_pending = false;
        if expired {
            client.ctx.request_repaint();
            // Status is informational. If expiry got the last slot, never
            // fail the whole view (and its other reviews) to report status.
            let _ = client.post(Notice::Bridge(BridgeStatus::Disconnected));
        }
    }
}

// Failing to enqueue Close is not a successful close: the manager might
// still be draining buffered writes. Fail closed for this view only. Its
// JoinSet is owned by the aborted task, never shared with sibling plugins.
fn retire_bridge(
    id: Option<u64>,
    commands: &mut Option<mpsc::Sender<BridgeCommand>>,
    output: &mut Option<mpsc::Receiver<BridgeOutput>>,
    task: &mut Option<AbortOnDrop>,
    view: &mut BridgeViewState,
) -> bool {
    let Some(tx) = commands.as_ref() else { return false; };
    if id.is_some_and(|id| tx.try_send(BridgeCommand::Close { id }).is_ok()) { return false; }
    drop(task.take());
    drop(commands.take());
    drop(output.take());
    view.alive = false;
    view.retire_notice_pending = true;
    true
}

/// Snapshot-derived game boundary for the active plugin view.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GameTarget {
    running_appid: Option<u64>,
    viewed_appid: Option<u64>,
    running: Option<bool>,
}

impl GameTarget {
    fn from_snapshot(info: &Value) -> Self {
        let running = info
            .get("runtime")
            .and_then(|r| r.get("running"))
            .and_then(Value::as_bool);
        let running_appid = if running == Some(false) {
            None
        } else {
            info.get("game").and_then(|g| g.get("appid")).and_then(Value::as_u64)
        };
        Self {
            running_appid,
            viewed_appid: info.get("viewedAppId").and_then(Value::as_u64),
            running,
        }
    }

    fn overlay_update(&self, data: &serde_json::Map<String, Value>) -> Option<Self> {
        let has_game = data.contains_key("game");
        let has_viewed = data.contains_key("viewedAppId");
        let has_runtime = data.contains_key("runtime");
        if !has_game && !has_viewed && !has_runtime {
            return None;
        }
        let mut running_appid = if has_game {
            data.get("game").and_then(|g| g.get("appid")).and_then(Value::as_u64)
        } else {
            self.running_appid
        };
        let mut running = if has_runtime {
            data.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool)
        } else {
            self.running
        };
        if has_game && !has_runtime {
            running = Some(running_appid.is_some());
        } else if has_runtime && !has_game && running == Some(false) {
            running_appid = None;
        }
        let next = Self {
            running_appid,
            viewed_appid: if has_viewed {
                data.get("viewedAppId").and_then(Value::as_u64)
            } else {
                self.viewed_appid
            },
            running,
        };
        (next != *self).then_some(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContextTransition {
    dropped_subs: Vec<u64>,
    account_changed: bool,
}

/// Tracks the active D03 game-context generation, account owner, and open page
/// subscriptions. Changing the selected detail-page game, changing the running
/// game, switching accounts, or closing the plugin immediately advances the
/// generation and drops all active subscriptions so a slow reply or event from
/// game A or account A can never write or display against game B or account B.
struct ContextFence {
    target: GameTarget,
    owner: Option<u64>,
    generation: u64,
    closed: bool,
    subscriptions: BTreeSet<u64>,
}

impl ContextFence {
    #[cfg(test)]
    fn new(info: &Value) -> Self {
        Self::with_owner(info, None)
    }

    fn with_owner(info: &Value, owner: Option<u64>) -> Self {
        Self {
            target: GameTarget::from_snapshot(info),
            owner: owner.filter(|&id| id != 0),
            generation: 1,
            closed: false,
            subscriptions: BTreeSet::new(),
        }
    }

    fn target(&self) -> &GameTarget {
        &self.target
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_live(&self, generation: u64) -> bool {
        !self.closed && self.generation == generation
    }

    fn accept_reply<T>(&self, generation: u64, reply: T) -> Option<T> {
        self.is_live(generation).then_some(reply)
    }

    fn subscribe(&mut self, id: u64) -> Option<u64> {
        if self.closed {
            return None;
        }
        self.subscriptions.insert(id);
        Some(self.generation)
    }

    fn unsubscribe(&mut self, id: u64) -> bool {
        self.subscriptions.remove(&id)
    }

    fn has_subscription(&self, id: u64) -> bool {
        !self.closed && self.subscriptions.contains(&id)
    }

    fn apply_account_change(&mut self, next_owner: Option<u64>) -> Option<Vec<u64>> {
        let normalized = next_owner.filter(|&id| id != 0);
        if normalized == self.owner {
            return None;
        }
        self.owner = normalized;
        self.target = GameTarget {
            running_appid: None,
            viewed_appid: None,
            running: Some(false),
        };
        self.generation = self.generation.saturating_add(1);
        Some(std::mem::take(&mut self.subscriptions).into_iter().collect())
    }

    /// Inspect an outbound `Action::Page` payload. When it changes the active
    /// running game, detail-page game, or signed-in account, bump the
    /// generation and return all dropped subscription IDs. Language-only
    /// caption refreshes return `None`.
    fn apply_page_transition(&mut self, action: &Value) -> Option<ContextTransition> {
        if action.get("action").and_then(Value::as_str) != Some("update") {
            return None;
        }
        let data = action.get("data").and_then(Value::as_object)?;
        let explicit_owner = if let Some(val) = data.get("owner").or_else(|| data.get("steamId")) {
            Some(val.as_u64().filter(|&id| id != 0))
        } else if data.get("loggedIn").and_then(Value::as_bool) == Some(false) {
            Some(None)
        } else {
            None
        };
        let mut account_changed = false;
        let mut dropped_subs = Vec::new();
        if let Some(next_owner) = explicit_owner
            && let Some(subs) = self.apply_account_change(next_owner)
        {
            account_changed = true;
            dropped_subs = subs;
        }
        if let Some(next) = self.target.overlay_update(data) {
            self.target = next;
            if !account_changed {
                self.generation = self.generation.saturating_add(1);
                dropped_subs = std::mem::take(&mut self.subscriptions).into_iter().collect();
            }
            return Some(ContextTransition {
                dropped_subs,
                account_changed,
            });
        }
        account_changed.then_some(ContextTransition {
            dropped_subs,
            account_changed: true,
        })
    }

    #[cfg(test)]
    fn apply_page_action(&mut self, action: &Value) -> Option<Vec<u64>> {
        self.apply_page_transition(action).map(|transition| transition.dropped_subs)
    }

    fn close(&mut self) -> Vec<u64> {
        self.closed = true;
        self.generation = self.generation.saturating_add(1);
        std::mem::take(&mut self.subscriptions).into_iter().collect()
    }
}

/// Remove internal account-routing fields before forwarding an `Action::Page`
/// update to plugin JavaScript so account identifiers never leak to the page.
fn sanitize_page_action(action: &mut Value) {
    if let Some(data) = action.get_mut("data").and_then(Value::as_object_mut) {
        data.remove("owner");
        data.remove("steamId");
        data.remove("loggedIn");
    }
}

// This name selects a snapshot projection, never grants a bridge. The manager
// still requires its compiled declaration, version, content hashes and procfs proof.
const DECLARED_BRIDGE_PLUGIN: &str = "Wine Cellar";

// Only the declared bridge gets this temporary view; grants, shortcut ownership and
// general loopback eligibility continue to consume the unmodified inventory snapshot.
fn refreshed_declared_snapshot(plugin: &Plugin, opened_same_plugin: bool) -> Option<Plugin> {
    use super::super::inventory::Status;
    if !opened_same_plugin || plugin.name != DECLARED_BRIDGE_PLUGIN || plugin.version.is_none()
        || !matches!(plugin.status, Status::Unknown | Status::Loaded)
        || plugin.loaded_version.as_ref().is_some_and(|loaded| Some(loaded) != plugin.version.as_ref())
    {
        return None;
    }
    Some(Plugin { status: Status::Loaded, loaded_version: plugin.version.clone(), ..plugin.clone() })
}

fn runtime_bridge_ok(
    caller_bridge_ok: bool,
    fixture: bool,
    has_preview: bool,
    has_session: bool,
    synthetic_only: bool,
) -> bool {
    caller_bridge_ok && !fixture && !has_preview && has_session && !synthetic_only
}

// Armada's typed capability and Cancel interlock are response restrictions,
// not local-bridge eligibility or authorization. A collection preview is an
// additive Shelf projection in an otherwise verified native Loader view.
// In particular, the default non-root view can have one and still needs the
// same real panel flag and safe Cancel handling as an unprojected view.
fn native_armada_panel_guard(
    plugin: &Plugin,
    document_bridge: bool,
    fixture: bool,
    has_owner: bool,
    verified_session: bool,
    synthetic_only: bool,
) -> bool {
    use super::super::inventory::Status;
    document_bridge
        && !fixture
        && has_owner
        && verified_session
        && !synthetic_only
        && plugin.name == ARMADA_PLUGIN
        && plugin.version.as_deref() == Some("0.1.0")
        && plugin.api_version == Some(1)
        && matches!(plugin.status, Status::Unknown | Status::Loaded)
        && !plugin.loaded_version.as_ref().is_some_and(|loaded| Some(loaded) != plugin.version.as_ref())
}

// Original QA105 stock source, rather than a page-supplied name or option.
const EMULATION_ASYNC_SHORTCUT_SOURCE: &str =
    "ee337d6054bc4cb627fd3cfc6e26fdd341d273af8234207aa2851b3801485f58";

fn native_emulation_shortcut_guard(
    plugin: &Plugin,
    source_sha256: &str,
    document_bridge: bool,
    fixture: bool,
    has_owner: bool,
    verified_session: bool,
    synthetic_only: bool,
) -> bool {
    use super::super::inventory::Status;
    document_bridge
        && !fixture
        && has_owner
        && verified_session
        && !synthetic_only
        && source_sha256 == EMULATION_ASYNC_SHORTCUT_SOURCE
        && plugin.name == "Armada Emulation"
        && plugin.version.as_deref() == Some("0.1.2")
        && matches!(plugin.api_version, Some(1 | 2))
        && matches!(plugin.status, Status::Unknown | Status::Loaded)
        && !plugin
            .loaded_version
            .as_ref()
            .is_some_and(|loaded| Some(loaded) != plugin.version.as_ref())
}

// QA-DSH25 stock dist/index.js calls RemoveShortcut without waiting. This flag
// scopes the renderer timing adapter only; it is not an authorization signal.
const STORE_ASYNC_SHORTCUT_SOURCE: &str =
    "ef45c892a5d4c9338f5c38689389467f28e69c4be1dfc2264027abbe4e2d63b0";

fn publish_store_shortcut_guard(
    document: &mut serde_json::Map<String, Value>,
    plugin: &Plugin,
    source_sha256: &str,
    bridge_eligible: bool,
    owner: Option<u64>,
) {
    use super::super::inventory::Status;
    const OPTION: &str = "armadaStoreShortcutGuard";
    document.remove(OPTION);
    if bridge_eligible
        && owner.is_some_and(|id| id != 0)
        && plugin.name == "Armada Store"
        && plugin.version.as_deref() == Some("0.2.0")
        && plugin.api_version == Some(1)
        && plugin.root
        && matches!(plugin.status, Status::Unknown | Status::Loaded)
        && !plugin.loaded_version.as_ref().is_some_and(|v| Some(v) != plugin.version.as_ref())
        && source_sha256 == STORE_ASYNC_SHORTCUT_SOURCE
    {
        document.insert(OPTION.into(), Value::Bool(true));
    }
}

/// Default (non-strict) product policy: a real local Decky plugin view that
/// reached the host through the document-token bridge is allowed every method
/// without native review. A missing document token / bridge (`bridge_ok ==
/// false`), public page, fixture/probe, preview-profile, synthetic context,
/// ownerless view or missing Loader session never qualifies. A collection
/// preview is an additive read-only Shelf projection and is not a denial.
/// Strict consent
/// (`AURORA_DECKY_STRICT_CONSENT=1/true/invalid`) keeps the full legacy model.
pub(super) fn default_full_local_allow(
    consent: grants::ConsentMode,
    bridge_ok: bool,
    fixture: bool,
    has_preview: bool,
    has_owner: bool,
    has_session: bool,
    synthetic_only: bool,
) -> bool {
    // The caller still passes the view's preview state so this security gate is
    // audited at the call site. Collection preview is deliberately not a veto:
    // default disclosure makes it present for every eligible non-root plugin.
    let _ = has_preview;
    !consent.strict_consent()
        && bridge_ok
        && !fixture
        && has_owner
        && has_session
        && !synthetic_only
}

/// Classification for `open_external_url` (`NavigateToExternalWeb` / `Browser.OpenURL`).
/// Loopback HTTP UIs (such as Decky Clash `yacd` on `127.0.0.1:9090`) can be
/// routed into Aurora's embedded WebView instead of invoking an external desktop
/// browser blocked by `AURORA_ODIN_SESSION=1`, while Decky Loader (`1337`),
/// Wine Cellar (`8887`), `file://`, userinfo, traversal, and NPU paths stay
/// rejected fail-closed.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ExternalUrlTarget {
    LoopbackWebUi(String),
    ExternalBrowser(String),
    Rejected,
}

pub(super) fn classify_external_url_target(raw: &str) -> ExternalUrlTarget {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(char::is_control)
        || trimmed.contains('\\')
    {
        return ExternalUrlTarget::Rejected;
    }
    let lower_full = trimmed.to_ascii_lowercase();
    if lower_full.contains("/run/vela-npu/power") {
        return ExternalUrlTarget::Rejected;
    }
    let (is_http, rest) = if let Some(rest) = trimmed.strip_prefix("http://") {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix("https://") {
        (false, rest)
    } else {
        return ExternalUrlTarget::Rejected;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return ExternalUrlTarget::Rejected;
    }
    let path_and_more = &rest[end..];
    let path = path_and_more.split(['?', '#']).next().unwrap_or("");
    if path
        .split('/')
        .any(|seg| seg == ".." || seg.eq_ignore_ascii_case("%2e%2e"))
    {
        return ExternalUrlTarget::Rejected;
    }
    let lower_auth = authority.to_ascii_lowercase();
    let (host, port) = if let Some(after) = lower_auth.strip_prefix("[::1]") {
        match after {
            "" => ("[::1]", None),
            _ => match after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) {
                Some(p) => ("[::1]", Some(p)),
                None => return ExternalUrlTarget::Rejected,
            },
        }
    } else if let Some((h, p)) = lower_auth.rsplit_once(':') {
        match p.parse::<u16>() {
            Ok(port) => (h, Some(port)),
            Err(_) => return ExternalUrlTarget::Rejected,
        }
    } else {
        (lower_auth.as_str(), None)
    };
    if matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "0.0.0.0") && port == Some(1337) {
        return ExternalUrlTarget::Rejected;
    }
    if is_http && matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        match port {
            Some(p) if p >= 1024 && p != 1337 && p != 8887 => {
                return ExternalUrlTarget::LoopbackWebUi(trimmed.to_owned());
            }
            _ => return ExternalUrlTarget::Rejected,
        }
    }
    ExternalUrlTarget::ExternalBrowser(trimmed.to_owned())
}

/// Resolved `strictConsent` flag passed into the isolated Decky page boot
/// context. Cross-plugin `connect()` in `host.jsx` only opens when this is
/// `false`, which requires the full native `default_full_local_allow` gate
/// (including a live Loader session, document-token bridge, owner and
/// non-fixture/non-synthetic context).
pub(super) fn boot_strict_consent(full_local_allow: bool) -> bool {
    !full_local_allow
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_with_hooks(
    plugin: Plugin,
    info: Value,
    preview: Option<super::super::collection_preview::Preview>,
    fixture: bool,
    bridge_ok: bool,
    size: [u32; 2],
    actions: mpsc::Receiver<Action>,
    client: &Client,
    owner: Option<u64>,
    hooks: RuntimeHooks,
) -> R<()> {
    let projection = services::tech::ViewLease::bind(&info, owner.filter(|_| !fixture), &plugin.name);
    if !fixture {
        check_plugin_attach(&plugin.name)?;
    }
    let plugin_name = plugin.name.clone();
    let npu_locked = grants::is_npu_plugin(&plugin_name);
    let on_fault = hooks.on_fault.clone();
    let result = run_inner(
        plugin, info, preview, fixture, bridge_ok, size, actions, client, owner, hooks, projection,
    )
    .await;
    if let Err(fault) = result
        && !fixture
    {
        record_plugin_fault(&plugin_name, fault);
        if !npu_locked
            && let Some(report) = on_fault.as_ref()
        {
            match fault {
                Fault::Renderer => report(&plugin_name, false),
                Fault::Loader(loader::Failure::Timeout) => report(&plugin_name, true),
                _ => {}
            }
        }
    }
    result
}

/// Every outcome after obtaining the single frontend slot goes through this
/// gate. Take ownership exactly once and finish the WebSocket close before
/// reporting success, setup failure or renderer failure to the UI.
async fn close_owned_session<S, T, C, F>(session: &mut Option<S>, result: T, close: C) -> T
where
    C: FnOnce(S) -> F,
    F: std::future::Future<Output = ()>,
{
    if let Some(owned) = session.take() {
        close(owned).await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    plugin: Plugin,
    mut info: Value,
    preview: Option<super::super::collection_preview::Preview>,
    fixture: bool,
    bridge_ok: bool,
    size: [u32; 2],
    mut actions: mpsc::Receiver<Action>,
    client: &Client,
    owner: Option<u64>,
    hooks: RuntimeHooks,
    projection: services::tech::ViewLease,
) -> R<()> {
    let owner = owner.filter(|&id| id != 0 && !fixture);
    let npu_locked = grants::is_npu_plugin(&plugin.name);
    let has_preview = preview.is_some();
    let policy_reads = hooks.consent.policy_reads() && bridge_ok && !fixture && !has_preview;
    let copy = plugin.clone();
    let (mut bundle, mut info, grant) = tokio::task::spawn_blocking(move || {
        if !fixture {
            services::extend(&mut info);
            if let Some(view) = preview {
                view.extend(&mut info);
            }
            if !npu_locked
                && let Some(storage_dir) = default_storage_dir()
            {
                let saved = load_plugin_storage(&storage_dir, &copy.name);
                if !saved.is_empty() {
                    info["storage"] = Value::Object(saved);
                }
            }
        }
        let source = bundle::load(&copy).map_err(|_| Fault::Source)?;
        // Verify the host's own content fingerprint and native plugin identity
        // before offering or replaying any permanent permission. The page's
        // claims about its name, version or permissions are never consulted.
        let grant = if npu_locked {
            None
        } else {
            owner.and_then(|owner| {
                let fingerprint = source.grant_fingerprint()?;
                let scope = grants::scope(owner, &copy, &fingerprint)?;
                let policy_epoch = if policy_reads && info["syntheticOnly"] != true {
                    scope.policy_epoch()
                } else {
                    None
                };
                Some((fingerprint, scope, policy_epoch))
            })
        };
        Ok::<_, Fault>((source, info, grant))
    })
    .await
    .map_err(|_| Fault::Source)??;
    if client.events.is_closed() {
        return Ok(());
    }
    // Default (non-strict) product policy: only a real local view with the
    // document-token bridge, an owner and a live verified Loader session gets
    // the unconditional local-plugin allow. Evaluate this before `open`
    // because the identity parser must know whether the legacy NPU pin applies;
    // a failed open returns below and never dispatches. `has_session=true`
    // describes this view once `standard::open` succeeds.
    let full_local_allow = default_full_local_allow(
        hooks.consent,
        bridge_ok,
        fixture,
        has_preview,
        owner.is_some(),
        true,
        info["syntheticOnly"] == true,
    );
    // Probe mode never opens the Loader, even if the virtual machine happens
    // to have a process named PluginLoader or a listening loopback port.
    let mut session = if fixture {
        None
    } else {
        // open owns its bounded handshake and watches this view's revocation.
        // Do not cancel it by dropping a concurrently returned Session.
        match standard::open(&plugin, client.events.clone(), !full_local_allow).await {
            Ok(opened) => Some(opened),
            Err(_) if client.events.is_closed() => return Ok(()),
            Err(error) => return Err(Fault::Loader(error)),
        }
    };
    let full_local_allow = full_local_allow && session.is_some();
    if let Some(opened) = session.as_mut() {
        opened.set_strict_consent(!full_local_allow);
    }
    // Once the session exists, even an early closed view or a failed native
    // notification must reach the same graceful-close tail as normal Back.
    let configured = async {
        if client.events.is_closed() {
            return Ok::<_, Fault>(None);
        }
        info["name"] = json!(plugin.name);
        info["version"] = json!(plugin.version);
        info["visible"] = Value::Bool(true);
        // K09: only a verified declared plugin on a real Odin 3 session gets the
        // read-only local bridge (default on; AURORA_DECKY_LOCAL_BRIDGE=0 disables).
        let source = std::mem::take(&mut bundle.source);
        let bundle = Arc::new(bundle);
        let bridge_eligible = runtime_bridge_ok(
            bridge_ok,
            fixture,
            has_preview,
            session.is_some(),
            info["syntheticOnly"] == true,
        );
        // standard::open(&plugin) returns only after live name, version, loader type and
        // enabled state have been checked on this view's own session.
        let live_plugin = refreshed_declared_snapshot(&plugin, session.is_some());
        let bridge = local_bridge::prepare(
            live_plugin.as_ref().unwrap_or(&plugin),
            &bundle,
            &info,
            owner,
            grant.as_ref().map(|(_, scope, _)| scope),
            fixture,
            bridge_eligible,
        );
        if matches!(&bridge, Prepared::Off) && plugin.name == DECLARED_BRIDGE_PLUGIN && !fixture
            && !has_preview && info["syntheticOnly"] != true
        {
            client.post(Notice::DeclaredBridgeOff)?;
        }
        // The page's services become read-only when a declared read-only bridge
        // (Wine Cellar) is advertised; generalized loopback WS proxy does not force
        // normal plugins read-only. Publish exactly this resolved state to the native badge.
        let bridge_read_only = matches!(&bridge, Prepared::Ready(cfg) if cfg.forces_read_only());
        let power_view = !fixture && owner.is_some() && !has_preview && !bridge_read_only
            && session.as_ref().is_some_and(|s| power_view_attested(&plugin.name, s));
        super::super::context::publish_power_review(&mut info, &plugin.name, power_view);
        // This badge describes the page, not host services or persistent permissions.
        let read_only = !full_local_allow && ((npu_locked && !power_view) || bridge_read_only);
        // Independent of the action/event queues. Rendering this badge cannot alter a dispatch.
        client.view_read_only.store(read_only, Ordering::Relaxed);
        info["readOnly"] = Value::Bool(read_only);
        let shortcut_ctx = shortcuts::Context::for_view(
            owner, &plugin, fixture, !full_local_allow && (npu_locked || read_only),
        );
        let (boot_theme_css, boot_lock_screen) = read_live_theme_and_lock(&client.ctx, hooks.live_theme_css);
        // The panel snapshot may predate mounting this secondary layer. Use the
        // current presentation only; lock and all host policy remain independent.
        if hooks.live_theme_css.is_some() || !info.get("themeCss").is_some_and(Value::is_string) {
            info["themeCss"] = Value::String(boot_theme_css);
        }
        if !info.get("lockScreenActive").is_some_and(Value::is_boolean) {
            info["lockScreenActive"] = Value::Bool(boot_lock_screen);
        }
        let armada_qa = plugin.name == ARMADA_PLUGIN
            && plugin.version.as_deref() == Some("0.1.0")
            && plugin.api_version == Some(1)
            && !fixture && session.is_some() && info["syntheticOnly"] != true
            && std::env::var_os("AURORA_QA_ARMADA_DEVICE_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
            && crate::bigpicture::qa_state::qa_state_target().is_some();
        // The audited Armada renderer uses truthiness for one hardware flag,
        // and its Cancel may try to restore both modes after a failed read.
        // Scope its reply adapter and restore interlock to this native Loader
        // view. Neither authorizes calls or adds a hardware probe.
        let armada_panel_support_guard = native_armada_panel_guard(
            &plugin,
            bridge_ok,
            fixture,
            owner.is_some(),
            session.is_some(),
            info["syntheticOnly"] == true,
        );
        let emulation_shortcut_guard = native_emulation_shortcut_guard(
            &plugin,
            &bundle.sha256,
            bridge_ok,
            fixture,
            owner.is_some(),
            session.is_some(),
            info["syntheticOnly"] == true,
        );
        let armada_ui_qa = armada_qa && armada_panel_support_guard
            && plugin.loaded_version == plugin.version
            && plugin.status == super::super::inventory::Status::Loaded;
        let mut data = info.clone();
        // Never inherit these host-owned options from the plugin context.
        if let Some(obj) = data.as_object_mut() {
            obj.remove("qaFocusExport");
            obj.remove("qaArmadaDeviceTrace");
            obj.remove("qaArmadaPanelUiTrace");
            obj.remove("armadaPanelSupportGuard");
            // bridge_eligible already excludes fixtures, previews, synthetic documents
            // and views without this document's bridge or a verified Loader session.
            publish_store_shortcut_guard(obj, &plugin, &bundle.sha256, bridge_eligible, owner);
            obj.remove("armadaEmulationShortcutGuard");
            obj.insert("strictConsent".into(), Value::Bool(boot_strict_consent(full_local_allow)));
            if emulation_shortcut_guard {
                obj.insert("armadaEmulationShortcutGuard".into(), Value::Bool(true));
            }
            if armada_panel_support_guard {
                obj.insert("armadaPanelSupportGuard".into(), Value::Bool(true));
            }
            if armada_qa {
                obj.insert("qaArmadaDeviceTrace".into(), Value::Bool(true));
            }
            if armada_ui_qa {
                obj.insert("qaArmadaPanelUiTrace".into(), Value::Bool(true));
            }
            if crate::bigpicture::qa_state::qa_state_target().is_some() {
                obj.insert("qaFocusExport".into(), Value::Bool(true));
            }
        }
        data["source"] = Value::String(source);
        if let Prepared::Ready(config) = &bridge {
            data["localBridge"] = config.advertisement();
        }
        let grants = if npu_locked {
            None
        } else {
            owner.and_then(|owner_id| {
                grant.map(|(fingerprint, scope, policy_epoch)| GrantState {
                    owner: owner_id,
                    plugin: plugin.clone(),
                    bundle: Arc::clone(&bundle),
                    fingerprint,
                    scope,
                    policy_epoch: if bridge_eligible && (full_local_allow || !bridge_read_only) {
                        policy_epoch
                    } else {
                        None
                    },
                })
            })
        };
        let mut boot = json!({"action":"boot","width":size[0],"height":size[1],"data":null});
        boot["data"] = data;
        let (write, reader) = mpsc::channel(32);
        let (output, mut receive) = mpsc::channel(3);
        // The renderer drains stdout through disposal when these channels drop.
        let child = tokio::spawn(renderer::run(boot, reader, output));
        // A queued confirmation is only valid while its owning view exists.
        // Prioritize revocation even when both the loader and UI queue are ready.
        let result = tokio::select! {
            biased;
            _=client.events.closed()=>Ok(()),
            result=serve(
                &plugin,
                owner,
                fixture,
                npu_locked,
                power_view,
                session.as_ref(),
                info,
                client,
                &mut actions,
                &write,
                &mut receive,
                grants,
                bridge,
                shortcut_ctx,
                hooks,
                projection,
                armada_qa,
                armada_ui_qa,
                None,
            )=>result,
        };
        drop(write);
        drop(receive);
        Ok(Some((result, child)))
    }.await;
    let Some((result, mut child)) = close_owned_session(&mut session, configured, Session::close).await? else {
        return Ok(());
    };
    match timeout(Duration::from_secs(3), &mut child).await {
        Ok(Ok(Err(err))) => {
            tracing::warn!(plugin = %redaction::safe_log_field(&plugin.name), ?err, "decky renderer exited with error");
        }
        Ok(Err(_)) => {
            tracing::warn!(plugin = %redaction::safe_log_field(&plugin.name), "decky renderer task panicked");
        }
        Err(_) => {
            tracing::warn!(plugin = %redaction::safe_log_field(&plugin.name), "decky renderer shutdown timed out; aborting");
            child.abort();
            let _ = child.await;
        }
        Ok(Ok(Ok(()))) => {}
    }
    result
}

fn http_stream_command(
    streams: &mut LoopbackHttpStreams, ev: LoopbackStreamEvent, generation: u64,
) -> Option<Value> {
    match streams.take_event(ev, generation)? {
        LoopbackStreamEvent::Chunk { key, data } =>
            Some(renderer::http_stream_chunk_command(key.stream_id, data)),
        LoopbackStreamEvent::Closed { key, error } =>
            Some(renderer::http_stream_close_command(key.stream_id, error)),
        LoopbackStreamEvent::OpenFailed { .. } => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn teardown_view<'a>(
    fence: &mut ContextFence,
    view_gen: &ViewGen,
    calls: &mut BTreeMap<u64, CallFuture<'a>>,
    call_ids: &mut BTreeMap<u64, u64>,
    call_gens: &mut BTreeMap<u64, u64>,
    approvals: &mut Approvals,
    grant_meta: &mut BTreeMap<u64, (String, Vec<Value>, Arc<AtomicBool>)>,
    grant_ops: &mut BTreeMap<u64, Pin<Box<dyn Future<Output = GrantOp> + Send>>>,
    session_grants: &mut grants::SessionGrants,
    requests: &mut Queue,
    http_streams: &mut LoopbackHttpStreams,
    view_token: u64,
    client: &Client,
    projection: &mut services::tech::ViewLease,
) {
    projection.revoke();
    let _ = fence.close();
    view_gen.advance();
    http_streams.close_all();
    if let Some(hub) = &client.modal_hub {
        hub.retire_for_view(view_token);
    }
    calls.clear();
    call_ids.clear();
    call_gens.clear();
    let _ = approvals.cancel_all();
    for (_, (_, _, cancelled)) in std::mem::take(grant_meta) {
        cancelled.store(true, Ordering::Release);
    }
    grant_ops.clear();
    session_grants.clear();
    for rev_id in requests.clear_pending() {
        let _ = client.post(Notice::Expired(rev_id));
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve<'a>(
    plugin: &Plugin,
    owner: Option<u64>,
    fixture: bool,
    npu_locked: bool,
    mut power_view: bool,
    session: Option<&'a Session>,
    mut info: Value,
    client: &Client,
    actions: &mut mpsc::Receiver<Action>,
    write: &mpsc::Sender<Value>,
    receive: &mut mpsc::Receiver<renderer::Event>,
    mut grants: Option<GrantState>,
    bridge: Prepared,
    shortcut_ctx: Option<shortcuts::Context>,
    hooks: RuntimeHooks,
    projection: services::tech::ViewLease,
    armada_qa: bool,
    armada_ui_qa: bool,
    live_sync_tick: Option<LiveSyncTick>,
) -> R<()> {
    let plugin_name = plugin.name.as_str();
    // Default (non-strict) full local allow. The runtime set
    // `Session::strict_consent = false` only after the document-token bridge,
    // owner and live verified Loader session gates all passed.
    let allow_all = session.is_some_and(|s| s.default_full_allow());
    let clash_status_view = plugin_name == redaction::CLASH_PLUGIN
        && plugin.version.as_deref() == Some("1.3.4") && plugin.api_version == Some(1);
    // K09 bridge manager: one per plugin view. `bridge_cmd` drives it and
    // `bridge_out` carries page events, native status and authorization sheets
    // back through the same serve loop (one writer for the page channel).
    let (mut bridge_cmd, mut bridge_out, mut bridge_task) = match bridge {
        Prepared::Ready(config) => {
            let (cmd_tx, cmd_rx) = mpsc::channel(32);
            let (out_tx, out_rx) = mpsc::channel(32);
            let task = local_bridge::start(config, client.events.clone(), cmd_rx, out_tx);
            (Some(cmd_tx), Some(out_rx), Some(AbortOnDrop(task)))
        }
        Prepared::Unavailable => {
            let _ = client.post(Notice::Bridge(BridgeStatus::Unavailable));
            (None, None, None)
        }
        Prepared::Off => (None, None, None),
    };
    let mut bridge_view = BridgeViewState {
        alive: bridge_out.is_some(),
        retire_notice_pending: false,
    };
    let mut bridge_status: Option<BridgeStatus> = None;
    let view_gen = ViewGen::new();
    let mut fence = ContextFence::with_owner(&info, owner);
    let mut report_since_ms = clock_ms();
    let mut calls: BTreeMap<u64, CallFuture<'a>> = BTreeMap::new();
    let mut active_install_prompt: Option<
        Pin<Box<dyn Future<Output = Result<standard::InstallDecisionReceipt, loader::Failure>> + Send + 'a>>,
    > = None;
    // Drop native authorization before dropping its receivers on early exits.
    let mut projection = projection;
    let mut call_ids: BTreeMap<u64, u64> = BTreeMap::new();
    let mut call_gens: BTreeMap<u64, u64> = BTreeMap::new();
    let mut collection_sync_appids: BTreeMap<u64, Vec<u32>> = BTreeMap::new();
    let mut native_collection_replies = BTreeSet::<u64>::new();
    let mut next_call = 0_u64;
    let mut approvals = Approvals::default();
    let mut grant_ops: BTreeMap<u64, Pin<Box<dyn Future<Output = GrantOp> + Send>>> = BTreeMap::new();
    let mut grant_meta: BTreeMap<u64, (String, Vec<Value>, Arc<AtomicBool>)> = BTreeMap::new();
    let mut session_grants = grants::SessionGrants::new();
    let mut session_tickets = BTreeSet::<u64>::new();
    let mut requests = Queue::default();
    let mut start = Instant::now() + renderer::mount_timeout();
    let mut entry_waited = false;
    let mut mounted = false;
    // The boot view starts visible. This state changes only after the
    // corresponding sanitized visibility packet is forwarded successfully.
    let mut page_visible = true;
    let mut painted = false;
    let mut healthy_since = None;
    let mut health_reported = false;
    let mut warnings = 0_u8;
    let mut storage_tx: Option<mpsc::Sender<Value>> = None;
    let view_token = NEXT_VIEW_TOKEN.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
        |token| token.checked_add(1)).map_err(|_| Fault::Renderer)?;
    if let Some(hub) = &client.modal_hub {
        // The original native Host may already have been retired while
        // startup awaited; a failed bind cannot authorize any later modal.
        let _ = hub.bind_view(view_token);
    }
    let _modal_lease = ModalLease(client.modal_hub.clone(), view_token);
    let qa_focus = crate::bigpicture::qa_state::QaDeckyLease::begin(view_token,plugin_name);
    // Passive P09b.07 QA on the exact audited Vela view only. The observer is
    // installed on the same session as the native receiver, never the page.
    // Capture is neither a request to update nor a proof of begin ownership.
    let install_prompt_enabled = !fixture
        && info["syntheticOnly"] != true
        && info["lockScreenActive"] != true
        && owner.is_some_and(|id| id != 0)
        && plugin_name == "Vela"
        && plugin.version.as_deref() == Some("0.25.1")
        && plugin.loaded_version == plugin.version
        && plugin.api_version == Some(1)
        && std::env::var_os("AURORA_QA_P09B07_PROMPT_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
        && crate::bigpicture::qa_state::qa_state_target().is_some();
    let mut install_prompt_qa = if install_prompt_enabled {
        session.and_then(|s| InstallPromptQa::begin(s, view_token, fence.generation()))
    } else {
        None
    };
    let mut armada_trace = armada_qa.then(|| ArmadaQaTrace {
        view: view_token, count: 0, seq: 0, pending: BTreeMap::new(), ui: None,
        ui_enabled: armada_ui_qa,
    });
    let mut http_streams = LoopbackHttpStreams::new();
    let (http_stream_tx, mut http_stream_rx) = mpsc::channel::<LoopbackStreamEvent>(64);
    let mut last_theme_css = info["themeCss"].as_str().unwrap_or_default().to_owned();
    let mut last_lock_screen = info["lockScreenActive"].as_bool().unwrap_or(false);
    let mut live_sync_tick = live_sync_tick.unwrap_or_else(LiveSyncTick::realtime);
    loop {
        if client.events.is_closed() {
            teardown_view(
                &mut fence,
                &view_gen,
                &mut calls,
                &mut call_ids,
                &mut call_gens,
                &mut approvals,
                &mut grant_meta,
                &mut grant_ops,
                &mut session_grants,
                &mut requests,
                &mut http_streams,
                view_token,
                client,
                &mut projection,
            );
            return Ok(());
        }
        // A renderer that paints once and immediately crashes is not healthy:
        // preserve its escalating backoff until at least one quiet window.
        if !fixture && mounted && painted && !health_reported
            && healthy_since.get_or_insert_with(Instant::now).elapsed() >= FAULT_BACKOFF_MAX
        {
            record_plugin_healthy(plugin_name);
            health_reported = true;
        }
        // Dispatch confirmed approvals strictly in decision order. A later
        // approval waits while an earlier one is still saving, never overtakes it.
        session_tickets.retain(|id| approvals.by_id.contains_key(id));
        while calls.len() < PENDING {
            let Some((req, approval)) = approvals.take_ready() else {
                break;
            };
            if session_tickets.remove(&req.id)
                && (requests.is_denied(&req.method, &req.args)
                    || !grants.as_ref().is_some_and(|g| g.trusted_now(&req, &session_grants))
                    || !can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked))
            {
                reply(write, req.id, Err(t!("Not approved"))).await?;
                continue;
            }
            match req.target {
                RequestTarget::Loader
                | RequestTarget::LoaderLegacy
                | RequestTarget::CrossPlugin { .. } => {
                    if let Some(s) = session {
                        next_call += 1;
                        call_ids.insert(req.id, next_call);
                        call_gens.insert(next_call, fence.generation());
                        calls.insert(next_call, rpc(s, req, approval, plugin, &info));
                    } else {
                        reply(write, req.id, Err(t!("Not approved"))).await?;
                    }
                }
                RequestTarget::HostService {
                    service_method,
                    service_args,
                } => {
                    if let Some(dispatch) = hooks.service_dispatch.as_ref()
                        && let Some(fut) = dispatch(&service_method, &service_args)
                    {
                        next_call += 1;
                        call_ids.insert(req.id, next_call);
                        call_gens.insert(next_call, fence.generation());
                        let req_id = req.id;
                        calls.insert(
                            next_call,
                            Box::pin(async move { (req_id, fut.await.map_err(CallError::Service)) }),
                        );
                    } else {
                        reply(write, req.id, Err(t!("Aurora service unavailable"))).await?;
                    }
                }
                RequestTarget::Shortcut(op) => {
                    if let Some(ctx) = shortcut_ctx.clone() {
                        next_call += 1;
                        call_ids.insert(req.id, next_call);
                        call_gens.insert(next_call, fence.generation());
                        calls.insert(next_call, run_shortcut_op(ctx, req.id, op));
                    } else {
                        reply(write, req.id, Err(t!("Aurora service unavailable"))).await?;
                    }
                }
            }
        }
        let first = requests.pending.first_key_value().map(|(id, w)| (*id, w.until));
        let deadline = first.map_or(start, |(_, d)| d);
        // Process a cancellation already in the bounded renderer queue before
        // polling a newly approved RPC for the first time.
        let can_dispatch = receive.is_empty();
        tokio::select! {
            biased;
            _=client.events.closed()=>{
                teardown_view(
                    &mut fence,
                    &view_gen,
                    &mut calls,
                    &mut call_ids,
                    &mut call_gens,
                    &mut approvals,
                    &mut grant_meta,
                    &mut grant_ops,
                    &mut session_grants,
                    &mut requests,
                    &mut http_streams,
                    view_token,
                    client,
                    &mut projection,
                );
                return Ok(());
            }
            _=sleep_until(start.into()), if !mounted||!painted=>{
                teardown_view(
                    &mut fence,
                    &view_gen,
                    &mut calls,
                    &mut call_ids,
                    &mut call_gens,
                    &mut approvals,
                    &mut grant_meta,
                    &mut grant_ops,
                    &mut session_grants,
                    &mut requests,
                    &mut http_streams,
                    view_token,
                    client,
                    &mut projection,
                );
                return Err(Fault::Renderer);
            }
            _=sleep_until(deadline.into()), if first.is_some()=>{
                if let Some((id,_))=first{
                    requests.pending.remove(&id);
                    client.post(Notice::Expired(id))?;
                    reply(write,id,Err(t!("Confirmation timed out"))).await?;
                }
            }
            _ = bridge_view.post_retirement(client), if bridge_view.retire_notice_pending => {}
            action=actions.recv()=>{
                match action{
                    None=>{
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        return Ok(());
                    }
                    Some(Action::Page(mut value))=>{
                        if let Some(transition) = projection.native_context_transition(|| fence.apply_page_transition(&value)) {
                            // No observation sampled under the old context may
                            // be labeled with the new generation. Reopen a fresh
                            // verified view to arm again.
                            if let Some(mut trace) = install_prompt_qa.take() {
                                trace.retire("context_changed");
                            }
                            report_since_ms = clock_ms();
                            if let Some(lease)=&qa_focus {lease.publish_qa_decky_focus_update(None,None);}
                            if let Some(trace) = armada_trace.as_mut() { trace.clear_context(); }
                            // D03: running game, detail-page game, or signed-in
                            // account changed. Immediately drop stale
                            // subscriptions, pending reviews, queued approvals,
                            // grant ops, and in-flight RPC futures before
                            // forwarding the sanitized context update to the page.
                            view_gen.advance();
                            // Any application/account context transition retires
                            // its streams before the update can be observed.
                            // Internal instance receipts still deliver their
                            // terminal, but never forward old context chunks.
                            http_streams.close_all();
                            session_grants.clear();
                            native_collection_replies.clear();
                            if transition.account_changed {
                                projection.revoke();
                                // A new owner requires fresh native disclosure, not a
                                // projection or marker inherited from the old account.
                                let disclosed = info.get("accountScope").is_some() || info.get("auroraNativeReview").is_some();
                                if let Some(obj) = info.as_object_mut() {
                                    for field in ["collections", "accountScope", "auroraNativeReview"] { obj.remove(field); }
                                }
                                if disclosed && let Some(obj) = value.get_mut("data").and_then(Value::as_object_mut) {
                                    // Explicit tombstones: JS may merge updates into its old snapshot.
                                    obj.insert("collections".into(), json!([]));
                                    obj.insert("accountScope".into(), Value::Null);
                                    obj.insert("auroraNativeReview".into(), Value::Null);
                                }
                                retire_bridge(None, &mut bridge_cmd, &mut bridge_out, &mut bridge_task, &mut bridge_view);
                                power_view = false;
                                super::super::context::publish_power_review(&mut info, plugin_name, false);
                                if let Some(data) = value.get_mut("data").filter(|v| v.is_object()) {
                                    super::super::context::publish_power_review(data, plugin_name, false);
                                    if npu_locked { data["readOnly"] = Value::Bool(true); }
                                }
                                if npu_locked { client.view_read_only.store(true, Ordering::Relaxed); }
                                if let Some(hub) = client.modal_hub.clone() {
                                    hub.cancel_for_view(view_token);
                                }
                                invalidate_grants(&mut grants, &view_gen);
                                if let Some(dst) = info.as_object_mut() {
                                    dst.remove("apps");
                                    dst.remove("account");
                                    dst.insert("game".to_owned(), Value::Null);
                                    dst.insert("viewedAppId".to_owned(), Value::Null);
                                    dst.insert("runtime".to_owned(), json!({"running": false}));
                                }
                                if let Some(src) = value.get_mut("data").and_then(Value::as_object_mut) {
                                    src.insert("account".to_owned(), Value::Null);
                                }
                            }
                            if let (Some(dst), Some(src)) =
                                (info.as_object_mut(), value.get("data").and_then(Value::as_object))
                            {
                                for key in ["game", "viewedAppId", "runtime"] {
                                    if let Some(val) = src.get(key) {
                                        dst.insert(key.to_owned(), val.clone());
                                    }
                                }
                                if fence.target().running == Some(false) {
                                    dst.insert("game".to_owned(), Value::Null);
                                }
                                if let Some(running) = fence.target().running {
                                    dst.insert("runtime".to_owned(), json!({"running": running}));
                                }
                            }
                            if let Some(tx) = &bridge_cmd {
                                let _ = tx.try_send(BridgeCommand::UpdateRuntime {
                                    runtime: info.get("runtime").cloned(),
                                    game: info.get("game").cloned(),
                                });
                            }
                            for sub_id in transition.dropped_subs {
                                retire_bridge(Some(sub_id), &mut bridge_cmd, &mut bridge_out, &mut bridge_task, &mut bridge_view);
                                send(
                                    write,
                                    json!({"action":"bridge","data":{"id":sub_id,"event":"close","code":1000,"clean":true}}),
                                )
                                .await?;
                            }
                            let mut invalidated_ids: Vec<u64> = std::mem::take(&mut call_ids).into_keys().collect();
                            calls.clear();
                            call_gens.clear();
                            collection_sync_appids.clear();
                            let expired_reviews =
                                requests.on_context_change(fence.generation(), transition.account_changed);
                            for rev_id in &expired_reviews {
                                client.post(Notice::Expired(*rev_id))?;
                            }
                            invalidated_ids.extend(expired_reviews);
                            invalidated_ids.extend(approvals.on_context_change(fence.generation()));
                            for (op_id, (_, _, cancelled)) in std::mem::take(&mut grant_meta) {
                                cancelled.store(true, Ordering::Release);
                                invalidated_ids.push(op_id);
                            }
                            grant_ops.clear();
                            invalidated_ids.sort_unstable();
                            invalidated_ids.dedup();
                            for req_id in invalidated_ids {
                                if client.events.is_closed() {
                                    let _ = fence.close();
                                    return Ok(());
                                }
                                reply(write, req_id, Err("Context changed")).await?;
                            }
                        }
                        if value.get("action").and_then(Value::as_str) == Some("update")
                            && let (Some(dst), Some(src)) =
                                (info.as_object_mut(), value.get("data").and_then(Value::as_object))
                        {
                            for key in [
                                "plugins",
                                "batteryState",
                                "networkState",
                                "displayState",
                                "audioState",
                                "perfState",
                                "systemInfo",
                                "downloads",
                                "downloadsPaused",
                                "settings",
                                "MainRunningApp",
                                "RunningApps",
                                "language",
                            ] {
                                if let Some(val) = src.get(key) {
                                    dst.insert(key.to_owned(), val.clone());
                                }
                            }
                        }
                        sanitize_page_action(&mut value);
                        let forwarded_visibility =
                            if value.get("action").and_then(Value::as_str) == Some("visible") {
                                value.get("data").and_then(Value::as_bool)
                            } else {
                                None
                            };
                        if mounted && forwarded_visibility == Some(true) {
                            // Refresh the latest theme before showing, even
                            // when the previous visibility was false.
                            sync_live_theme_and_lock(
                                client,
                                hooks.live_theme_css,
                                true,
                                &mut last_theme_css,
                                &mut last_lock_screen,
                                &mut projection,
                                view_token,
                                &mut install_prompt_qa,
                                fence.closed,
                                write,
                            )
                            .await?;
                        }
                        send(write,value).await?;
                        if let Some(visible) = forwarded_visibility {
                            page_visible = visible;
                        }
                    }
                    Some(native @ Action::Decide(id,allow))=>{
                        if client.events.is_closed(){return Ok(())}
                        if id == local_bridge::REVIEW_ID {
                            if let Some(tx)=&bridge_cmd { let _=tx.try_send(BridgeCommand::Decide{allow}); }
                        } else if allow {
                            if let Some((req,approval))=requests.decide(id,true,Instant::now()){
                                if let Some(a @ Approval::Confirmed(seq))=approval{
                                    let ready = match &req.target {
                                        RequestTarget::Loader
                                        | RequestTarget::LoaderLegacy
                                        | RequestTarget::CrossPlugin { .. } => session.is_some(),
                                        RequestTarget::HostService { .. } => hooks.service_dispatch.is_some(),
                                        RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
                                    };
                                    if ready {
                                        // Allow once means exactly this request, never a
                                        // session grant and never a batch of similar requests.
                                        let a = if reviewed_armada_initial(plugin, &req)
                                            || explicit_power_decision(&native, &req, power_view,
                                            || session.is_some_and(|s| per_request_power(plugin_name, &req, s))) {
                                            Approval::ExplicitConfirm(seq)
                                        } else { a };
                                        approvals.start(req.id,seq,req,a);
                                    }else{
                                        approvals.skip(seq);
                                        reply(write,id,Err(t!("Not approved"))).await?;
                                    }
                                }else{
                                    reply(write,id,Err(t!("Not approved"))).await?;
                                }
                            }
                        } else if let Some((req,_))=requests.decide(id,false,Instant::now()){
                            session_grants.clear();
                            // Do not revive tickets from an older grant, even on re-approval.
                            for ticket in std::mem::take(&mut session_tickets) {
                                if approvals.by_id.contains_key(&ticket) {
                                    approvals.cancel_id(ticket);
                                    reply(write, ticket, Err(t!("Not approved"))).await?;
                                }
                            }
                            // Explicit denial suppresses identical requests in this
                            // view and cancels anything identical still waiting to
                            // dispatch (queued approvals, grant checks, saves).
                            // P01b.08: Cancelling an update/upgrade confirmation
                            // also cancels all pending/queued upgrade RPCs so zero
                            // upgrade calls remain pending.
                            let is_upgrade = redaction::is_update_or_upgrade_method(&req.method);
                            let mut duplicates=requests.deny(&req.method,&req.args);
                            let mut reply_ids=approvals.cancel_matching(&req.method,&req.args);
                            if is_upgrade {
                                duplicates.extend(requests.cancel_upgrade_pending());
                                duplicates.sort_unstable();
                                duplicates.dedup();
                                reply_ids.extend(approvals.cancel_upgrade_pending());
                            }
                            let op_keys: Vec<u64>=grant_meta
                                .iter()
                                .filter(|(_,(m,a,_))| {
                                    (m==&req.method && a.as_slice()==req.args.as_slice())
                                        || (is_upgrade && redaction::is_update_or_upgrade_method(m))
                                })
                                .map(|(&op_id,_)| op_id)
                                .collect();
                            for op_id in op_keys{
                                if let Some((_,_,cancelled))=grant_meta.remove(&op_id){
                                    cancelled.store(true,Ordering::Release);
                                }
                                grant_ops.remove(&op_id);
                                approvals.cancel_id(op_id);
                                if !reply_ids.contains(&op_id){reply_ids.push(op_id);}
                            }
                            if is_upgrade {
                                for &rid in &reply_ids {
                                    if let Some(seq) = call_ids.remove(&rid) {
                                        calls.remove(&seq);
                                        call_gens.remove(&seq);
                                    }
                                }
                            }
                            reply_ids.sort_unstable();
                            reply_ids.dedup();
                            // A concurrent Always allow for the same request may
                            // already have committed. Explicit denial must win, so
                            // commit the cleanup revocation before acknowledging
                            // the denial; a save still in flight has already been
                            // cancelled and cannot recreate the record afterwards.
                            let mut cleanup_error=false;
                            if let Some(grant)=grants.clone(){
                                let (method,args)=(req.method.clone(),req.args.clone());
                                let outcome=revoke_saved(&grant,&method,&args).await;
                                if is_cleanup_failure(outcome){
                                    cleanup_error=true;
                                    invalidate_grants(&mut grants,&view_gen);
                                }
                            }
                            // A failed forward barrier or failed cleanup must not
                            // leave a reusable grant behind. Disable persistent
                            // grants for this view and tell the user.
                            if cleanup_error && !client.events.is_closed(){
                                let _=client.post(Notice::SaveFailed(id));
                            }
                            reply(write,id,Err(t!("Not approved"))).await?;
                            for rid in reply_ids{
                                if rid!=id{reply(write,rid,Err(t!("Not approved"))).await?;}
                            }
                            for dup_id in duplicates{
                                client.post(Notice::Expired(dup_id))?;
                                reply(write,dup_id,Err(t!("Not approved"))).await?;
                            }
                        }
                    }
                    Some(Action::Remember(id))=>{
                        if client.events.is_closed(){return Ok(())}
                        if id == local_bridge::REVIEW_ID {
                            if let Some(tx)=&bridge_cmd { let _=tx.try_send(BridgeCommand::Remember); }
                        } else if let Some((req,fresh))=requests.take_remember(id,Instant::now()){
                            let Some((deadline,persistent,basis))=fresh else{
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            };
                            if !persistent{
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            }
                            let Some(basis)=basis else{
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            };
                            let Some(grant)=grants.clone() else{
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            };
                            let target_ready = match &req.target {
                                RequestTarget::Loader | RequestTarget::LoaderLegacy => session.is_some(),
                                RequestTarget::CrossPlugin { .. } | RequestTarget::HostService { .. } => false,
                                RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
                            };
                            if !target_ready {
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            }
                            if !can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked)
                                || reviewable(&req.args).is_none()
                                || requests.is_denied(&req.method,&req.args)
                                || !grant.scope.bindable(&req.method,&req.args)
                            {
                                reply(write,id,Err(t!("Not approved"))).await?;
                                continue;
                            }
                            if calls.len()+approvals.pending_len()>=PENDING{
                                reply(write,id,Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let (seq,approval)=requests.next_approval();
                            approvals.reserve(id,seq);
                            let cancelled=Arc::new(AtomicBool::new(false));
                            let token=SaveToken{
                                until:deadline,
                                events:client.events.clone(),
                                generation:view_gen.shared(),
                                expected_gen:view_gen.active(),
                                cancelled:Arc::clone(&cancelled),
                            };
                            grant_meta.insert(id,(req.method.clone(),req.args.clone(),cancelled));
                            grant_ops.insert(id,save_grant(grant,req,approval,seq,token,basis,deadline));
                        }
                    }
                    Some(Action::TrustSession(id))=>{
                        if client.events.is_closed(){return Ok(())}
                        if npu_locked || id == local_bridge::REVIEW_ID {
                            if let Some((req,_))=requests.decide(id,false,Instant::now()){
                                reply(write,req.id,Err(t!("Not approved"))).await?;
                            }
                            continue;
                        }
                        if let Some((req,approval))=requests.decide(id,true,Instant::now()){
                            if let Some(a @ Approval::Confirmed(seq))=approval{
                                if matches!(req.target, RequestTarget::Loader | RequestTarget::LoaderLegacy)
                                    && session.is_some()
                                {
                                    let grant = grants.as_ref().filter(|g| g.session_candidate(&req));
                                    if calls.len() + approvals.pending_len() >= PENDING {
                                        approvals.skip(seq);
                                        reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                        continue;
                                    }
                                    let trusted = grant.is_some_and(|g| {
                                        can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked)
                                            && !requests.is_denied(&req.method, &req.args)
                                            && g.plugin.api_version.is_some_and(|api| {
                                                g.bundle.grant_fingerprint().is_some_and(|live| live == g.fingerprint
                                                    && session_grants.approve_plugin_session(&g.scope, &g.plugin, &live, api))
                                            })
                                    });
                                    if !trusted {
                                        approvals.skip(seq);
                                        reply(write, id, Err(t!("Not approved"))).await?;
                                        continue;
                                    }
                                    session_tickets.insert(req.id);
                                    approvals.start(req.id,seq,req,a);
                                    let candidates = requests.session_candidates(|r| grant.is_some_and(|g|
                                        g.session_candidate(r)
                                            && can_dispatch_confirm(r, session, shortcut_ctx.as_ref(), npu_locked)));
                                    for candidate in candidates {
                                        let Some((next, approval)) = requests.decide(candidate, true, Instant::now()) else { continue };
                                        client.post(Notice::Expired(candidate))?;
                                        if let Some(ticket @ Approval::Confirmed(n)) = approval {
                                            if calls.len() + approvals.pending_len() < PENDING {
                                                session_tickets.insert(candidate);
                                                approvals.start(candidate, n, next, ticket);
                                                continue;
                                            }
                                            approvals.skip(n);
                                        }
                                        reply(write, candidate, Err(t!("Not approved"))).await?;
                                    }
                                } else {
                                    approvals.skip(seq);
                                    reply(write,id,Err(t!("Not approved"))).await?;
                                }
                            } else {
                                reply(write,id,Err(t!("Not approved"))).await?;
                            }
                        }
                    }
                    Some(Action::SyncLiveTheme)=>{
                        if client.events.is_closed(){return Ok(())}
                        if mounted {
                            sync_live_theme_and_lock(
                                client,
                                hooks.live_theme_css,
                                page_visible,
                                &mut last_theme_css,
                                &mut last_lock_screen,
                                &mut projection,
                                view_token,
                                &mut install_prompt_qa,
                                fence.closed,
                                write,
                            )
                            .await?;
                        }
                    }
                }
            }
            event=receive.recv()=>{
                let Some(event) = event else {
                    teardown_view(
                        &mut fence,
                        &view_gen,
                        &mut calls,
                        &mut call_ids,
                        &mut call_gens,
                        &mut approvals,
                        &mut grant_meta,
                        &mut grant_ops,
                        &mut session_grants,
                        &mut requests,
                        &mut http_streams,
                        view_token,
                        client,
                        &mut projection,
                    );
                    return Err(Fault::Renderer);
                };
                let mut msg=match event{
                    renderer::Event::Frame(frame)=>{
                        {
                            let mut mailbox=client.frames.lock().map_err(|_|Fault::Renderer)?;
                            if mailbox.as_ref().is_none_or(|latest| frame.visibility_epoch >= latest.visibility_epoch) {
                                *mailbox=Some(frame);
                            }
                        }
                        painted=true;
                        client.ctx.request_repaint();
                        continue;
                    }
                    renderer::Event::Message(value)=>value,
                };
                match msg["type"].as_str(){
                    Some("mounted") if !mounted=>{
                        mounted=true;
                        if msg["alwaysRender"].as_bool() == Some(true) {
                            let _ = client.post(Notice::AlwaysRender(true));
                        }
                        sync_live_theme_and_lock(
                            client,
                            hooks.live_theme_css,
                            page_visible,
                            &mut last_theme_css,
                            &mut last_lock_screen,
                            &mut projection,
                            view_token,
                            &mut install_prompt_qa,
                            fence.closed,
                            write,
                        )
                        .await?;
                    }
                    Some("back"|"close")=>{
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        client.post(Notice::Back)?;
                        return Ok(())
                    }
                    Some("warning")=>{
                        // QA packets are never visible warnings, even if the feature is off.
                        if msg.get("code").and_then(Value::as_str)==Some("qa_focus") {
                            if let Some(lease)=&qa_focus {
                                lease.publish_qa_decky_focus_update(msg.get("activeText").and_then(Value::as_str),
                                    msg.get("activeTab").and_then(Value::as_str));
                                client.ctx.request_repaint();
                            }
                            continue;
                        }
                        if msg["code"] == "qa_armada_device_result" {
                            if let Some(trace) = armada_trace.as_mut() {
                                trace.renderer_result(&msg, fence.generation());
                            }
                            continue;
                        }
                        if msg["code"] == "qa_armada_panel_ui" {
                            if let Some(trace) = armada_trace.as_mut() {
                                trace.ui_result(&msg, fence.generation());
                            }
                            continue;
                        }
                        let socket=msg["code"]=="socket_unavailable";
                        let flag=if socket{1}else{2};
                        if warnings & flag==0{
                            warnings|=flag;
                            let code = msg.get("code").and_then(Value::as_str).filter(|s| {
                                s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                            });
                            tracing::debug!(
                                target: "aurora-decky-host",
                                plugin = plugin_name,
                                socket,
                                code = code.unwrap_or("runtime_warning"),
                                "Decky plugin view latched warning banner"
                            );
                            client.post(Notice::Warning(socket))?;
                        }
                    }
                    Some("keyboard")=>client.post(Notice::Keyboard(msg))?,
                    Some("bridge_open")=>{
                        let id=msg["id"].as_u64().filter(|id| *id>0 && *id<=MAX_ID);
                        let url=msg["url"].as_str().filter(|url| !url.is_empty() && url.len()<=256).map(str::to_owned);
                        if let (Some(id),Some(url))=(id,url){
                            let raw_clash = !allow_all && plugin_name == redaction::CLASH_PLUGIN;
                            let sent=!raw_clash && bridge_cmd.as_ref().is_some_and(|tx| tx.try_send(BridgeCommand::Open{id,url}).is_ok());
                            if sent{
                                let _ = fence.subscribe(id);
                            }else{
                                send(write,json!({"action":"bridge","data":{"id":id,"event":"close","code":1006,"clean":false}})).await?;
                            }
                        }
                    }
                    Some("bridge_send")=>{
                        if let (Some(id),Some(data))=(msg["id"].as_u64(),msg["data"].as_str()){
                            if fence.has_subscription(id) {
                                if let Some(tx)=&bridge_cmd{let _=tx.try_send(BridgeCommand::Send{id,data:data.to_owned()});}
                            }
                        }
                    }
                    Some("bridge_close")=>{
                        if let Some(id)=msg["id"].as_u64(){
                            fence.unsubscribe(id);
                            retire_bridge(Some(id), &mut bridge_cmd, &mut bridge_out, &mut bridge_task, &mut bridge_view);
                        }
                    }
                    Some("cancel")=>{
                        let was_pending = msg["id"].as_u64().is_some_and(|id| requests.pending.contains_key(&id));
                        let id=requests.cancel(&msg)?;
                        collection_sync_appids.remove(&id);
                        if native_collection_replies.remove(&id) { projection.cancel_native(Some(id)); }
                        let issued = call_ids.remove(&id);
                        if let Some(seq)=issued{
                            calls.remove(&seq);
                            call_gens.remove(&seq);
                        }
                        if let Some((_,_,cancelled))=grant_meta.remove(&id){
                            cancelled.store(true,Ordering::Release);
                        }
                        let checking = grant_ops.remove(&id).is_some();
                        let queued = approvals.cancel_id(id);
                        if plugin_name == LSFG_PLUGIN {
                            if issued.is_some() {
                                reply(write,id,Err(t!("Request cancelled after dispatch. Check the result before retrying."))).await?;
                            } else if was_pending || checking || queued {
                                reply(write,id,Err(t!("Edit cancelled. No changes were sent."))).await?;
                            }
                        }
                        client.post(Notice::Expired(id))?;
                    }
                    Some("service")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?;
                        if !allow_all && guarded_rpc(method, std::slice::from_ref(&msg["args"]), &info) {
                            reply(write,id,Err(t!("Permission denied"))).await?;
                            continue;
                        }
                        if !matches!(
                            method,
                            "collection_sync_local"
                                | "collection_remove_apps"
                                | "collection_delete_local"
                        ) {
                            if let Some(value) = services::answer(&info, method, &msg["args"]) {
                                if client.events.is_closed() {
                                    return Ok(());
                                }
                                reply(write, id, Ok(value)).await?;
                                continue;
                            }
                        }
                        if !allow_all && services::tech::is_plugin(plugin_name) && matches!(method,
                            "collection_sync_local" | "collection_remove_apps" | "collection_delete_local")
                        {
                            // Dedicated path only. Never fall through to the
                            // generic name-only Tech confirmation.
                            if fixture || (!allow_all && (npu_locked || last_lock_screen))
                                || calls.len() >= PENDING
                            {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(rx) = projection.stage_native(
                                &info, method, &msg["args"], id, fence.generation(),
                                fence.owner, plugin.version.as_deref(),
                            ) else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            native_collection_replies.insert(id);
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(next_call, Box::pin(async move {
                                // Expiry is serialized with confirmation in
                                // ViewLease, not a receiver-only async timeout.
                                (id, rx.await.map_err(|_| CallError::Service(t!("Not approved"))))
                            }));
                            continue;
                        }
                        if method == "open_file_picker" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let req = match services::parse_host_action(method, &msg["args"]) {
                                Ok(services::HostServiceAction::OpenFilePicker(req)) => req,
                                Err(services::ServiceError::ForbiddenTarget) => {
                                    reply(write, id, Err(t!("Permission denied"))).await?;
                                    continue;
                                }
                                _ => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = hub.request(
                                view_token,
                                native_modal::NativeModalKind::FilePicker {
                                    plugin_name: plugin_name.to_owned(),
                                    req,
                                    picker: Default::default(),
                                },
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let outcome = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::FilePicked { path, realpath })) => {
                                            Ok(json!({ "path": path, "realpath": realpath }))
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, outcome)
                                }),
                            );
                            continue;
                        }
                        if method == "loopback_fetch" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Loopback daemon request blocked by safety policy."))).await?;
                                continue;
                            }
                            let req = match parse_loopback_http_request(&msg["args"]) {
                                Ok(req) => req,
                                Err(err) => {
                                    reply(write, id, Err(err)).await?;
                                    continue;
                                }
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let clash_path = if !allow_all && plugin_name == redaction::CLASH_PLUGIN {
                                let Some(path) = clash_http_path(&req).filter(|_| clash_status_view && session.is_some()) else {
                                    reply(write,id,Err(t!("Permission denied"))).await?;
                                    continue;
                                };
                                Some(path)
                            } else { None };
                            let fetch_plugin = plugin_name.to_owned();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = LoopbackHttpStreams::execute_oneshot_for_plugin(
                                        &fetch_plugin,
                                        &req,
                                    )
                                        .await
                                        .map_err(|err| {
                                            tracing::debug!(
                                                code = err.redacted_code(),
                                                "decky loopback_fetch blocked"
                                            );
                                            CallError::Service(t!("Loopback daemon request blocked by safety policy."))
                                        }).and_then(|resp| {
                                            if let Some(path) = clash_path {
                                                if !(200..300).contains(&resp.status) { return Err(CallError::Service(t!("Aurora service unavailable"))); }
                                                let raw: Value = serde_json::from_str(&resp.body)
                                                    .map_err(|_| CallError::Service(t!("Aurora service unavailable")))?;
                                                let safe = redaction::project_clash_response(&path,&raw);
                                                if safe.is_null() { return Err(CallError::Service(t!("Aurora service unavailable"))); }
                                                Ok(json!({"status":resp.status,"statusText":"OK","headers":{"content-type":"application/json"},
                                                    "body":safe.to_string()}))
                                            } else {
                                                Ok(json!({"status":resp.status,"statusText":resp.status_text,
                                                    "headers":loopback_headers_json(&resp.headers),"body":resp.body}))
                                            }
                                        });
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "loopback_stream_open" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Loopback daemon request blocked by safety policy."))).await?;
                                continue;
                            }
                            let Some(stream_id) = msg["args"]["streamId"]
                                .as_u64()
                                .filter(|&sid| sid > 0 && sid <= MAX_ID)
                            else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let req = match parse_loopback_http_request(&msg["args"]) {
                                Ok(req) => req,
                                Err(err) => {
                                    reply(write, id, Err(err)).await?;
                                    continue;
                                }
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            // NDJSON chunks have no validated whole-object boundary here.
                            if !allow_all && plugin_name == redaction::CLASH_PLUGIN {
                                reply(write,id,Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let ready_rx = match http_streams.spawn_open_stream(
                                plugin_name,
                                stream_id,
                                fence.generation(),
                                req,
                                http_stream_tx.clone(),
                            ) {
                                Ok(rx) => rx,
                                Err(err) => {
                                    tracing::debug!(
                                        code = err.redacted_code(),
                                        "decky loopback_stream_open blocked"
                                    );
                                    reply(write, id, Err(t!("Loopback daemon request blocked by safety policy.")))
                                        .await?;
                                    continue;
                                }
                            };
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match ready_rx.await {
                                        Ok(Ok(resp)) => Ok(json!({
                                            "status": resp.status,
                                            "statusText": resp.status_text,
                                            "headers": loopback_headers_json(&resp.headers),
                                        })),
                                        Ok(Err(err)) => {
                                            tracing::debug!(
                                                code = err.redacted_code(),
                                                "decky loopback_stream_open blocked"
                                            );
                                            Err(CallError::Service(t!(
                                                "Loopback daemon request blocked by safety policy."
                                            )))
                                        }
                                        Err(_) => Err(CallError::Service(t!(
                                            "Loopback daemon request blocked by safety policy."
                                        ))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "loopback_stream_close" {
                            let closed = msg["args"]["streamId"]
                                .as_u64()
                                .is_some_and(|sid| http_streams.close_stream(sid));
                            reply(write, id, Ok(json!({ "closed": closed }))).await?;
                            continue;
                        }
                        if method == "collection_sync_local" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(owner_id) = owner else {
                                reply(write, id, Err(t!("Not approved"))).await?;
                                continue;
                            };
                            let (name, appids) = match parse_collection_sync_args(&msg["args"]) {
                                Ok(parsed) => parsed,
                                Err(err) => {
                                    reply(write, id, Err(err)).await?;
                                    continue;
                                }
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::CollectionSync {
                                    plugin_name: plugin_name.to_owned(),
                                    name: name.clone(),
                                    appid_count: appids.len(),
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            collection_sync_appids.insert(id, appids.clone());
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            let name_copy = name.clone();
                                            match tokio::task::spawn_blocking(move || {
                                                let (shelf_id, _) =
                                                    crate::bigpicture::collections::upsert_local_shelf_collection(
                                                        owner_id, &name, &appids,
                                                    )
                                                    .map_err(|_| ())?;
                                                let count = services::prune_local_collection_members(
                                                    owner_id, &name, &appids,
                                                )
                                                .map_err(|_| ())?;
                                                Ok::<(String, usize), ()>((shelf_id, count))
                                            })
                                            .await
                                            {
                                                Ok(Ok((shelf_id, count))) => {
                                                    hub.set_status_toast(t!("Synced to Aurora local shelf"));
                                                    Ok(json!({
                                                        "ok": true,
                                                        "id": shelf_id,
                                                        "count": count,
                                                        "name": name_copy,
                                                    }))
                                                }
                                                _ => Err(CallError::Service(t!("Aurora service unavailable"))),
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "collection_remove_apps" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(owner_id) = owner else {
                                reply(write, id, Err(t!("Not approved"))).await?;
                                continue;
                            };
                            let (name, appids) = match parse_collection_sync_args(&msg["args"]) {
                                Ok(parsed) => parsed,
                                Err(err) => {
                                    reply(write, id, Err(err)).await?;
                                    continue;
                                }
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::CollectionRemove {
                                    plugin_name: plugin_name.to_owned(),
                                    name: name.clone(),
                                    appid_count: appids.len(),
                                    delete_collection: false,
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            let name_copy = name.clone();
                                            match tokio::task::spawn_blocking(move || {
                                                services::remove_apps_from_local_collection(
                                                    owner_id, &name, &appids,
                                                )
                                            })
                                            .await
                                            {
                                                Ok(Ok((shelf_id, count))) => {
                                                    hub.set_status_toast(t!("Updated Aurora local shelf"));
                                                    Ok(json!({
                                                        "ok": true,
                                                        "id": shelf_id,
                                                        "count": count,
                                                        "name": name_copy,
                                                    }))
                                                }
                                                _ => Err(CallError::Service(t!("Aurora service unavailable"))),
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "collection_delete_local" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(owner_id) = owner else {
                                reply(write, id, Err(t!("Not approved"))).await?;
                                continue;
                            };
                            let Some(name) = msg["args"]["name"]
                                .as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
                                .map(str::to_owned)
                            else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::CollectionRemove {
                                    plugin_name: plugin_name.to_owned(),
                                    name: name.clone(),
                                    appid_count: 0,
                                    delete_collection: true,
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            match tokio::task::spawn_blocking(move || {
                                                services::delete_local_collection(owner_id, &name)
                                            })
                                            .await
                                            {
                                                Ok(Ok(deleted)) => {
                                                    hub.set_status_toast(t!("Deleted Aurora local shelf"));
                                                    Ok(json!({ "ok": true, "deleted": deleted }))
                                                }
                                                _ => Err(CallError::Service(t!("Aurora service unavailable"))),
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "set_custom_artwork" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let req = match services::parse_set_custom_artwork_args(&msg["args"]) {
                                Ok(parsed) => parsed,
                                Err(_) => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::CustomArtwork {
                                    plugin_name: plugin_name.to_owned(),
                                    appid: req.appid,
                                    slot: req.slot.to_owned(),
                                    clear: false,
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            match tokio::task::spawn_blocking(move || {
                                                services::save_custom_artwork(&req)
                                            })
                                            .await
                                            {
                                                Ok(Ok(path)) => {
                                                    hub.set_status_toast(t!("Saved Aurora custom artwork"));
                                                    Ok(json!({ "ok": true, "path": path }))
                                                }
                                                _ => Err(CallError::Service(t!("Aurora service unavailable"))),
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "clear_custom_artwork" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let (appid, asset_type, slot) = match services::parse_clear_custom_artwork_args(&msg["args"]) {
                                Ok(parsed) => parsed,
                                Err(_) => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::CustomArtwork {
                                    plugin_name: plugin_name.to_owned(),
                                    appid,
                                    slot: slot.to_owned(),
                                    clear: true,
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            match tokio::task::spawn_blocking(move || {
                                                services::clear_custom_artwork(appid, asset_type)
                                            })
                                            .await
                                            {
                                                Ok(Ok(removed)) => {
                                                    hub.set_status_toast(t!("Cleared Aurora custom artwork"));
                                                    Ok(json!({ "ok": true, "removed": removed }))
                                                }
                                                _ => Err(CallError::Service(t!("Aurora service unavailable"))),
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "begin_plugin_install" {
                            if fixture || !allow_all || npu_locked {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(s) = session else {
                                reply(write, id, Err(t!("Isolated preview"))).await?;
                                continue;
                            };
                            let Some(obj) = msg["args"].as_object() else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let (Some(download_url), Some(artifact), Some(version), Some(install_type_code)) = (
                                obj.get("downloadUrl").and_then(Value::as_str),
                                obj.get("artifact").and_then(Value::as_str),
                                obj.get("version").and_then(Value::as_str),
                                obj.get("installType").and_then(Value::as_i64),
                            ) else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let Some(install_type) = standard::InstallType::from_wire(install_type_code) else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let hash = match obj.get("hash") {
                                None | Some(Value::Null) => String::new(),
                                Some(Value::String(s)) => s.clone(),
                                _ => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            let req = standard::InstallBeginRequest {
                                artifact: artifact.to_owned(),
                                version: version.to_owned(),
                                download_url: download_url.to_owned(),
                                hash,
                                install_type,
                            };
                            if req.validate().is_err() {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = s.begin_plugin_install(req).await.map_err(CallError::Loader);
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "decky_backend_call" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let (route, call_args) = match parse_decky_backend_args_with(&msg["args"], allow_all) {
                                Ok(parsed) => parsed,
                                Err(err) => {
                                    reply(write, id, Err(err)).await?;
                                    continue;
                                }
                            };
                            if allow_all {
                                // Default (non-strict) full local allow: the
                                // route goes straight to the Loader session.
                                let Some(s) = session else {
                                    reply(write, id, Err(t!("Isolated preview"))).await?;
                                    continue;
                                };
                                if calls.len() >= PENDING {
                                    reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                    continue;
                                }
                                next_call += 1;
                                call_ids.insert(id, next_call);
                                call_gens.insert(next_call, fence.generation());
                                calls.insert(next_call, Box::pin(async move {
                                    let res = s.call_allowlisted_route(&route, call_args)
                                        .await
                                        .map_err(CallError::Loader);
                                    (id, res)
                                }));
                                continue;
                            }
                            let args_preview = reviewable(&call_args).unwrap_or_default();
                            let Some(hub) = client.modal_hub.clone() else {
                                reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                continue;
                            };
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            let Some(rx) = consent_modal(
                                &hub,
                                view_token,
                                native_modal::NativeModalKind::DeckyBackendCall {
                                    plugin_name: plugin_name.to_owned(),
                                    route: route.clone(),
                                    args_preview,
                                },
                                allow_all,
                            ) else {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            };
                            client.ctx.request_repaint();
                            let active_session = session;
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move {
                                    let res = match timeout(REVIEW_MAX, rx).await {
                                        Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                            if let Some(s) = active_session {
                                                s.call_allowlisted_route(&route, call_args)
                                                    .await
                                                    .map_err(CallError::Loader)
                                            } else {
                                                loader::manage::call_allowlisted_backend_route(&route, call_args)
                                                    .await
                                                    .map_err(CallError::Loader)
                                            }
                                        }
                                        _ => Err(CallError::Service(t!("Not approved"))),
                                    };
                                    (id, res)
                                }),
                            );
                            continue;
                        }
                        if method == "call_plugin_method" {
                            // This inert reservation is before normalization and generic
                            // Loader dispatch. Neither outcome can fall through to it.
                            match turnip_read_ingress::ingress(allow_all, plugin_name, &msg["args"], &fence) {
                                turnip_read_ingress::Ingress::Unchanged => {},
                                turnip_read_ingress::Ingress::Denied
                                | turnip_read_ingress::Ingress::AwaitingVerifiedNativeProof => {
                                    reply(write, id, Err(t!("Permission denied"))).await?;
                                    continue;
                                }
                            }
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(s) = session else {
                                reply(write, id, Err(t!("Isolated preview"))).await?;
                                continue;
                            };
                            let _ = s;
                            let Some(obj) = msg["args"].as_object() else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let Some(target_plugin) = obj
                                .get("plugin")
                                .and_then(Value::as_str)
                                .filter(|p| super::super::inventory::displayable(p))
                            else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let Some(target_method) = obj
                                .get("method")
                                .and_then(Value::as_str)
                                .filter(|m| standard::HostSafetyPolicy::valid_method_name(m))
                            else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            let legacy = obj.get("legacy").and_then(Value::as_bool).unwrap_or(false);
                            let call_args = match obj.get("args") {
                                Some(Value::Array(items)) => items.clone(),
                                Some(Value::Object(map)) if legacy => vec![Value::Object(map.clone())],
                                Some(Value::Null) | None => Vec::new(),
                                _ => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            if allow_all {
                                // Default (non-strict) full local allow: every
                                // cross-plugin call (including NPU, root or a
                                // protected process target) is dispatched directly.
                                if calls.len() >= PENDING {
                                    reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                    continue;
                                }
                                let req = Request {
                                    id,
                                    method: target_method.to_owned(),
                                    args: call_args,
                                    target: RequestTarget::CrossPlugin {
                                        target_plugin: target_plugin.to_owned(),
                                        legacy,
                                        turnip_game: None,
                                    },
                                };
                                next_call += 1;
                                call_ids.insert(id, next_call);
                                call_gens.insert(next_call, fence.generation());
                                calls.insert(next_call, rpc(s, req, Approval::Allow, plugin, &info));
                                continue;
                            }
                            // Only a native, non-persistent review may issue this scoped capability.
                            let turnip = if plugin_name == LSFG_PLUGIN || target_plugin == ARMADA_PLUGIN
                                || target_method == "patch_tweaks"
                                || (target_plugin == LSFG_PLUGIN && target_method == "get_panel_state")
                            {
                                let strict_envelope = obj.keys().all(|k| matches!(k.as_str(), "plugin" | "method" | "args" | "legacy"))
                                    && obj.get("legacy").is_none_or(|v| v == &Value::Bool(false));
                                let reviewed_game = scoped_game(&info);
                                let Some((game, intent)) = reviewed_game.and_then(|game| {
                                    (target_method == "patch_tweaks" && strict_envelope && fence.owner.is_some())
                                        .then(|| turnip_intent(plugin_name, target_plugin, legacy, Some(game), &call_args))
                                        .flatten().map(|intent| (game, intent))
                                }) else { reply(write,id,Err(t!("Permission denied"))).await?; continue; };
                                Some((game, intent))
                            } else { None };
                            let active_game_pid = info
                                .get("runtime")
                                .and_then(|r| r.get("pid"))
                                .and_then(Value::as_u64)
                                .and_then(|pid| u32::try_from(pid).ok());
                            let process_ctx = process_guard::ProcessContext::current(active_game_pid);
                            if standard::HostSafetyPolicy::is_npu_plugin(target_plugin)
                                || standard::HostSafetyPolicy::reserved_npu_method(target_method)
                                || standard::HostSafetyPolicy::has_forbidden_npu_path_arg(&call_args)
                                || process_guard::is_protected_termination_rpc(
                                    target_method,
                                    &call_args,
                                    &process_ctx,
                                )
                                .is_some()
                            {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            let Some(args_pretty) = reviewable(&call_args) else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            if requests.pending.len() + grant_ops.len() + approvals.pending_len() >= PENDING {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            }
                            let pretty = if let Some((game, intent)) = turnip {
                                format!("{target_plugin}\ngames/{game}/env/TU_DEBUG\n{}\n{args_pretty}", intent.label())
                            } else { format!("{target_plugin}\n{args_pretty}") };
                            let req = Request {
                                id,
                                method: target_method.to_owned(),
                                args: call_args,
                                target: RequestTarget::CrossPlugin {
                                    target_plugin: target_plugin.to_owned(),
                                    legacy,
                                    turnip_game: turnip.map(|(game, _)| game),
                                },
                            };
                            if let Some(review) = requests.ask_checked(req, pretty, Instant::now(), false, None) {
                                if !mounted && !entry_waited {
                                    start = Instant::now() + ENTRY_MAX;
                                    entry_waited = true;
                                }
                                client.post(Notice::Ask(review))?;
                            } else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                            }
                            continue;
                        }
                        if method == "run_game" || method == "open_external_url" {
                            if fixture || (!allow_all && npu_locked) {
                                reply(write, id, Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            if allow_all {
                                // Default (non-strict) full local allow: host
                                // actions run directly without a review sheet.
                                if method == "open_external_url"
                                    && msg["args"]
                                        .get("url")
                                        .and_then(Value::as_str)
                                        .is_none_or(|url| {
                                            matches!(
                                                classify_external_url_target(url),
                                                ExternalUrlTarget::Rejected
                                            )
                                        })
                                {
                                    reply(write, id, Err(t!("Permission denied"))).await?;
                                    continue;
                                }
                                if let Some(dispatch) = hooks.service_dispatch.as_ref()
                                    && let Some(fut) = dispatch(method, &msg["args"])
                                {
                                    if calls.len() >= PENDING {
                                        reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                        continue;
                                    }
                                    next_call += 1;
                                    call_ids.insert(id, next_call);
                                    call_gens.insert(next_call, fence.generation());
                                    let req_id = id;
                                    calls.insert(next_call, Box::pin(async move {
                                        (req_id, fut.await.map_err(CallError::Service))
                                    }));
                                } else {
                                    reply(write, id, Err(t!("Aurora service unavailable"))).await?;
                                }
                                continue;
                            }
                            let validated_args = match services::parse_host_action(method, &msg["args"]) {
                                Ok(services::HostServiceAction::RunGame { appid }) => {
                                    vec![json!({ "appid": appid })]
                                }
                                Ok(services::HostServiceAction::NavigateExternalUrl { url }) => {
                                    vec![json!({ "url": url })]
                                }
                                Err(services::ServiceError::ForbiddenTarget) => {
                                    reply(write, id, Err(t!("Permission denied"))).await?;
                                    continue;
                                }
                                _ => {
                                    reply(write, id, Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                            };
                            let Some(pretty) = reviewable(&validated_args) else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            };
                            if requests.pending.len() + grant_ops.len() + approvals.pending_len() >= PENDING {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                                continue;
                            }
                            let req = Request {
                                id,
                                method: method.to_owned(),
                                args: validated_args,
                                target: RequestTarget::HostService {
                                    service_method: method.to_owned(),
                                    service_args: msg["args"].clone(),
                                },
                            };
                            if let Some(review) = requests.ask_checked(req, pretty, Instant::now(), false, None) {
                                if method == "open_external_url" {
                                    // The log and sheet use the same scrubbed, bounded display string.
                                    tracing::debug!(method = "open_external_url", args = %review.args, "Decky request awaiting approval");
                                }
                                if !mounted && !entry_waited {
                                    start = Instant::now() + ENTRY_MAX;
                                    entry_waited = true;
                                }
                                client.post(Notice::Ask(review))?;
                            } else {
                                reply(write, id, Err(t!("Cannot review this request"))).await?;
                            }
                            continue;
                        }
                        if !shortcuts::is_shortcut_method(method, &msg["args"])
                            && let Some(dispatch) = hooks.service_dispatch.as_ref()
                            && let Some(fut) = dispatch(method, &msg["args"])
                        {
                            if calls.len() >= PENDING {
                                reply(write, id, Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            next_call += 1;
                            call_ids.insert(id, next_call);
                            call_gens.insert(next_call, fence.generation());
                            calls.insert(
                                next_call,
                                Box::pin(async move { (id, fut.await.map_err(CallError::Service)) }),
                            );
                            continue;
                        }
                        if !shortcuts::is_shortcut_method(method,&msg["args"]){
                            if client.events.is_closed(){return Ok(())}
                            reply(write,id,Err(t!("Aurora service unavailable"))).await?;
                            continue;
                        }
                        let Some(ctx)=shortcut_ctx.as_ref() else{
                            if client.events.is_closed(){return Ok(())}
                            reply(write,id,Err(t!("Aurora service unavailable"))).await?;
                            continue;
                        };
                        let op=match shortcuts::parse_request(method,&msg["args"]){
                            Ok(op)=>op,
                            Err(err)=>{
                                if client.events.is_closed(){return Ok(())}
                                reply(write,id,Err(err.client_message())).await?;
                                continue;
                            }
                        };
                        if !op.is_mutating(){
                            if calls.len()>=PENDING{
                                reply(write,id,Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            next_call+=1;
                            call_ids.insert(id,next_call);
                            call_gens.insert(next_call,fence.generation());
                            calls.insert(next_call,run_shortcut_op(ctx.clone(),id,op));
                            continue;
                        }
                        if allow_all {
                            // Default (non-strict) full local allow: a mutating
                            // shortcut runs directly without a review sheet.
                            if calls.len()>=PENDING{
                                reply(write,id,Err(t!("Too many outstanding calls"))).await?;
                                continue;
                            }
                            next_call+=1;
                            call_ids.insert(id,next_call);
                            call_gens.insert(next_call,fence.generation());
                            calls.insert(next_call,run_shortcut_op(ctx.clone(),id,op));
                            continue;
                        }
                        let req=Request{
                            id,
                            method:op.grant_method().to_owned(),
                            args:op.canonical_args(),
                            target:RequestTarget::Shortcut(op),
                        };
                        if requests.is_denied(&req.method,&req.args){
                            reply(write,id,Err(t!("Not approved"))).await?;
                            continue;
                        }
                        let Some(pretty)=reviewable(&req.args) else{
                            reply(write,id,Err(t!("Cannot review this request"))).await?;
                            continue;
                        };
                        if requests.pending.len()+grant_ops.len()+approvals.pending_len()>=PENDING{
                            reply(write,id,Err(t!("Cannot review this request"))).await?;
                            continue;
                        }
                        let grantable=grants.as_ref().filter(|g| g.scope.bindable(&req.method,&req.args)).cloned();
                        if let Some(grant)=grantable{
                            let cancelled=Arc::new(AtomicBool::new(false));
                            grant_meta.insert(id,(req.method.clone(),req.args.clone(),Arc::clone(&cancelled)));
                            grant_ops.insert(id,check_grant(
                                grant,
                                req,
                                pretty,
                                view_gen.active(),
                                cancelled,
                                client.events.clone(),
                                view_gen.shared(),
                            ));
                        }else if let Some(review)=requests.ask_checked(req,pretty,Instant::now(),false,None){
                            if !mounted && !entry_waited {
                                start=Instant::now()+ENTRY_MAX;
                                entry_waited=true;
                            }
                            client.post(Notice::Ask(review))?;
                        }else{
                            reply(write,id,Err(t!("Cannot review this request"))).await?;
                        }
                    }
                    Some("call")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?.to_owned();
                        let legacy = msg.get("legacy").and_then(Value::as_bool) == Some(true);
                        let (args, target) = if legacy && plugin_name == LSFG_PLUGIN && method == "get_panel_state"
                            && msg["args"].is_array() {
                            let Value::Array(v) = msg["args"].take() else { return Err(Fault::Renderer) };
                            (v,RequestTarget::Loader)
                        } else if legacy {
                            let kwargs = match msg["args"].take() {
                                Value::Object(map) => Value::Object(map),
                                Value::Null => json!({}),
                                _ => return Err(Fault::Renderer),
                            };
                            let check_args = if kwargs.as_object().is_some_and(serde_json::Map::is_empty) {
                                Vec::new()
                            } else {
                                vec![kwargs]
                            };
                            (check_args, RequestTarget::LoaderLegacy)
                        } else {
                            let Value::Array(args) = msg["args"].take() else {
                                return Err(Fault::Renderer);
                            };
                            (args, RequestTarget::Loader)
                        };
                        let mut req=Request{id,method,args,target};
                        if let Some(trace) = armada_trace.as_mut() {
                            trace.request(&req, fence.generation());
                        }
                        let Some(s)=session else{
                            reply(write,id,Err(t!("Isolated preview"))).await?;
                            continue;
                        };
                        if calls.len()>=PENDING{
                            armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::QueueCapacity);
                            reply(write,id,Err(t!("Too many outstanding calls"))).await?;
                            continue;
                        }
                        if allow_all {
                            // Default (non-strict) full local allow: the verified
                            // document-token bridge view dispatches every method
                            // straight to the Loader. No shape denial, NPU lock,
                            // reserved-method/path, termination, outbound or
                            // per-plugin capability gate and no confirmation.
                            // Strict mode never enters this branch.
                            next_call+=1;
                            call_ids.insert(id,next_call);
                            call_gens.insert(next_call,fence.generation());
                            calls.insert(next_call,rpc(s,req,Approval::Allow,plugin,&info));
                            continue;
                        }
                        if plugin_name == LSFG_PLUGIN && req.method == "get_panel_state"
                            && lsfg_panel_args(&req.args,scoped_game(&info)).is_none() {
                            reply(write,id,Err(t!("Permission denied"))).await?;
                            continue;
                        }
                        if plugin_name == "Vela" && req.method == "update_state" {
                            if !matches!(&req.target,RequestTarget::Loader)
                                || !matches!(req.args.as_slice(), [] | [Value::Bool(_)]) {
                                reply(write,id,Err(t!("Permission denied"))).await?;
                                continue;
                            }
                            if !fixture && !npu_locked && fence.owner.is_some()
                                && !requests.is_denied(&req.method,&req.args)
                                && !requests.is_denied(&req.method,&[Value::Bool(false)])
                                && initial_vela_poll(mounted,&req.method,&req.args)
                                && s.access("update_state",&[Value::Bool(false)]) == Access::ReadOnly {
                                req.args = vec![Value::Bool(false)];
                            }
                        }
                        if plugin_name == redaction::CLASH_PLUGIN && (!clash_status_view
                            || !match req.method.as_str() {
                                "get_core_status" | "get_config" | "get_dashboard_list" => req.args.is_empty(),
                                "get_version" => matches!(req.args.as_slice(), [v] if matches!(v.as_str(),Some("plugin"|"core"))),
                                method => redaction::clash_control_ack(method),
                            }) {
                            reply(write,id,Err(t!("Permission denied"))).await?;
                            continue;
                        }
                        let active_game_pid = info
                            .get("runtime")
                            .and_then(|r| r.get("pid"))
                            .and_then(Value::as_u64)
                            .and_then(|pid| u32::try_from(pid).ok());
                        let process_ctx = process_guard::ProcessContext::current(active_game_pid);
                        let reviewed_power = power_view && per_request_power(plugin_name, &req, s);
                        let access = if reviewed_power {
                            Access::Confirm
                        } else if plugin_name == "Vela" && req.method == "update_state" && !npu_locked
                            && !matches!(req.args.as_slice(), [Value::Bool(false)]) {
                            // True/default retains fresh review after mount, independent
                            // of an accidental expansion of the lower-layer read table.
                            match s.access(&req.method,&req.args) {
                                Access::Denied => Access::Denied,
                                _ => Access::Confirm,
                            }
                        } else if npu_locked {
                            if req.method == "get_npu_status" && req.args.is_empty()
                                && s.access(&req.method, &req.args) == Access::ReadOnly {
                                Access::ReadOnly
                            } else {
                                Access::Denied
                            }
                        } else if standard::HostSafetyPolicy::reserved_npu_method(&req.method)
                            || standard::HostSafetyPolicy::has_forbidden_npu_path_arg(&req.args)
                            || process_guard::is_protected_termination_rpc(&req.method, &req.args, &process_ctx).is_some()
                        {
                            Access::Denied
                        } else {
                            s.access(&req.method, &req.args)
                        };
                        match access{
                            Access::Denied=>{
                                armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::AccessDenied);
                                reply(write,id,Err(t!("Permission denied"))).await?;
                            },
                            Access::Allow=>{
                                next_call+=1;
                                call_ids.insert(id,next_call);
                                call_gens.insert(next_call,fence.generation());
                                calls.insert(next_call,rpc(s,req,Approval::Allow,plugin,&info));
                            },
                            Access::ReadOnly=>{
                                if s.access(&req.method, &req.args) == Access::ReadOnly {
                                    next_call+=1;
                                    call_ids.insert(id,next_call);
                                    call_gens.insert(next_call,fence.generation());
                                    calls.insert(next_call,rpc(s,req,Approval::Automatic,plugin,&info));
                                } else if calls.len()+approvals.pending_len()>=PENDING {
                                    armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::QueueCapacity);
                                    reply(write,id,Err(t!("Too many outstanding calls"))).await?;
                                } else {
                                    let (seq,approval)=requests.next_approval();
                                    approvals.start(req.id,seq,req,approval);
                                }
                            },
                            Access::Confirm=>{
                                if redaction::is_outbound_report_method(&req.method) {
                                    // P09b.09 / P09b.10: Outbound diagnostic report/upload
                                    // methods always require a redacted preview and explicit
                                    // per-action confirmation defaulting to Cancel (never
                                    // auto-approved by saved or session grants).
                                    if requests.pending.len()+grant_ops.len()+approvals.pending_len()>=PENDING{
                                        reply(write,id,Err(t!("Cannot review this request"))).await?;
                                        continue;
                                    }
                                    if let Some(review)=requests.ask_report_preview(req,Instant::now()){
                                        if !mounted && !entry_waited {
                                            start=Instant::now()+ENTRY_MAX;
                                            entry_waited=true;
                                        }
                                        client.post(Notice::Ask(review))?;
                                    }else{
                                        reply(write,id,Err(t!("Cannot review this request"))).await?;
                                    }
                                    continue;
                                }
                                if requests.is_denied(&req.method,&req.args){
                                    armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::PriorDenial);
                                    reply(write,id,Err(t!("Not approved"))).await?;
                                    continue;
                                }
                                // Wave 50: the default (non-strict) LSFG
                                // capability reads a host-built, side-effect-free
                                // snapshot for the confirmed active game
                                // (running == viewed). The side-effectful plugin
                                // getter is never called on this path; strict
                                // mode and every other shape keep the native
                                // confirmation below.
                                if !reviewed_power
                                    && plugin_name == LSFG_PLUGIN
                                    && req.method == "get_panel_state"
                                    && let Some(game) = grants
                                        .as_ref()
                                        .and_then(|g| g.lsfg_snapshot_game(&req, &fence))
                                {
                                    let view_at_start = view_gen.active();
                                    let built = tokio::task::spawn_blocking(move || lsfg_snapshot(game, report_since_ms))
                                        .await.ok().flatten();
                                    // Re-verify after the await: owner, active
                                    // game, view generation, revocation epoch
                                    // and the live bundle fingerprint must all
                                    // still match. A stale snapshot is never
                                    // sent and the side-effectful getter is
                                    // never used as a fallback.
                                    let still_current = lsfg_snapshot_still_current(
                                        grants.as_ref(), &req, &fence, &view_gen, view_at_start, game,
                                    );
                                    match lsfg_snapshot_outcome(built, still_current) {
                                        Ok(value) => reply(write, id, Ok(value)).await?,
                                        Err(()) => reply(write, id, Err(t!("Aurora service unavailable"))).await?,
                                    }
                                    continue;
                                }
                                let Some(pretty)=reviewable(&req.args) else{
                                    armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::ReviewUnavailable);
                                    reply(write,id,Err(t!("Cannot review this request"))).await?;
                                    continue;
                                };
                                if requests.pending.len()+grant_ops.len()+approvals.pending_len()>=PENDING{
                                    armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::QueueCapacity);
                                    reply(write,id,Err(t!("Cannot review this request"))).await?;
                                    continue;
                                }
                                // This is an own-plugin protocol read, not a
                                // fabricated user confirmation. Sensitive and
                                // unknown calls remain on the original path.
                                if !reviewed_power && let Some(permit) = grants.as_ref()
                                    .and_then(|g| g.policy_read(&req, &fence, &view_gen))
                                {
                                    next_call += 1;
                                    call_ids.insert(id, next_call);
                                    call_gens.insert(next_call, fence.generation());
                                    calls.insert(next_call, rpc(s, req, s.local_read_approval(permit), plugin, &info));
                                    continue;
                                }
                                // Default (non-strict) consent only: the owner's
                                // compiled per-plugin capability authorization
                                // covers this exact own-plugin action. The permit
                                // is single-use, bound to this view generation,
                                // game/account context and fingerprint, and is
                                // revalidated + spent at the Loader worker.
                                if !reviewed_power && let Some(permit) = grants.as_ref()
                                    .and_then(|g| g.policy_action(&req, &fence, &view_gen))
                                {
                                    next_call += 1;
                                    call_ids.insert(id, next_call);
                                    call_gens.insert(next_call, fence.generation());
                                    calls.insert(next_call, rpc(s, req, s.local_action_approval(Arc::new(permit)), plugin, &info));
                                    continue;
                                }
                                // No session/persistent grant can submit an NPU write.
                                let grantable=grants.as_ref().filter(|g| !reviewed_power
                                    && (g.scope.bindable(&req.method,&req.args) || g.session_candidate(&req))).cloned();
                                if let Some(grant)=grantable{
                                    let cancelled=Arc::new(AtomicBool::new(false));
                                    grant_meta.insert(id,(req.method.clone(),req.args.clone(),Arc::clone(&cancelled)));
                                    grant_ops.insert(id,check_grant(
                                        grant,
                                        req,
                                        pretty,
                                        view_gen.active(),
                                        cancelled,
                                        client.events.clone(),
                                        view_gen.shared(),
                                    ));
                                }else if let Some(review)=requests.ask_checked(req,pretty,Instant::now(),false,None){
                                    // An async plugin may await a reviewed call in its entry point.
                                    // Allow a single extension, bounded by the JS RPC deadline.
                                    if !mounted && !entry_waited {
                                        start=Instant::now()+ENTRY_MAX;
                                        entry_waited=true;
                                    }
                                    client.post(Notice::Ask(review))?;
                                }else{
                                    armada_qa_host_reject(&mut armada_trace, id, fence.generation(), ArmadaQaHostReject::ReviewUnavailable);
                                    reply(write,id,Err(t!("Cannot review this request"))).await?;
                                }
                            }
                        }
                    }
                    Some("storage_sync") if matches!(msg["op"].as_str(), Some("set" | "remove" | "clear")) => {
                        if !fixture && (allow_all || !npu_locked) {
                            if storage_tx.is_none()
                                && let Some(storage_dir) = default_storage_dir()
                            {
                                let (tx, mut rx) = mpsc::channel::<Value>(64);
                                let plugin_key = plugin_name.to_owned();
                                tokio::spawn(async move {
                                    while let Some(payload) = rx.recv().await {
                                        let dir = storage_dir.clone();
                                        let key = plugin_key.clone();
                                        let _ = tokio::task::spawn_blocking(move || {
                                            let _ = apply_storage_sync(&dir, &key, &payload);
                                        })
                                        .await;
                                    }
                                });
                                storage_tx = Some(tx);
                            }
                            if let Some(tx) = &storage_tx {
                                let _ = tx.try_send(msg);
                            }
                        }
                    }
                    Some("error") => {
                        let raw = msg["message"].as_str().unwrap_or("");
                        let redacted = redaction::safe_log_field(raw);
                        tracing::warn!(
                            plugin = %redaction::safe_log_field(plugin_name),
                            message = %redacted,
                            "decky plugin reported fatal JS error"
                        );
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        return Err(Fault::Renderer);
                    }
                    _=>{
                        let msg_type = msg["type"].as_str().unwrap_or("<non-string>");
                        let redacted_type = redaction::safe_log_field(msg_type);
                        tracing::warn!(
                            plugin = %redaction::safe_log_field(plugin_name),
                            msg_type = %redacted_type,
                            "decky plugin sent unexpected renderer message"
                        );
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        return Err(Fault::Renderer);
                    }
                }
            }
            Some(ev) = http_stream_rx.recv() => {
                if client.events.is_closed() || fence.closed {
                    http_streams.close_all();
                    return Ok(());
                }
                if let Some(cmd) = http_stream_command(&mut http_streams, ev, fence.generation()) {
                    send(write, cmd).await?;
                }
            }
            tick_done = live_sync_tick.next() => {
                projection.expire_native();
                // Check revocation even during the mount window; no
                // sample is emitted until the native view is mounted.
                if mounted || install_prompt_qa.is_some() {
                    let (next_css, next_lock) = read_live_theme_and_lock(&client.ctx, hooks.live_theme_css);
                    if next_lock || fence.closed {
                        if let Some(mut trace) = install_prompt_qa.take() {
                            trace.retire(if next_lock { "locked" } else { "fence_closed" });
                        }
                    } else if mounted {
                        if let Some(trace) = install_prompt_qa.as_mut() { trace.sample(); }
                    }
                    if mounted {
                        push_live_theme_and_lock(
                            client,
                            next_css,
                            next_lock,
                            page_visible,
                            &mut last_theme_css,
                            &mut last_lock_screen,
                            &mut projection,
                            view_token,
                            &mut install_prompt_qa,
                            fence.closed,
                            write,
                        )
                        .await?;
                    }
                }
                if let Some(done) = tick_done {
                    let _ = done.send(());
                }
            }
            out = async { match bridge_out.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await } }, if bridge_view.alive => {
                match out {
                    Some(BridgeOutput::Page(data)) => {
                        if client.events.is_closed() || fence.closed {
                            return Ok(());
                        }
                        if let Some(id) = data.get("id").and_then(Value::as_u64) {
                            if data.get("event").and_then(Value::as_str) == Some("close") {
                                fence.unsubscribe(id);
                            } else if !fence.has_subscription(id) {
                                continue;
                            }
                        }
                        send(write, json!({"action":"bridge","data":data})).await?;
                    }
                    Some(BridgeOutput::Status(status)) => {
                        if bridge_status != Some(status) {
                            bridge_status = Some(status);
                            client.post(Notice::Bridge(status))?;
                        }
                    }
                    Some(BridgeOutput::Ask(review)) => {
                        if allow_all {
                            // Default (non-strict) full local allow: authorize
                            // the declared local bridge without a review sheet.
                            if let Some(cmd) = bridge_cmd.as_ref() {
                                let _ = cmd.try_send(BridgeCommand::Decide { allow: true });
                            }
                        } else {
                            client.post(Notice::Ask(review))?;
                        }
                    }
                    Some(BridgeOutput::Expired(id)) => client.post(Notice::Expired(id))?,
                    Some(BridgeOutput::SaveFailed) => client.post(Notice::SaveFailed(local_bridge::REVIEW_ID))?,
                    None => bridge_view.alive = false,
                }
            }
            prompt=next_install_prompt(session), if mounted && !fixture && !last_lock_screen && active_install_prompt.is_none()=>{
                let ticket = match prompt {
                    Ok(ticket) => ticket,
                    Err(failure) => {
                        active_install_prompt = None;
                        if let Some(mut trace) = install_prompt_qa.take() {
                            trace.retire("session_lost");
                        }
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        return Err(Fault::Loader(failure));
                    }
                };
                if client.events.is_closed() || fence.closed {
                    return Ok(());
                }
                if let Some(s) = session {
                    if let Some(hub) = client.modal_hub.clone()
                        && let Some(rx) = hub.request(
                            view_token,
                            native_modal::NativeModalKind::PluginInstallPrompt {
                                plugin_name: plugin_name.to_owned(),
                                artifact: ticket.artifact().to_owned(),
                                version: ticket.version().to_owned(),
                                hash: ticket.hash().to_owned(),
                                install_type: ticket.install_type(),
                                origin_matched: ticket.origin_matched(),
                                during_rpc: ticket.during_rpc(),
                                deadline: ticket.deadline(),
                            },
                        )
                    {
                        client.ctx.request_repaint();
                        let hub_done = hub.clone();
                        active_install_prompt = Some(Box::pin(async move {
                            let remaining = ticket.remaining(tokio::time::Instant::now());
                            let decision = match timeout(remaining, rx).await {
                                Ok(Ok(native_modal::NativeModalOutcome::Confirmed)) => {
                                    standard::InstallDecision::Confirm
                                }
                                _ => standard::InstallDecision::Cancel,
                            };
                            let res = s.decide_install_prompt(ticket, decision).await;
                            if let Ok(ref receipt) = res {
                                hub_done.set_status_toast(match receipt.decision {
                                    standard::InstallDecision::Confirm => {
                                        t!("Install decision sent to Decky Loader")
                                    }
                                    standard::InstallDecision::Cancel => t!("Cancelled"),
                                });
                            }
                            res
                        }));
                    } else {
                        active_install_prompt = Some(Box::pin(async move {
                            s.decide_install_prompt(ticket, standard::InstallDecision::Cancel).await
                        }));
                    }
                }
            }
            prompt_res=poll_install_prompt(&mut active_install_prompt), if active_install_prompt.is_some()=>{
                active_install_prompt = None;
                if let Err(err) = prompt_res {
                    tracing::debug!(?err, "decky install prompt decision finished with error");
                }
            }
            event=next(session)=>{
                let event = match event {
                    Ok(event) => event,
                    Err(failure) => {
                        if let Some(mut trace) = install_prompt_qa.take() {
                            trace.retire("session_lost");
                        }
                        teardown_view(
                            &mut fence,
                            &view_gen,
                            &mut calls,
                            &mut call_ids,
                            &mut call_gens,
                            &mut approvals,
                            &mut grant_meta,
                            &mut grant_ops,
                            &mut session_grants,
                            &mut requests,
                            &mut http_streams,
                            view_token,
                            client,
                            &mut projection,
                        );
                        return Err(Fault::Loader(failure));
                    }
                };
                if client.events.is_closed() || fence.closed {
                    return Ok(());
                }
                let mut event = event;
                if plugin_name == redaction::CLASH_PLUGIN {
                    // No reviewed schema for unsolicited events; status polls remain available.
                    continue;
                }
                if plugin_name == LSFG_PLUGIN
                    && !filter_lsfg_report(&event.name, &mut event.args, scoped_game(&info), report_since_ms, clock_ms())
                {
                    continue;
                }
                send(write,json!({"action":"emit","data":event})).await?;
            }
            (id,op)=completed(&mut grant_ops), if can_dispatch && !grant_ops.is_empty()=>{
                grant_ops.remove(&id);
                grant_meta.remove(&id);
                if client.events.is_closed(){
                    let cleanup_error=match &op{
                        GrantOp::Save{outcome:SaveOutcome::CleanupFailed,..}=>true,
                        GrantOp::Save{outcome:SaveOutcome::Saved{created:true},grant,req,..}=>{
                            is_cleanup_failure(revoke_saved(grant,&req.method,&req.args).await)
                        }
                        _=>false,
                    };
                    if cleanup_error {
                        invalidate_grants(&mut grants,&view_gen);
                    }
                    return Ok(());
                }
                match op{
                    GrantOp::Check{req,pretty,generation,basis,outcome}=>{
                        let request_id=req.id;
                        if requests.is_denied(&req.method,&req.args){
                            reply(write,request_id,Err(t!("Not approved"))).await?;
                            continue;
                        }
                        if matches!(outcome,CheckOutcome::Invalidated){
                            invalidate_grants(&mut grants,&view_gen);
                            session_grants.clear();
                        }
                        let fresh_gen=grants.is_some()&&generation==view_gen.active();
                        // In-flight checks may finish after a denial: re-read current trust.
                        let session_ok = matches!(outcome, CheckOutcome::Ask) && fresh_gen
                            && grants.as_ref().is_some_and(|g| g.trusted_now(&req, &session_grants));
                        let allowed_now = matches!(outcome, CheckOutcome::Allowed) || session_ok;
                        match outcome{
                            CheckOutcome::Allowed | CheckOutcome::Ask if fresh_gen && allowed_now=>{
                                if can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked){
                                    if calls.len()+approvals.pending_len()>=PENDING{
                                        reply(write,request_id,Err(t!("Too many outstanding calls"))).await?;
                                    }else{
                                        let (seq,approval)=requests.next_approval();
                                        if session_ok { session_tickets.insert(request_id); }
                                        approvals.start(request_id,seq,req,approval);
                                    }
                                }else{
                                    reply(write,request_id,Err(t!("Not approved"))).await?;
                                }
                            }
                            CheckOutcome::Allowed|CheckOutcome::Ask|CheckOutcome::Invalidated=>{
                                let persistent=fresh_gen&&basis.is_some();
                                let session_eligible = fresh_gen && !npu_locked && grants.as_ref()
                                    .is_some_and(|g| g.session_candidate(&req))
                                    && can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked);
                                if let Some(mut review)=requests.ask_checked(req,pretty,Instant::now(),persistent,basis){
                                    if session_eligible { review.kind = ReviewKind::SessionEligible; }
                                    // An async plugin may await a reviewed call in its entry point.
                                    // Allow a single extension, bounded by the JS RPC deadline.
                                    if !mounted && !entry_waited {
                                        start=Instant::now()+ENTRY_MAX;
                                        entry_waited=true;
                                    }
                                    client.post(Notice::Ask(review))?;
                                }else{
                                    reply(write,request_id,Err(t!("Cannot review this request"))).await?;
                                }
                            }
                        }
                    }
                    GrantOp::Save{req,deadline,generation,outcome,grant,seq,approval}=>{
                        let request_id=req.id;
                        if matches!(outcome,SaveOutcome::Invalidated){
                            invalidate_grants(&mut grants,&view_gen);
                            session_grants.clear();
                        }
                        let fresh_gen=grants.is_some()&&generation==view_gen.active();
                        match outcome{
                            SaveOutcome::Saved{created}=>{
                                let expired=Instant::now()>=deadline;
                                let denied=requests.is_denied(&req.method,&req.args);
                                let session_ok=can_dispatch_confirm(&req, session, shortcut_ctx.as_ref(), npu_locked);
                                if !fresh_gen||expired||denied||!session_ok{
                                    // Nothing may survive an approval that can no
                                    // longer run. Only undo a record we created.
                                    let mut cleanup_error=false;
                                    if created{
                                        let outcome=revoke_saved(&grant,&req.method,&req.args).await;
                                        if is_cleanup_failure(outcome){
                                            cleanup_error=true;
                                            invalidate_grants(&mut grants,&view_gen);
                                        }
                                    }
                                    approvals.cancel_id(request_id);
                                    if (cleanup_error||!denied)&&!client.events.is_closed(){
                                        let _=client.post(Notice::SaveFailed(request_id));
                                    }
                                    reply(write,request_id,Err(t!("Not approved"))).await?;
                                }else{
                                    let read_poll = if matches!(req.target, RequestTarget::Loader)
                                        && grants::is_read_poll_method(&req.method)
                                    {
                                        Some((req.method.clone(), req.args.clone()))
                                    } else {
                                        None
                                    };
                                    approvals.complete(seq,req,approval);
                                    if let Some((method, args)) = read_poll {
                                        for (dup_req, dup_approval) in
                                            requests.approve_matching(&method, &args, Instant::now())
                                        {
                                            client.post(Notice::Expired(dup_req.id))?;
                                            if let Some(da @ Approval::Confirmed(dseq)) = dup_approval {
                                                if session.is_some()
                                                    && calls.len() + approvals.pending_len() < PENDING
                                                {
                                                    approvals.start(dup_req.id, dseq, dup_req, da);
                                                } else {
                                                    approvals.skip(dseq);
                                                    reply(write, dup_req.id, Err(t!("Too many outstanding calls")))
                                                        .await?;
                                                }
                                            } else {
                                                reply(write, dup_req.id, Err(t!("Not approved"))).await?;
                                            }
                                        }
                                    }
                                }
                            }
                            SaveOutcome::Failed|SaveOutcome::Stale|SaveOutcome::Invalidated=>{
                                approvals.cancel_id(request_id);
                                client.post(Notice::SaveFailed(request_id))?;
                                reply(write,request_id,Err(t!("Not approved"))).await?;
                            }
                            SaveOutcome::Revoked=>{
                                approvals.cancel_id(request_id);
                                if fresh_gen&&!client.events.is_closed(){
                                    let _=client.post(Notice::SaveFailed(request_id));
                                }
                                reply(write,request_id,Err(t!("Not approved"))).await?;
                            }
                            SaveOutcome::CleanupFailed=>{
                                // The record this approval created may still
                                // exist. Disable persistent grants and fail
                                // closed; never let a later check reuse it.
                                approvals.cancel_id(request_id);
                                invalidate_grants(&mut grants,&view_gen);
                                session_grants.clear();
                                if !client.events.is_closed(){
                                    let _=client.post(Notice::SaveFailed(request_id));
                                }
                                reply(write,request_id,Err(t!("Not approved"))).await?;
                            }
                        }
                    }
                }
            }
            (seq,(id,answer))=completed(&mut calls), if can_dispatch && !calls.is_empty()=>{
                calls.remove(&seq);
                call_ids.remove(&id);
                let synced_appids = collection_sync_appids.remove(&id);
                let native_collection = native_collection_replies.remove(&id);
                let issued = call_gens.remove(&seq).unwrap_or(0);
                if client.events.is_closed() {
                    let _ = fence.close();
                    return Ok(());
                }
                let Some(answer) = fence.accept_reply(issued, answer) else {
                    if native_collection { projection.cancel_native(Some(id)); }
                    continue;
                };
                if let Some(trace) = armada_trace.as_mut() {
                    // This exact own getter uses the unprojected Session result
                    // in both consent modes. An error does not prove a backend reply.
                    trace.native_result(id, issued, &answer);
                }
                let result=match answer{
                    Ok(v)=>Ok(v),
                    Err(CallError::Loader(loader::Failure::Timeout))=>{
                        if !fixture
                            && !npu_locked
                            && let Some(report) = hooks.on_fault.as_ref()
                        {
                            report(plugin_name, true);
                        }
                        Err(t!("Plugin timed out. Check the result before retrying."))
                    }
                    Err(CallError::Loader(_))=>Err(t!("Plugin call failed")),
                    Err(CallError::Service(msg))=>Err(msg),
                };
                if native_collection {
                    match result {
                        Ok(value) => send_native_collection_commit(write, &mut info, id, value).await?,
                        Err(why) => reply(write, id, Err(why)).await?,
                    }
                    projection.cancel_native(Some(id));
                    continue;
                }
                let collection_snapshot = if let (Some(appids), Ok(val)) = (synced_appids, result.as_ref()) {
                    refresh_collections_snapshot(&mut info, val, &appids)
                } else {
                    None
                };
                reply(write,id,result).await?;
                if let Some(snapshot) = collection_snapshot {
                    send(write, json!({"action": "update", "data": snapshot})).await?;
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_fixture_for_test(
    plugin: &Plugin,
    info: Value,
    client: &Client,
    actions: &mut mpsc::Receiver<Action>,
    write: &mpsc::Sender<Value>,
    receive: &mut mpsc::Receiver<renderer::Event>,
    hooks: RuntimeHooks,
) -> R<()> {
    serve_fixture_with_live_ticks_for_test(
        plugin, info, client, actions, write, receive, hooks, None,
    ).await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_fixture_with_live_ticks_for_test(
    plugin: &Plugin,
    info: Value,
    client: &Client,
    actions: &mut mpsc::Receiver<Action>,
    write: &mpsc::Sender<Value>,
    receive: &mut mpsc::Receiver<renderer::Event>,
    hooks: RuntimeHooks,
    manual_ticks: Option<mpsc::Receiver<tokio::sync::oneshot::Sender<()>>>,
) -> R<()> {
    let projection = services::tech::ViewLease::bind(&info, None, &plugin.name);
    serve(
        plugin,
        None,
        false,
        false,
        false,
        None,
        info,
        client,
        actions,
        write,
        receive,
        None,
        Prepared::Off,
        None,
        hooks,
        projection,
        false,
        false,
        manual_ticks.map(LiveSyncTick::Manual),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tech_collection_receipt_precedes_same_commit_exact_projection() {
        let mut info = json!({
            "accountScope":"local-test", "apps":[{"appid":10},{"appid":20},{"appid":30}],
            "collections":[{"id":"0","name":"Old","appids":[10,20]}, {"id":"1","name":"Other","appids":[10]}],
        });
        let (tx, mut rx) = mpsc::channel(4);
        let row = json!({"id":"0","name":"Old","appids":[20,30]});
        let receipt = json!({"ok":true,"id":"0","name":"Old","count":2,"appids":[20,30]});
        send_native_collection_commit(&tx, &mut info, 19, json!({"receipt":receipt,"projection":row})).await.unwrap();
        let reply = rx.recv().await.unwrap();
        let update = rx.recv().await.unwrap();
        assert_eq!(reply["action"], "reply");
        assert_eq!(reply["data"]["id"], 19);
        assert_eq!(reply["data"]["result"], receipt);
        assert_eq!(update["action"], "update");
        assert_eq!(update["data"]["collections"], json!([row,{"id":"1","name":"Other","appids":[10]}]));
        assert_eq!(info["collections"], update["data"]["collections"]);

        let deleted = json!({"ok":true,"id":"0","name":"Old","count":0,"appids":[],"deleted":true});
        send_native_collection_commit(&tx, &mut info, 20, json!({"receipt":deleted,"projection":null})).await.unwrap();
        assert_eq!(rx.recv().await.unwrap()["data"]["result"], deleted);
        let update = rx.recv().await.unwrap();
        assert_eq!(update["data"]["collections"], json!([{"id":"1","name":"Other","appids":[10]}]));
        assert_eq!(info["collections"], update["data"]["collections"]);
    }

    #[tokio::test]
    async fn w26b_graceful_close_is_awaited_once_even_on_setup_failure() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let mut session = Some(&calls);
        let err = Err::<(), _>(Fault::Renderer);
        let returned = close_owned_session(&mut session, err, |count| async move {
            tokio::task::yield_now().await;
            count.set(count.get() + 1);
        }).await;
        assert_eq!(returned, err);
        assert!(session.is_none());
        assert_eq!(calls.get(), 1);
        close_owned_session(&mut session, (), |_| async { panic!("double close") }).await;
    }

    #[test]
    fn p02b05_qa_support_classes_never_coerce_or_unwrap_a_result() {
        for (value, expected) in [
            (json!({"panelCalibrationSupported":true}), "true"),
            (json!({"panelCalibrationSupported":false}), "false"),
            (json!({"device":{"panelCalibrationSupported":true}}), "missing"),
            (json!({"panelCalibrationSupported":"false"}), "wrong-type"),
            (json!(null), "not-object"),
        ] {
            assert_eq!(armada_support_class(&value), expected);
        }
    }

    #[test]
    fn p02b05_qa_records_host_rejection_once_without_loader_support() {
        let mut trace = Some(ArmadaQaTrace { view: 1, count: 0, seq: 0, pending: BTreeMap::new(), ui: None, ui_enabled: true });
        let req = Request { id: 1, method: "get_device_config".into(),
            args: Vec::new(), target: RequestTarget::Loader };
        trace.as_mut().unwrap().request(&req, 2);
        armada_qa_host_reject(&mut trace, 1, 3, ArmadaQaHostReject::AccessDenied);
        armada_qa_host_reject(&mut trace, 99, 2, ArmadaQaHostReject::AccessDenied);
        assert_eq!(trace.as_ref().unwrap().seq, 1);
        armada_qa_host_reject(&mut trace, 1, 2, ArmadaQaHostReject::AccessDenied);
        armada_qa_host_reject(&mut trace, 1, 2, ArmadaQaHostReject::PriorDenial);
        let trace = trace.as_mut().unwrap();
        trace.native_result(1, 2, &Ok(json!({"panelCalibrationSupported":true})));
        trace.renderer_result(&json!({"id":1,"class":"true"}), 2);
        trace.ui_result(&json!({"id":1,"class":"loaded-true"}), 2);
        assert_eq!(trace.seq, 2);
        assert!(matches!(trace.pending.get(&1).copied(), Some((2, Some(ArmadaQaNativeReceipt::Failure)))));
        trace.renderer_result(&json!({"id":1,"class":"error"}), 2);
        trace.renderer_result(&json!({"id":1,"class":"error"}), 2);
        assert_eq!(trace.seq, 3);
        assert!(trace.pending.is_empty());
        assert!(trace.ui.is_none());
    }

    #[test]
    fn p02b05_qa_drops_foreign_stale_and_duplicate_receipts() {
        let mut trace = ArmadaQaTrace { view: 1, count: 0, seq: 0, pending: BTreeMap::new(), ui: None, ui_enabled: true };
        let mut req = Request {
            id: 1, method: "get_device_config".into(), args: Vec::new(), target: RequestTarget::Loader,
        };
        let receipt = json!({"id":1,"class":"true","unused":"synthetic secret"});
        trace.request(&req, 2);
        trace.renderer_result(&receipt, 2); // No successful native result yet.
        trace.native_result(1, 3, &Ok(json!({})));
        trace.renderer_result(&json!({"id":99,"class":"timeout"}), 2);
        assert_eq!(trace.seq, 1);
        trace.native_result(1, 2, &Ok(json!({"panelCalibrationSupported":true})));
        trace.renderer_result(&receipt, 3);
        trace.renderer_result(&json!({"id":1,"class":"untrusted value"}), 2);
        assert_eq!(trace.seq, 2);
        trace.renderer_result(&receipt, 2);
        trace.renderer_result(&receipt, 2);
        assert_eq!(trace.seq, 3);
        assert!(trace.pending.is_empty());
        for id in 2..=20 {
            req.id = id;
            trace.request(&req, 2);
        }
        assert_eq!(trace.count, 16);
        assert_eq!(trace.pending.len(), 15);
    }

    #[test]
    fn p02b05_ui_trace_requires_same_exact_settled_attempt_and_ordered_fixed_classes() {
        let mut trace = ArmadaQaTrace { view: 1, count: 0, seq: 0, pending: BTreeMap::new(), ui: None, ui_enabled: true };
        let mut req = Request { id: 1, method: "get_device_config".into(),
            args: Vec::new(), target: RequestTarget::Loader };
        let note = |id, class| json!({"id":id,"class":class,"raw":"never copied"});
        trace.request(&req, 2);
        trace.ui_result(&note(1,"loaded-true"), 2);
        assert_eq!(trace.seq, 1);
        trace.native_result(1, 2, &Ok(json!({"panelCalibrationSupported":true})));
        trace.renderer_result(&note(1,"true"), 2);
        trace.ui_result(&note(1,"row-layout-present"), 2);
        trace.ui_result(&note(1,"loaded-true"), 3);
        trace.ui_result(&note(2,"loaded-true"), 2);
        assert_eq!(trace.seq, 3);
        for class in ["loaded-false", "loaded-true", "panel-true", "row-built", "row-layout-present"] {
            trace.ui_result(&note(1,class), 2);
            trace.ui_result(&note(1,class), 2);
        }
        assert_eq!(trace.seq, 8);
        req.id = 2;
        trace.request(&req, 2);
        trace.ui_result(&note(1,"panel-other"), 2);
        assert_eq!(trace.seq, 9);
        trace.clear_context();
        trace.renderer_result(&note(2,"true"), 3);
        assert!(trace.ui.is_none());
        assert_eq!(trace.seq, 9);
        trace.ui_enabled = false;
        trace.request(&req, 3);
        trace.native_result(2, 3, &Ok(json!({"panelCalibrationSupported":true})));
        trace.renderer_result(&note(2,"true"), 3);
        trace.ui_result(&note(2,"loaded-true"), 3);
        assert!(trace.ui.is_none());
        assert_eq!(trace.seq, 12);
    }

    #[test]
    fn armada_initial_dispatch_requires_fresh_native_ticket_and_exact_identity() {
        let mut p = Plugin {
            name: ARMADA_PLUGIN.into(), version: Some("0.1.0".into()), api_version: Some(1),
            root: true, status: super::super::super::inventory::Status::Loaded,
            loaded_version: Some("0.1.0".into()),
        };
        let mut r = Request { id: 1, method: "get_initial_config".into(), args: vec![], target: RequestTarget::Loader };
        let native = Approval::ExplicitConfirm(9);
        assert_eq!(armada_initial_sequence(&p, &r, &native), Some(9));
        assert_eq!(armada_initial_sequence(&p, &r, &Approval::Confirmed(9)), Some(9));
        assert!(armada_initial_sequence(&p, &r, &Approval::Automatic).is_none());
        r.target = RequestTarget::LoaderLegacy;
        assert_eq!(armada_initial_sequence(&p, &r, &native), Some(9));
        r.args.push(json!({}));
        assert!(!reviewed_armada_initial(&p, &r));
        r.args.clear();
        r.target = RequestTarget::CrossPlugin { target_plugin: ARMADA_PLUGIN.into(), legacy: false, turnip_game: None };
        assert!(!reviewed_armada_initial(&p, &r));
        r.target = RequestTarget::Loader;
        for method in ["stop_ssh", "set_companion_locked", "set_tdp", "reboot", "suspend",
                       "clear_cache", "check_updates", "set_npu_profile", "get_panel_state"] {
            r.method = method.into();
            assert!(!reviewed_armada_initial(&p, &r), "{method}");
        }
        r.method = "get_initial_config".into();
        p.loaded_version = None;
        assert!(!reviewed_armada_initial(&p, &r));
        p.loaded_version = Some("0.2.0".into());
        p.version = p.loaded_version.clone();
        assert!(!reviewed_armada_initial(&p, &r));
        p.version = Some("0.1.0".into());
        p.loaded_version = p.version.clone();
        p.api_version = Some(2);
        assert!(!reviewed_armada_initial(&p, &r));
        p.api_version = Some(1);
        p.name = LSFG_PLUGIN.into();
        assert!(!reviewed_armada_initial(&p, &r));
    }

    fn req(id: u64) -> Request {
        Request {
            id,
            method: "example".into(),
            args: vec![json!(1)],
            target: RequestTarget::Loader,
        }
    }

    #[test]
    fn wave15a_prequeue_local_poll_bounds_and_cache_only_shape() {
        assert_eq!(lsfg_panel_args(&[json!(5)],Some(5)),Some(5));
        for args in [vec![json!(6)],vec![json!(-1)],vec![json!(1_u64<<32)],vec![json!(5),json!(5)]] {
            assert_eq!(lsfg_panel_args(&args,Some(5)),None);
        }
        assert!(initial_vela_poll(false,"update_state",&[]));
        assert!(initial_vela_poll(false,"update_state",&[json!(true)]));
        assert!(!initial_vela_poll(true,"update_state",&[json!(true)]));
        assert!(!initial_vela_poll(false,"update_check",&[]));
        assert!(!initial_vela_poll(false,"update_state",&[json!(1)]));
    }

    #[test]
    fn wave15a_one_shot_clash_read_schema_is_exact() {
        let request = |url: &str, method: &str| LoopbackHttpRequest {
            url:url.into(),method:method.into(),headers:vec![],body:None
        };
        assert_eq!(clash_http_path(&request("http://127.0.0.1:9090/configs","GET")).as_deref(),Some("/configs"));
        for (u,m) in [("http://127.0.0.1:9090/configs","PATCH"),("http://127.0.0.1:9090/secret","GET"),
            ("http://127.0.0.1:9090/configs?key=value","GET"),("http://localhost:8887/configs","GET")] {
            assert!(clash_http_path(&request(u,m)).is_none());
        }
        assert!(clash_logs_private("get_subscription_list"));
        assert!(!clash_logs_private("get_core_status"));
    }

    #[test]
    fn npu_profile_can_only_be_routed_to_per_request_native_review() {
        let mut r = Request { id: 10, method: "set_npu_profile".into(),
            args: vec![json!("balanced")], target: RequestTarget::Loader };
        assert!(power_confirm_route(&r, true, || true, || Access::Confirm));
        assert!(!power_confirm_route(&r, false, || true, || Access::Confirm));
        assert!(!power_confirm_route(&r, true, || false, || Access::Confirm));
        assert!(!power_confirm_route(&r, true, || true, || Access::Denied));
        assert!(!power_confirm_route(&r, true, || true, || Access::ReadOnly));
        r.target = RequestTarget::LoaderLegacy;
        assert!(!power_confirm_route(&r, true, || true, || Access::Confirm));
    }

    #[test]
    fn session_sweep_ignores_cross_plugin_special_and_stale_requests() {
        let mut queue = Queue::default();
        let now = Instant::now();
        for (id, method) in [(1, "get_compat_applied"), (2, "get_installed_games"), (3, "stop_ssh"),
                (4, "get_installed_games"), (5, "get_installed_games")] {
            let mut req = req(id);
            req.method = method.into();
            req.args.clear();
            if id == 4 { req.target = RequestTarget::CrossPlugin { target_plugin: "Other".into(), legacy: false, turnip_game: None }; }
            queue.ask(req, now).unwrap();
        }
        queue.pending.get_mut(&5).unwrap().context_gen = 0;
        let ids = queue.session_candidates(|r| matches!(r.method.as_str(), "get_compat_applied" | "get_installed_games"));
        assert_eq!(ids, [1, 2]);
        for id in ids { assert!(queue.decide(id, true, now).unwrap().1.is_some()); }
        assert_eq!(queue.pending.keys().copied().collect::<Vec<_>>(), [3, 4, 5]);
    }

    #[test]
    fn request_ids_are_unique_across_both_channels() {
        let mut q = Queue::default();
        for id in [json!(-1), json!(0), json!("42"), json!(MAX_ID + 1)] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
        assert_eq!(q.id(&json!({"id":7})).unwrap(), 7);
        for id in [5, 7] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
    }

    #[test]
    fn review_is_bound_to_current_call_and_expires() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=4 {
            q.ask(req(id), now).unwrap();
        }
        assert!(q.decide(1, false, now).unwrap().1.is_none());
        assert!(q.decide(1, true, now).is_none());
        // A queued request keeps its own deadline even if the first was rejected.
        let second = now + REVIEW + REVIEW_STEP;
        assert!(q.decide(2, true, second).unwrap().1.is_none());
        assert!(q.decide(2, true, second).is_none());
        for id in 3..=4 {
            let (request, Some(Approval::Confirmed(seq))) = q.decide(id, true, second).unwrap() else {
                panic!()
            };
            assert_eq!(request.id, id);
            assert_eq!(request.args, vec![json!(1)]);
            assert_eq!(seq, id - 2);
            assert!(q.decide(id, true, second).is_none());
        }
    }

    #[test]
    fn a_single_call_expires_exactly_at_its_deadline() {
        let now = Instant::now();
        let mut q = Queue::default();
        let review = q.ask(req(1), now).unwrap();
        assert_eq!(review.until, now + REVIEW);
        assert!(q.decide(1, true, review.until).unwrap().1.is_none());
        assert!(q.decide(1, true, review.until).is_none());
        let next = q.ask(req(2), review.until).unwrap();
        assert!(q.decide(2, true, next.until - Duration::from_nanos(1)).unwrap().1.is_some());
    }

    #[test]
    fn a_burst_of_calls_leaves_time_for_each_question_but_never_waits_forever() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=PENDING as u64 {
            let review = q.ask(req(id), now).unwrap();
            assert_eq!(
                review.until.duration_since(now),
                (REVIEW + REVIEW_STEP * (id as u32 - 1)).min(REVIEW_MAX),
            );
        }
        assert!(q.ask(req(17), now).is_none());
        assert_eq!(q.pending[&16].until, now + REVIEW_MAX);
        for id in 1..=PENDING as u64 {
            let (_, approval) = q.decide(id, true, now + Duration::from_secs(3 * id)).unwrap();
            assert!(matches!(approval, Some(Approval::Confirmed(seq)) if seq==id));
        }
    }

    #[test]
    fn cancellation_is_local_and_cannot_suppress_future_calls() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=3 {
            q.id(&json!({"id":id})).unwrap();
            q.ask(req(id), now).unwrap();
        }
        for id in [json!(4), json!(0), json!("2"), json!(-1)] {
            assert!(q.cancel(&json!({"id":id})).is_err());
        }
        for _ in 0..2 {
            assert_eq!(q.cancel(&json!({"id":2})).unwrap(), 2);
        }
        assert!(q.decide(2, true, now).is_none());
        assert!(q.decide(1, true, now).unwrap().1.is_some());
        assert!(q.decide(3, true, now).unwrap().1.is_some());
        assert_eq!(q.id(&json!({"id":4})).unwrap(), 4);
    }

    #[tokio::test]
    async fn removing_a_call_immediately_closes_only_its_response_channel() {
        let (first, a) = tokio::sync::oneshot::channel::<u64>();
        let (last, b) = tokio::sync::oneshot::channel();
        let mut calls = BTreeMap::from([(1, Box::pin(a)), (2, Box::pin(b))]);
        assert!(!first.is_closed());
        calls.remove(&1);
        assert!(first.is_closed());
        assert!(!last.is_closed());
        last.send(22).unwrap();
        let (id, value) = completed(&mut calls).await;
        assert_eq!((id, value.unwrap()), (2, 22));
    }

    #[test]
    fn external_url_review_and_audit_mask_but_approved_request_is_exact() {
        let url = "http://127.0.0.1:9090/ui/yacd/?hostname=127.0.0.1&port=9090&secret=synthetic-wave10";
        let expected = "http://127.0.0.1:9090/ui/yacd/?hostname=127.0.0.1&port=9090&secret=[REDACTED]";
        let args = vec![json!({"url": url})];
        let req = Request { id: 9, method: "open_external_url".into(), args: args.clone(),
            target: RequestTarget::HostService { service_method: "open_external_url".into(), service_args: args[0].clone() } };
        let mut queue = Queue::default();
        let now = Instant::now();
        let review = queue.ask(req, now).expect("review available");
        let audit = format_rpc_log("Fixture", "open_external_url", &args, None);
        for text in [&review.args, &audit] {
            assert!(text.contains(expected));
            assert!(!text.contains("synthetic-wave10"));
        }
        let (req, approval) = queue.decide(9, true, now).expect("user decision");
        assert!(approval.is_some());
        assert_eq!(req.args, args);
        assert!(matches!(req.target, RequestTarget::HostService { service_args, .. } if service_args == args[0]));
    }

    #[test]
    fn no_confirmation_for_clipped_or_bidi_parameters() {
        // 2 KiB JSON payload passes reviewable with bounded preview; >64 KiB & bidi rejected.
        let payload_2k = reviewable(&[json!("x".repeat(2048))]).expect("2 KiB payload must be reviewable");
        assert!(payload_2k.contains("bytes)"));
        assert!(reviewable(&[json!("x".repeat(standard::MAX_REVIEWABLE_ARGS_BYTES + 1))]).is_none());
        assert!(reviewable(&[json!("\u{202e}ok")]).is_none());
        assert_eq!(reviewable(&[json!("画面")]).unwrap(), r#"["画面"]"#);
    }

    #[test]
    fn repeat_denial_suppresses_duplicates_and_resets_on_new_queue() {
        let mut q = Queue::default();
        let now = Instant::now();
        let make = |id, method: &str, arg: i32| Request {
            id,
            method: method.into(),
            args: vec![json!(arg)],
            target: RequestTarget::Loader,
        };
        assert!(q.ask(make(1, "poll", 1), now).is_some());
        assert!(q.ask(make(2, "poll", 1), now).is_some());
        assert!(q.ask(make(3, "poll", 2), now).is_some());
        assert!(q.ask(make(4, "other", 1), now).is_some());
        assert!(q.ask(make(5, "poll", 1), now).is_some());

        let (denied_req, approval) = q.decide(1, false, now).unwrap();
        assert!(approval.is_none());
        assert_eq!(q.deny(&denied_req.method, &denied_req.args), vec![2, 5]);
        assert!(q.is_denied("poll", &[json!(1)]));
        assert!(q.decide(2, true, now).is_none());
        assert!(q.decide(5, true, now).is_none());
        assert!(q.ask(make(6, "poll", 1), now).is_none());

        // Different args or method remain reviewable and approvable.
        assert!(q.decide(3, true, now).unwrap().1.is_some());
        assert!(q.decide(4, true, now).unwrap().1.is_some());
        assert!(q.ask(make(7, "poll", 2), now).is_some());
        assert!(q.ask(make(8, "other", 1), now).is_some());

        // Fresh reopen (new Queue) resets denials; only then is the same request
        // reviewable again, and it still requires an explicit approval.
        let mut reopened = Queue::default();
        assert!(!reopened.is_denied("poll", &[json!(1)]));
        assert!(reopened.ask(make(1, "poll", 1), now).is_some());
    }

    #[test]
    fn repeat_denial_table_is_bounded() {
        let mut q = Queue::default();
        for i in 0..(DENIED_LIMIT + 5) {
            assert!(q.deny("poll", &[json!(i)]).is_empty());
        }
        assert_eq!(q.denied.len(), DENIED_LIMIT);
        assert!(!q.is_denied("poll", &[json!(0)]));
        assert!(!q.is_denied("poll", &[json!(4)]));
        assert!(q.is_denied("poll", &[json!(5)]));
        assert!(q.is_denied("poll", &[json!(DENIED_LIMIT + 4)]));
    }

    #[test]
    fn approval_sequence_is_shared_by_remember_once_and_replay() {
        let mut q = Queue::default();
        let now = Instant::now();

        // Saved-grant replay consumes sequence 1.
        let (seq, approval) = q.next_approval();
        assert_eq!(seq, 1);
        assert!(matches!(approval, Approval::Confirmed(1)));

        // One-shot approval consumes sequence 2.
        let one_shot = q.ask_with(req(1), now, false).unwrap();
        assert!(!one_shot.persistent);
        assert!(matches!(q.decide(1, true, now).unwrap().1, Some(Approval::Confirmed(2))));

        // Rememberable review returns a fresh deadline and persistent=true; the
        // caller reserves sequence 3 when the user clicks Always allow.
        let review = q.ask_with(req(2), now, true).unwrap();
        assert!(review.persistent);
        let (_, fresh) = q.take_remember(2, now).unwrap();
        assert_eq!(fresh, Some((review.until, true, None)));
        let (seq, approval) = q.next_approval();
        assert_eq!(seq, 3);
        assert!(matches!(approval, Approval::Confirmed(3)));
        assert!(q.take_remember(2, now).is_none());

        // Expired remember request is rejected; non-persistent review reports persistent=false.
        let expired = q.ask_with(req(3), now, true).unwrap();
        assert_eq!(q.take_remember(3, expired.until).unwrap().1, None);
        let non_persistent = q.ask_with(req(4), now, false).unwrap();
        assert_eq!(q.take_remember(4, now).unwrap().1, Some((non_persistent.until, false, None)));

        // A persistent review carries the basis captured when the sheet was
        // created; take_remember returns it for the save.
        let timed = req(5);
        let pretty = reviewable(&timed.args).unwrap();
        let review = q.ask_checked(timed, pretty, now, true, Some(42)).unwrap();
        assert_eq!(
            q.take_remember(5, now).unwrap().1,
            Some((review.until, true, Some(42)))
        );
    }

    #[test]
    fn approvals_dispatch_in_approval_order_even_when_saves_finish_out_of_order() {
        let mut a = Approvals::default();
        // Review #1 (Always allow, seq 1) is still saving; review #2 (Allow once,
        // seq 2) is already approved; review #3 (Always allow, seq 3) is saving.
        a.reserve(11, 1);
        a.start(21, 2, req(21), Approval::Confirmed(2));
        a.reserve(31, 3);
        // Nothing may overtake the pending first approval.
        assert!(a.take_ready().is_none());

        // #1 commits after #2 was approved; dispatch order is still 1, 2.
        a.complete(1, req(11), Approval::Confirmed(1));
        let (first, approval) = a.take_ready().unwrap();
        assert_eq!(first.id, 11);
        assert!(matches!(approval, Approval::Confirmed(1)));
        let (second, _) = a.take_ready().unwrap();
        assert_eq!(second.id, 21);
        // #3 was cancelled while still saving: it is skipped, never dispatched.
        a.cancel_id(31);
        assert!(a.take_ready().is_none());
        assert_eq!(a.pending_len(), 0);

        // Out-of-order save completions still respect the barrier.
        let mut b = Approvals::default();
        b.reserve(10, 1);
        b.reserve(20, 2);
        b.complete(2, req(20), Approval::Confirmed(2));
        assert!(b.take_ready().is_none());
        b.complete(1, req(10), Approval::Confirmed(1));
        assert_eq!(b.take_ready().unwrap().0.id, 10);
        assert_eq!(b.take_ready().unwrap().0.id, 20);
    }

    #[test]
    fn denying_identical_request_cancels_waiting_approvals_only() {
        let mut a = Approvals::default();
        a.reserve(1, 1);
        a.start(
            2,
            2,
            Request {
                id: 2,
                method: "set_x".into(),
                args: vec![json!(1)],
                target: RequestTarget::Loader,
            },
            Approval::Confirmed(2),
        );
        a.start(
            3,
            3,
            Request {
                id: 3,
                method: "set_y".into(),
                args: vec![json!(1)],
                target: RequestTarget::Loader,
            },
            Approval::Confirmed(3),
        );
        assert_eq!(a.cancel_matching("set_x", &[json!(1)]), vec![2]);
        a.complete(1, req(1), Approval::Confirmed(1));
        // The matching approval is gone; the unrelated one still dispatches.
        assert_eq!(a.take_ready().unwrap().0.id, 1);
        assert_eq!(a.take_ready().unwrap().0.id, 3);
    }

    #[test]
    fn save_token_revokes_on_deadline_close_generation_and_drop() {
        let now = Instant::now();
        let until = now + REVIEW;
        let view_gen = ViewGen::new();
        let (tx, rx) = mpsc::channel::<Notice>(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::clone(&cancelled),
        };
        assert!(token.is_valid_at(now));
        assert!(token.is_valid_at(until - Duration::from_nanos(1)));
        assert!(!token.is_valid_at(until));

        // Disarmed guard does not revoke; armed guard revokes on drop.
        {
            let mut guard = CancelOnDrop::new(Arc::clone(&cancelled));
            guard.disarm();
        }
        assert!(token.is_valid_at(now));
        {
            let _guard = CancelOnDrop::new(Arc::clone(&cancelled));
        }
        assert!(!token.is_valid_at(now));

        // Generation advance and ViewGen drop revoke pending tokens.
        let fresh_cancel = Arc::new(AtomicBool::new(false));
        let token2 = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::clone(&fresh_cancel),
        };
        assert!(token2.is_valid_at(now));
        view_gen.advance();
        assert!(!token2.is_valid_at(now));

        let token3 = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(token3.is_valid_at(now));
        drop(view_gen);
        assert!(!token3.is_valid_at(now));

        // Closing the Notice receiver revokes even if generation and cancel flag are untouched.
        let view_gen2 = ViewGen::new();
        let token4 = SaveToken {
            until,
            events: tx,
            generation: view_gen2.shared(),
            expected_gen: view_gen2.active(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(token4.is_valid_at(now));
        drop(rx);
        assert!(!token4.is_valid_at(now));
    }

    #[test]
    fn cleanup_outcomes_distinguish_failure_and_invalidate_grants() {
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::Failed),
            SaveOutcome::CleanupFailed
        ));
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::Removed),
            SaveOutcome::Revoked
        ));
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::NotFound),
            SaveOutcome::Revoked
        ));
        assert!(is_cleanup_failure(grants::RevokeOutcome::Failed));
        assert!(!is_cleanup_failure(grants::RevokeOutcome::Removed));
        assert!(!is_cleanup_failure(grants::RevokeOutcome::NotFound));

        let view_gen = ViewGen::new();
        let before = view_gen.active();
        let mut slots = Some(());
        assert!(invalidate_grants(&mut slots, &view_gen));
        assert!(slots.is_none());
        assert_eq!(view_gen.active(), before + 1);
        let after = view_gen.active();
        let mut empty: Option<()> = None;
        assert!(!invalidate_grants(&mut empty, &view_gen));
        assert_eq!(view_gen.active(), after);
    }

    #[test]
    fn only_live_declared_identity_refreshes_a_stale_snapshot() {
        use super::super::super::inventory::Status;
        let mut p = Plugin { name: "Wine Cellar".into(), version: Some("0.1.7".into()),
            api_version: Some(1), root: false, status: Status::Unknown, loaded_version: None };
        assert!(refreshed_declared_snapshot(&p, false).is_none());
        let live = refreshed_declared_snapshot(&p, true).unwrap();
        assert_eq!(live.status, Status::Loaded);
        assert_eq!(live.loaded_version, p.version);
        assert_eq!(p.status, Status::Unknown);
        p.status = Status::Disabled;
        assert!(refreshed_declared_snapshot(&p, true).is_none());
        p.status = Status::Unknown;
        p.loaded_version = Some("0.0.0".into());
        assert!(refreshed_declared_snapshot(&p, true).is_none());
        p.loaded_version = None;
        p.name = "Other".into();
        assert!(refreshed_declared_snapshot(&p, true).is_none());
    }

    #[test]
    fn runtime_bridge_gate_fails_closed_for_fixture_preview_synthetic_or_missing_session() {
        assert!(runtime_bridge_ok(true, false, false, true, false));
        assert!(!runtime_bridge_ok(false, false, false, true, false), "caller disallowed");
        assert!(!runtime_bridge_ok(true, true, false, true, false), "fixture");
        assert!(!runtime_bridge_ok(true, false, true, true, false), "collection preview");
        assert!(!runtime_bridge_ok(true, false, false, false, false), "no loader session");
        assert!(!runtime_bridge_ok(true, false, false, true, true), "syntheticOnly info");
    }

    #[test]
    fn armada_panel_guard_stays_on_with_additive_collection_preview() {
        use super::super::super::inventory::Status;
        let mut p = Plugin {
            name: ARMADA_PLUGIN.into(), version: Some("0.1.0".into()),
            api_version: Some(1), root: false, status: Status::Loaded,
            loaded_version: Some("0.1.0".into()),
        };
        // The generic local bridge must still refuse a collection preview.
        // A verified owned native Loader session with that additive projection
        // nevertheless needs the typed reply and Cancel interlock.
        assert!(!runtime_bridge_ok(true, false, true, true, false));
        assert!(native_armada_panel_guard(&p, true, false, true, true, false));
        for (bridge, fixture, owner, session, synthetic) in [
            (false, false, true, true, false),
            (true, true, true, true, false),
            (true, false, false, true, false),
            (true, false, true, false, false),
            (true, false, true, true, true),
        ] {
            assert!(!native_armada_panel_guard(&p, bridge, fixture, owner, session, synthetic));
        }
        // Unknown inventory status is allowed only with a live verified session.
        p.status = Status::Unknown;
        p.loaded_version = None;
        assert!(native_armada_panel_guard(&p, true, false, true, true, false));
        p.loaded_version = Some("0.0.9".into());
        assert!(!native_armada_panel_guard(&p, true, false, true, true, false));
        p.loaded_version = None;
        for status in [Status::Disabled, Status::Missing] {
            p.status = status;
            assert!(!native_armada_panel_guard(&p, true, false, true, true, false));
        }
        p.status = Status::Loaded;
        p.version = Some("0.2.0".into());
        assert!(!native_armada_panel_guard(&p, true, false, true, true, false));
        p.version = Some("0.1.0".into());
        p.api_version = Some(2);
        assert!(!native_armada_panel_guard(&p, true, false, true, true, false));
        p.api_version = Some(1);
        p.name = "Armada Store".into();
        assert!(!native_armada_panel_guard(&p, true, false, true, true, false));
    }

    #[test]
    fn emulation_shortcut_guard_requires_exact_verified_original_document() {
        use super::super::super::inventory::Status;
        let mut plugin = Plugin {
            name: "Armada Emulation".into(),
            version: Some("0.1.2".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("0.1.2".into()),
        };
        for (bridge, fixture, owner, session, synthetic) in [
            (true, false, true, true, false),
            (false, false, true, true, false),
            (true, true, true, true, false),
            (true, false, false, true, false),
            (true, false, true, false, false),
            (true, false, true, true, true),
        ] {
            assert_eq!(
                native_emulation_shortcut_guard(
                    &plugin,
                    EMULATION_ASYNC_SHORTCUT_SOURCE,
                    bridge,
                    fixture,
                    owner,
                    session,
                    synthetic,
                ),
                bridge && !fixture && owner && session && !synthetic
            );
        }
        assert!(!native_emulation_shortcut_guard(
            &plugin, "other", true, false, true, true, false
        ));
        plugin.loaded_version = Some("0.1.1".into());
        assert!(!native_emulation_shortcut_guard(
            &plugin, EMULATION_ASYNC_SHORTCUT_SOURCE, true, false, true, true, false
        ));
        plugin.loaded_version = Some("0.1.2".into());
        plugin.name = "Armada Store".into();
        assert!(!native_emulation_shortcut_guard(
            &plugin, EMULATION_ASYNC_SHORTCUT_SOURCE, true, false, true, true, false
        ));
    }

    #[test]
    fn store_shortcut_guard_is_host_owned_and_only_published_for_the_audited_document() {
        use super::super::super::inventory::Status;
        let stock = Plugin {
            name: "Armada Store".into(), version: Some("0.2.0".into()), api_version: Some(1),
            root: true, status: Status::Loaded, loaded_version: Some("0.2.0".into()),
        };
        // Both directions: an input value is neither authority nor a veto; it
        // is stripped or replaced by the host boolean. Other options stay intact.
        let check = |plugin: &Plugin, hash: &str, eligible, owner, expected| {
            for input in [None, Some(json!(true)), Some(json!(false)), Some(json!("true")), Some(Value::Null)] {
                let mut data = json!({"armadaEmulationShortcutGuard": false, "strictConsent": true});
                if let Some(input) = input { data["armadaStoreShortcutGuard"] = input; }
                publish_store_shortcut_guard(data.as_object_mut().unwrap(), plugin, hash, eligible, owner);
                let mut want = json!({"armadaEmulationShortcutGuard": false, "strictConsent": true});
                if expected { want["armadaStoreShortcutGuard"] = Value::Bool(true); }
                assert_eq!(data, want, "{plugin:?}, eligible={eligible}, owner={owner:?}");
            }
        };
        let hash = STORE_ASYNC_SHORTCUT_SOURCE;
        let owner = Some(42);
        for (bridge, fixture, preview, session, synthetic, expected) in [
            (true, false, false, true, false, true),
            (false, false, false, true, false, false),
            (true, true, false, true, false, false),
            (true, false, true, true, false, false),
            (true, false, false, false, false, false),
            (true, false, false, true, true, false),
        ] {
            let eligible = runtime_bridge_ok(bridge, fixture, preview, session, synthetic);
            check(&stock, hash, eligible, owner, expected);
        }
        check(&stock, hash, true, None, false);
        check(&stock, hash, true, Some(0), false);
        check(&stock, EMULATION_ASYNC_SHORTCUT_SOURCE, true, owner, false);
        check(&stock, "", true, owner, false);
        for plugin in [
            Plugin { name: "Armada Emulation".into(), ..stock.clone() },
            Plugin { version: Some("0.2.1".into()), loaded_version: Some("0.2.1".into()), ..stock.clone() },
            Plugin { version: None, loaded_version: None, ..stock.clone() },
            Plugin { api_version: Some(2), ..stock.clone() },
            Plugin { api_version: None, ..stock.clone() },
            Plugin { root: false, ..stock.clone() },
            Plugin { status: Status::Disabled, ..stock.clone() },
            Plugin { status: Status::Missing, ..stock.clone() },
            Plugin { loaded_version: Some("0.1.0".into()), ..stock.clone() },
        ] {
            check(&plugin, hash, true, owner, false);
        }
        // The initial inventory can be Unknown: only a subsequent live open
        // makes bridge_eligible true; a stale contrary version never qualifies.
        let initial = Plugin { status: Status::Unknown, loaded_version: None, ..stock };
        check(&initial, hash, true, owner, true);
        check(&initial, hash, false, owner, false);
    }

    #[test]
    fn shortcut_mutations_require_context_and_share_review_queue_gates() {
        let plugin = Plugin {
            name: "Armada Emulation".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: super::super::super::inventory::Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let ctx = shortcuts::Context::for_view(Some(42), &plugin, false, false).unwrap();
        let op = shortcuts::parse_request(
            "add_shortcut",
            &json!({
                "name": "Super Mario World",
                "exe": "/usr/bin/flatpak",
                "launch_options": "run org.libretro.RetroArch"
            }),
        )
        .unwrap();
        let request = Request {
            id: 1,
            method: op.grant_method().to_owned(),
            args: op.canonical_args(),
            target: RequestTarget::Shortcut(op),
        };
        assert!(!can_dispatch_confirm(&request, None, None, false));
        assert!(can_dispatch_confirm(&request, None, Some(&ctx), false));
        assert!(!can_dispatch_confirm(&request, None, Some(&ctx), true));
        assert!(reviewable(&request.args).is_some());

        let mut q = Queue::default();
        let now = Instant::now();
        let review = q.ask(request, now).unwrap();
        assert_eq!(review.method, "aurora_shortcut_add");
        let (denied, approval) = q.decide(1, false, now).unwrap();
        assert!(approval.is_none());
        assert!(q.deny(&denied.method, &denied.args).is_empty());
        assert!(q.is_denied(&denied.method, &denied.args));
    }

    #[test]
    fn game_switch_fence_invalidates_stale_rpcs_subscriptions_and_ignores_language_refresh() {
        let info = json!({
            "game": {"appid": 10},
            "viewedAppId": 10,
            "runtime": {"running": true},
            "language": "schinese"
        });
        let mut fence = ContextFence::new(&info);
        let gen_a = fence.generation();
        assert_eq!(fence.subscribe(101), Some(gen_a));
        assert_eq!(fence.subscribe(102), Some(gen_a));
        assert!(fence.has_subscription(101));

        // Language caption refresh must NOT drop subscriptions or bump generation.
        assert_eq!(
            fence.apply_page_action(&json!({"action": "update", "data": {"language": "english"}})),
            None
        );
        assert_eq!(fence.generation(), gen_a);
        assert!(fence.has_subscription(101));
        assert_eq!(fence.accept_reply(gen_a, "ok-a"), Some("ok-a"));

        // Switching selected detail-page game from 10 -> 20 drops subscriptions
        // and invalidates gen_a immediately.
        let dropped = fence
            .apply_page_action(&json!({"action": "update", "data": {"viewedAppId": 20}}))
            .unwrap();
        assert_eq!(dropped, vec![101, 102]);
        let gen_b = fence.generation();
        assert!(gen_b > gen_a);
        assert!(!fence.has_subscription(101));
        assert_eq!(fence.accept_reply(gen_a, "slow-a"), None);
        assert_eq!(fence.accept_reply(gen_b, "fresh-b"), Some("fresh-b"));

        // Switching running game from 10 -> 30 and then to Idle invalidates again.
        assert_eq!(fence.subscribe(201), Some(gen_b));
        let dropped = fence
            .apply_page_action(&json!({
                "action": "update",
                "data": {"game": {"appid": 30}, "runtime": {"running": true}}
            }))
            .unwrap();
        assert_eq!(dropped, vec![201]);
        let gen_c = fence.generation();
        assert!(gen_c > gen_b);
        assert_eq!(fence.accept_reply(gen_b, "slow-b"), None);

        assert_eq!(fence.subscribe(301), Some(gen_c));
        let dropped = fence
            .apply_page_action(&json!({
                "action": "update",
                "data": {"game": null, "runtime": {"running": false}}
            }))
            .unwrap();
        assert_eq!(dropped, vec![301]);
        let gen_idle = fence.generation();
        assert!(gen_idle > gen_c);
        assert_eq!(fence.accept_reply(gen_c, "slow-c"), None);

        // Plugin close drops all remaining subscriptions and permanently rejects replies.
        assert_eq!(fence.subscribe(401), Some(gen_idle));
        assert_eq!(fence.close(), vec![401]);
        assert!(!fence.has_subscription(401));
        assert_eq!(fence.accept_reply(gen_idle, "late-after-close"), None);
        assert_eq!(fence.subscribe(402), None);
    }

    #[test]
    fn game_switch_clears_pending_reviews_and_queued_approvals_without_reusing_ids() {
        let mut q = Queue::default();
        let mut approvals = Approvals::default();
        let now = Instant::now();
        for id in 1..=3 {
            assert_eq!(q.id(&json!({"id": id})).unwrap(), id);
            q.ask(req(id), now).unwrap();
        }
        let (req1, Some(Approval::Confirmed(seq1))) = q.decide(1, true, now).unwrap() else {
            panic!("expected confirmed approval");
        };
        approvals.start(req1.id, seq1, req1, Approval::Confirmed(seq1));
        let (seq2, _) = q.next_approval();
        approvals.reserve(2, seq2);

        // Game switch clears pending reviews and cancels all queued approvals,
        // while keeping request IDs and approval sequences strictly monotonic.
        let cleared_reviews = q.clear_pending();
        assert_eq!(cleared_reviews, vec![2, 3]);
        let mut cancelled_approvals = approvals.cancel_all();
        cancelled_approvals.sort_unstable();
        assert_eq!(cancelled_approvals, vec![1, 2]);
        assert!(approvals.take_ready().is_none());
        assert_eq!(approvals.pending_len(), 0);
        assert!(q.id(&json!({"id": 3})).is_err());

        // New approval for game B dispatches cleanly after skipped slots.
        assert_eq!(q.id(&json!({"id": 4})).unwrap(), 4);
        q.ask(req(4), now).unwrap();
        let (req4, Some(Approval::Confirmed(seq3))) = q.decide(4, true, now).unwrap() else {
            panic!("expected fresh approval");
        };
        approvals.start(req4.id, seq3, req4, Approval::Confirmed(seq3));
        let (dispatched, _) = approvals.take_ready().unwrap();
        assert_eq!(dispatched.id, 4);
    }

    #[tokio::test]
    async fn slow_game_a_rpc_dropped_on_game_switch_never_reaches_game_b() {
        let mut fence = ContextFence::new(&json!({"game": {"appid": 10}, "viewedAppId": 10, "runtime": {"running": true}}));
        let gen_a = fence.generation();
        let (tx_a, rx_a) = tokio::sync::oneshot::channel::<Value>();
        let mut calls: BTreeMap<u64, Pin<Box<tokio::sync::oneshot::Receiver<Value>>>> = BTreeMap::new();
        let mut call_gens: BTreeMap<u64, u64> = BTreeMap::new();
        calls.insert(1, Box::pin(rx_a));
        call_gens.insert(1, gen_a);

        // Switching to Game B drops Game A's in-flight call immediately.
        assert!(
            fence
                .apply_page_action(&json!({"action": "update", "data": {"game": {"appid": 20}}}))
                .is_some()
        );
        calls.clear();
        call_gens.clear();
        assert!(tx_a.is_closed());
        assert_eq!(fence.accept_reply(gen_a, json!({"from": "game-a"})), None);

        // Game B issues a fresh RPC under the new generation and receives its own reply.
        let gen_b = fence.generation();
        let (tx_b, rx_b) = tokio::sync::oneshot::channel::<Value>();
        calls.insert(2, Box::pin(rx_b));
        call_gens.insert(2, gen_b);
        tx_b.send(json!({"from": "game-b"})).unwrap();
        let (seq, answer) = completed(&mut calls).await;
        let issued = call_gens.remove(&seq).unwrap();
        assert_eq!(fence.accept_reply(issued, answer.unwrap()), Some(json!({"from": "game-b"})));
    }

    #[test]
    fn running_game_transitions_553420_to_70300_to_none_invalidate_pending_approvals() {
        let mut fence = ContextFence::with_owner(
            &json!({"game": null, "viewedAppId": null, "runtime": {"running": false}}),
            Some(76561198000011111),
        );
        let mut q = Queue::default();
        let mut approvals = Approvals::default();
        let now = Instant::now();

        // Phase 1: Idle -> pending Allow-Once review 1
        assert_eq!(fence.target().running_appid, None);
        assert_eq!(fence.target().running, Some(false));
        assert_eq!(q.id(&json!({"id": 1})).unwrap(), 1);
        q.ask(req(1), now).unwrap();
        let gen_idle = fence.generation();
        assert_eq!(fence.subscribe(10), Some(gen_idle));

        // Phase 2: None -> 553420 (inferred runtime.running = true)
        let t1 = fence
            .apply_page_transition(&json!({
                "action": "update",
                "data": {"game": {"appid": 553420, "display_name": "TUNIC"}}
            }))
            .unwrap();
        assert!(!t1.account_changed);
        assert_eq!(t1.dropped_subs, vec![10]);
        assert_eq!(fence.target().running_appid, Some(553420));
        assert_eq!(fence.target().running, Some(true));
        assert_eq!(q.on_context_change(fence.generation(), false), vec![1]);
        assert!(approvals.on_context_change(fence.generation()).is_empty());
        assert!(q.decide(1, true, now).is_none());

        // Under 553420: queue review 2 (approved into dispatch queue) and review 3 (pending)
        let gen_553420 = fence.generation();
        assert_eq!(fence.subscribe(20), Some(gen_553420));
        assert_eq!(q.id(&json!({"id": 2})).unwrap(), 2);
        assert_eq!(q.id(&json!({"id": 3})).unwrap(), 3);
        q.ask(req(2), now).unwrap();
        q.ask(req(3), now).unwrap();
        let (req2, Some(Approval::Confirmed(seq2))) = q.decide(2, true, now).unwrap() else {
            panic!("expected one-shot approval for game 553420");
        };
        approvals.start(req2.id, seq2, req2, Approval::Confirmed(seq2));

        // Phase 3: 553420 -> 70300 immediately invalidates both pending review 3 and queued approval 2
        let t2 = fence
            .apply_page_transition(&json!({
                "action": "update",
                "data": {"game": {"appid": 70300, "display_name": "VVVVVV"}}
            }))
            .unwrap();
        assert!(!t2.account_changed);
        assert_eq!(t2.dropped_subs, vec![20]);
        assert_eq!(fence.target().running_appid, Some(70300));
        assert_eq!(fence.target().running, Some(true));
        assert_eq!(q.on_context_change(fence.generation(), false), vec![3]);
        assert_eq!(approvals.on_context_change(fence.generation()), vec![2]);
        assert!(approvals.take_ready().is_none());
        assert_eq!(fence.accept_reply(gen_553420, "late-553420"), None);

        // Phase 4: 70300 -> None (via game: null without explicit runtime)
        let gen_70300 = fence.generation();
        assert_eq!(fence.subscribe(30), Some(gen_70300));
        assert_eq!(q.id(&json!({"id": 4})).unwrap(), 4);
        q.ask(req(4), now).unwrap();
        let t3 = fence
            .apply_page_transition(&json!({
                "action": "update",
                "data": {"game": null}
            }))
            .unwrap();
        assert!(!t3.account_changed);
        assert_eq!(t3.dropped_subs, vec![30]);
        assert_eq!(fence.target().running_appid, None);
        assert_eq!(fence.target().running, Some(false));
        assert_eq!(q.on_context_change(fence.generation(), false), vec![4]);
        assert_eq!(fence.accept_reply(gen_70300, "late-70300"), None);
    }

    #[test]
    fn allow_once_is_single_use_and_invalidated_by_cancel_game_switch_or_account_switch() {
        let mut fence = ContextFence::with_owner(
            &json!({"game": {"appid": 553420}, "runtime": {"running": true}}),
            Some(76561198000011111),
        );
        let mut q = Queue::default();
        let mut approvals = Approvals::default();
        let now = Instant::now();

        // Single-use Allow Once: consumed once and cannot be replayed.
        assert_eq!(q.id(&json!({"id": 1})).unwrap(), 1);
        q.ask(req(1), now).unwrap();
        let (req1, Some(Approval::Confirmed(seq1))) = q.decide(1, true, now).unwrap() else {
            panic!("expected first allow-once approval");
        };
        assert!(q.decide(1, true, now).is_none());
        approvals.start(req1.id, seq1, req1, Approval::Confirmed(seq1));
        let (dispatched, _) = approvals.take_ready().unwrap();
        assert_eq!(dispatched.id, 1);
        assert!(approvals.take_ready().is_none());

        // Cancel invalidates a pending Allow-Once review and queued approval.
        assert_eq!(q.id(&json!({"id": 2})).unwrap(), 2);
        q.ask(req(2), now).unwrap();
        assert_eq!(q.cancel(&json!({"id": 2})).unwrap(), 2);
        assert!(q.decide(2, true, now).is_none());

        assert_eq!(q.id(&json!({"id": 3})).unwrap(), 3);
        q.ask(req(3), now).unwrap();
        let (req3, Some(Approval::Confirmed(seq3))) = q.decide(3, true, now).unwrap() else {
            panic!("expected approval before cancel");
        };
        approvals.start(req3.id, seq3, req3, Approval::Confirmed(seq3));
        assert!(approvals.cancel_id(3));
        assert!(approvals.take_ready().is_none());

        // Account switch clears pending approvals, queued approvals, denials,
        // subscriptions, and strips internal account fields before forwarding.
        assert_eq!(q.id(&json!({"id": 4})).unwrap(), 4);
        q.ask(req(4), now).unwrap();
        let _ = q.deny("blocked_method", &[json!(1)]);
        assert!(q.is_denied("blocked_method", &[json!(1)]));
        assert_eq!(fence.subscribe(77), Some(fence.generation()));

        let mut account_msg = json!({
            "action": "update",
            "data": {"owner": 76561198000022222u64, "game": null}
        });
        let transition = fence.apply_page_transition(&account_msg).unwrap();
        assert!(transition.account_changed);
        assert_eq!(transition.dropped_subs, vec![77]);
        assert_eq!(q.on_context_change(fence.generation(), transition.account_changed), vec![4]);
        assert!(!q.is_denied("blocked_method", &[json!(1)]));
        assert!(approvals.on_context_change(fence.generation()).is_empty());

        sanitize_page_action(&mut account_msg);
        assert!(account_msg["data"].get("owner").is_none());
        assert!(account_msg["data"].get("steamId").is_none());
        assert!(account_msg["data"].get("loggedIn").is_none());
    }

    #[test]
    fn single_plugin_fault_and_disconnect_isolation_preserves_siblings_and_bounded_backoff() {
        let mut recovery = PluginRecovery::new();
        let t0 = Instant::now();

        // All plugins start healthy.
        assert_eq!(recovery.status("PowerTools", t0), PluginHealth::Healthy);
        assert_eq!(recovery.status("Armada Control", t0), PluginHealth::Healthy);
        assert_eq!(recovery.status("Vela", t0), PluginHealth::Healthy);

        // Plugin crash/hang in PowerTools isolates ONLY PowerTools and never locks QAM focus.
        let crash = Fault::Renderer;
        assert!(crash.is_recoverable());
        assert!(crash.releases_qam_focus());
        let d1 = recovery.record_fault("PowerTools", crash, t0);
        assert_eq!(d1, FAULT_BACKOFF_BASE);

        // Sibling plugins remain completely unaffected and attachable immediately.
        assert_eq!(recovery.status("Armada Control", t0), PluginHealth::Healthy);
        assert_eq!(recovery.status("Vela", t0), PluginHealth::Healthy);
        assert!(recovery.check_attach("Armada Control", t0).is_ok());
        assert!(recovery.check_attach("Vela", t0).is_ok());

        // Re-attaching the failing plugin during backoff fails fast with Busy (no busy loop).
        assert_eq!(
            recovery.check_attach("PowerTools", t0 + Duration::from_millis(100)),
            Err(Fault::Loader(loader::Failure::Busy))
        );
        assert_eq!(
            recovery.status("PowerTools", t0 + Duration::from_millis(100)),
            PluginHealth::Backoff {
                consecutive_faults: 1,
                last_fault: Fault::Renderer,
                retry_after: t0 + d1,
                recoverable: true,
            }
        );

        // Once the backoff elapses, PowerTools is cleanly marked Recoverable and may re-attach.
        let t1 = t0 + d1;
        assert_eq!(
            recovery.status("PowerTools", t1),
            PluginHealth::Recoverable {
                consecutive_faults: 1,
                last_fault: Fault::Renderer,
            }
        );
        assert!(recovery.check_attach("PowerTools", t1).is_ok());

        // Repeated disconnects escalate backoff exponentially but stay strictly bounded at 30s.
        let disconnect = Fault::Loader(loader::Failure::Interrupted);
        assert!(disconnect.is_recoverable());
        assert!(disconnect.releases_qam_focus());
        let mut now = t1;
        let expected_ms = [1_000_u64, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000];
        for ms in expected_ms {
            let delay = recovery.record_fault("PowerTools", disconnect, now);
            assert_eq!(delay, Duration::from_millis(ms));
            now += delay;
        }
        // Siblings stayed healthy through the entire fault storm.
        assert!(recovery.check_attach("Armada Control", now).is_ok());
        assert!(recovery.check_attach("Vela", now).is_ok());

        // Clean mount + paint marks PowerTools healthy again, resetting backoff.
        recovery.record_healthy("PowerTools");
        assert_eq!(recovery.status("PowerTools", now), PluginHealth::Healthy);
        assert_eq!(recovery.record_fault("PowerTools", crash, now), FAULT_BACKOFF_BASE);
    }

    #[test]
    fn manual_reconnect_clears_only_recoverable_plugin_backoff_preserving_source_steam_and_siblings() {
        let mut recovery = PluginRecovery::new();
        let t0 = Instant::now();

        // Trigger recoverable faults on two target plugins while leaving a sibling untouched.
        let d_interrupted = recovery.record_fault(
            "M30zuLoaderTarget",
            Fault::Loader(loader::Failure::Interrupted),
            t0,
        );
        let d_renderer = recovery.record_fault("M30zuRendererTarget", Fault::Renderer, t0);
        assert_eq!(d_interrupted, FAULT_BACKOFF_BASE);
        assert_eq!(d_renderer, FAULT_BACKOFF_BASE);

        // Escalate once to simulate short visits (< FAULT_BACKOFF_MAX) not resetting consecutive_faults.
        let d_escalated = recovery.record_fault(
            "M30zuLoaderTarget",
            Fault::Loader(loader::Failure::Interrupted),
            t0 + Duration::from_millis(50),
        );
        assert_eq!(d_escalated, Duration::from_millis(1_000));

        // Non-recoverable faults must never be cleared by manual reconnect.
        let _ = recovery.record_fault("M30zuSourceTarget", Fault::Source, t0);
        let _ = recovery.record_fault(
            "M30zuSteamTarget",
            Fault::Loader(loader::Failure::Steam),
            t0,
        );

        let within_backoff = t0 + Duration::from_millis(100);
        assert_eq!(
            recovery.check_attach("M30zuLoaderTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Busy))
        );
        assert_eq!(
            recovery.check_attach("M30zuRendererTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Busy))
        );
        assert_eq!(recovery.check_attach("M30zuSibling", within_backoff), Ok(()));
        assert_eq!(
            recovery.check_attach("M30zuSourceTarget", within_backoff),
            Err(Fault::Source)
        );
        assert_eq!(
            recovery.check_attach("M30zuSteamTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Steam))
        );

        // Clearing recoverable backoff unblocks Loader/Renderer targets immediately,
        // keeps sibling healthy, and preserves Fault::Source + Failure::Steam blocks.
        recovery.clear_recoverable();

        assert_eq!(
            recovery.check_attach("M30zuLoaderTarget", within_backoff),
            Ok(())
        );
        assert_eq!(
            recovery.check_attach("M30zuRendererTarget", within_backoff),
            Ok(())
        );
        assert_eq!(recovery.check_attach("M30zuSibling", within_backoff), Ok(()));
        assert_eq!(
            recovery.status("M30zuLoaderTarget", within_backoff),
            PluginHealth::Healthy
        );
        assert_eq!(
            recovery.status("M30zuRendererTarget", within_backoff),
            PluginHealth::Healthy
        );
        assert_eq!(
            recovery.check_attach("M30zuSourceTarget", within_backoff),
            Err(Fault::Source)
        );
        assert_eq!(
            recovery.check_attach("M30zuSteamTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Steam))
        );

        // A future fault after manual reconnect starts fresh at FAULT_BACKOFF_BASE.
        assert_eq!(
            recovery.record_fault(
                "M30zuLoaderTarget",
                Fault::Loader(loader::Failure::Interrupted),
                within_backoff
            ),
            FAULT_BACKOFF_BASE
        );
    }

    #[test]
    fn m31m_clear_verified_lifecycle_backoff_clears_only_target_unavailable_and_version() {
        let mut recovery = PluginRecovery::new();
        let t0 = Instant::now();
        let within_backoff = t0 + Duration::from_millis(100);

        let _ = recovery.record_fault(
            "M31mUnavailableTarget",
            Fault::Loader(loader::Failure::Unavailable),
            t0,
        );
        let _ = recovery.record_fault(
            "M31mVersionTarget",
            Fault::Loader(loader::Failure::Version),
            t0,
        );
        let _ = recovery.record_fault("M31mSourceTarget", Fault::Source, t0);
        let _ = recovery.record_fault("M31mRendererTarget", Fault::Renderer, t0);
        let _ = recovery.record_fault(
            "M31mSteamTarget",
            Fault::Loader(loader::Failure::Steam),
            t0,
        );
        let _ = recovery.record_fault(
            "M31mSiblingUnavailable",
            Fault::Loader(loader::Failure::Unavailable),
            t0,
        );

        // M30ZU's clear_recoverable leaves non-recoverable lifecycle faults intact.
        assert!(!Fault::Loader(loader::Failure::Unavailable).is_recoverable());
        assert!(!Fault::Loader(loader::Failure::Version).is_recoverable());
        assert_eq!(
            recovery.check_attach("M31mUnavailableTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Unavailable))
        );
        assert_eq!(
            recovery.check_attach("M31mVersionTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Version))
        );

        // Narrow lifecycle clear unblocks only the verified Unavailable/Version targets.
        recovery.clear_verified_lifecycle("M31mUnavailableTarget");
        recovery.clear_verified_lifecycle("M31mVersionTarget");
        recovery.clear_verified_lifecycle("M31mSourceTarget");
        recovery.clear_verified_lifecycle("M31mRendererTarget");
        recovery.clear_verified_lifecycle("M31mSteamTarget");

        assert_eq!(recovery.check_attach("M31mUnavailableTarget", within_backoff), Ok(()));
        assert_eq!(recovery.status("M31mUnavailableTarget", within_backoff), PluginHealth::Healthy);
        assert_eq!(recovery.check_attach("M31mVersionTarget", within_backoff), Ok(()));
        assert_eq!(recovery.status("M31mVersionTarget", within_backoff), PluginHealth::Healthy);
        assert_eq!(
            recovery.check_attach("M31mSourceTarget", within_backoff),
            Err(Fault::Source)
        );
        assert_eq!(
            recovery.check_attach("M31mRendererTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Busy))
        );
        assert_eq!(
            recovery.check_attach("M31mSteamTarget", within_backoff),
            Err(Fault::Loader(loader::Failure::Steam))
        );
        assert_eq!(
            recovery.check_attach("M31mSiblingUnavailable", within_backoff),
            Err(Fault::Loader(loader::Failure::Unavailable))
        );

        // Exercise the global PLUGIN_RECOVERY entry point as well.
        let global_unavail = "M31mGlobalUnavailable";
        let global_ver = "M31mGlobalVersion";
        let global_src = "M31mGlobalSource";
        let global_sib = "M31mGlobalSibling";
        for name in [global_unavail, global_ver, global_src, global_sib] {
            clear_plugin_recovery(name);
        }
        record_plugin_fault_for_test(global_unavail, Fault::Loader(loader::Failure::Unavailable));
        record_plugin_fault_for_test(global_ver, Fault::Loader(loader::Failure::Version));
        record_plugin_fault_for_test(global_src, Fault::Source);
        record_plugin_fault_for_test(global_sib, Fault::Loader(loader::Failure::Unavailable));

        clear_verified_lifecycle_backoff(global_unavail);
        clear_verified_lifecycle_backoff(global_ver);
        clear_verified_lifecycle_backoff(global_src);

        assert_eq!(check_plugin_attach_for_test(global_unavail), Ok(()));
        assert_eq!(check_plugin_attach_for_test(global_ver), Ok(()));
        assert_eq!(check_plugin_attach_for_test(global_src), Err(Fault::Source));
        assert_eq!(
            check_plugin_attach_for_test(global_sib),
            Err(Fault::Loader(loader::Failure::Unavailable))
        );

        for name in [global_unavail, global_ver, global_src, global_sib] {
            clear_plugin_recovery(name);
        }
    }

    #[test]
    fn npu_read_only_gate_blocks_all_mutations_for_odin3_npu_power_variants() {
        for name in ["Odin3 NPU Power", "odin3-npu-power", "odin3_npu_power"] {
            assert!(grants::is_npu_plugin(name), "{name}");
        }
        assert!(!grants::is_npu_plugin("Armada Control"));
        assert!(!grants::is_npu_plugin("PowerTools"));

        let npu_method_req = Request {
            id: 1,
            method: "set_npu_power_mode".into(),
            args: vec![json!("high")],
            target: RequestTarget::Loader,
        };
        assert!(!can_dispatch_confirm(&npu_method_req, None, None, false));
        assert!(!can_dispatch_confirm(&npu_method_req, None, None, true));

        let benign_req = Request {
            id: 2,
            method: "set_tdp".into(),
            args: vec![json!(15)],
            target: RequestTarget::Loader,
        };
        assert!(!can_dispatch_confirm(&benign_req, None, None, true));
    }

    #[test]
    fn approve_matching_drains_duplicate_read_polls_and_preserves_distinct_requests() {
        let mut q = Queue::default();
        let now = Instant::now();
        let poll = |id, method: &str, args: Vec<Value>| Request {
            id,
            method: method.into(),
            args,
            target: RequestTarget::Loader,
        };
        assert!(q.ask(poll(1, "get_panel_state", vec![json!(0)]), now).is_some());
        assert!(q.ask(poll(2, "get_panel_state", vec![json!(0)]), now).is_some());
        assert!(q.ask(poll(3, "get_panel_state", vec![json!(70300)]), now).is_some());
        assert!(q.ask(poll(4, "update_settings", vec![json!({"fg": true})]), now).is_some());

        // Approve request 1 (Allow once).
        let (first, first_approval) = q.decide(1, true, now).unwrap();
        assert_eq!(first.id, 1);
        assert!(matches!(first_approval, Some(Approval::Confirmed(1))));

        // Matching duplicate poll (id=2) is drained with a fresh confirmation sequence,
        // while different args (id=3) and mutating call (id=4) remain untouched.
        let drained = q.approve_matching("get_panel_state", &[json!(0)], now);
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].0.id, 2);
        assert!(matches!(drained[0].1, Some(Approval::Confirmed(2))));
        assert!(q.pending.contains_key(&3));
        assert!(q.pending.contains_key(&4));

        // After a context change, any remaining pending calls are dropped.
        let expired = q.on_context_change(2, false);
        assert_eq!(expired, vec![3, 4]);
        assert!(q.pending.is_empty());
    }

    #[test]
    fn p01a_08_rpc_log_formatter_redacts_clash_secrets() {
        let log = format_rpc_log(
            "Decky Clash",
            "apply_subscription",
            &[json!({
                "subscription_url": "https://sub.secret.example/api?token=abc",
                "proxy": "socks5://u:p@192.168.10.2:7890",
                "webdav_password": "dav-password-123",
                "Authorization": "Bearer secret-jwt-token"
            })],
            Some("Proxy-Authorization: Basic Zm9vOmJhcg=="),
        );
        for leaked in [
            "sub.secret.example",
            "token=abc",
            "u:p@192.168.10.2",
            "dav-password-123",
            "secret-jwt-token",
            "Zm9vOmJhcg==",
        ] {
            assert!(!log.contains(leaked), "leaked {leaked} in {log}");
        }
    }

    #[test]
    fn p01b_08_cancelling_upgrade_confirmation_leaves_zero_pending_rpcs() {
        let mut q = Queue::default();
        let mut approvals = Approvals::default();
        let now = Instant::now();
        let mk = |id, method: &str| Request {
            id,
            method: method.into(),
            args: vec![json!("1.2.3")],
            target: RequestTarget::Loader,
        };
        assert!(q.ask(mk(1, "download_update"), now).is_some());
        assert!(q.ask(mk(2, "upgrade_core"), now).is_some());
        assert!(q.ask(mk(3, "apply_update"), now).is_some());
        assert!(q.ask(mk(4, "get_proxies"), now).is_some());

        // Simulate one upgrade call already queued in Approvals while another is pending review.
        let (first, first_approval) = q.decide(1, true, now).unwrap();
        let Approval::Confirmed(seq) = first_approval.unwrap() else { panic!() };
        approvals.start(first.id, seq, first, Approval::Confirmed(seq));
        assert_eq!(approvals.pending_len(), 1);

        // User cancels/denies the upgrade confirmation (id=2).
        let (denied_req, approval) = q.decide(2, false, now).unwrap();
        assert!(approval.is_none());
        assert!(redaction::is_update_or_upgrade_method(&denied_req.method));
        let mut dropped_pending = q.deny(&denied_req.method, &denied_req.args);
        dropped_pending.extend(q.cancel_upgrade_pending());
        let dropped_approvals = approvals.cancel_upgrade_pending();

        assert_eq!(dropped_pending, vec![3]);
        assert_eq!(dropped_approvals, vec![1]);
        assert_eq!(approvals.pending_len(), 0);
        assert!(approvals.take_ready().is_none());
        // Zero upgrade/update calls remain pending; unrelated call (id=4) is untouched.
        assert!(!q.pending.values().any(|w| redaction::is_update_or_upgrade_method(&w.req.method)));
        assert!(q.pending.contains_key(&4));
    }

    #[test]
    fn wave12_turnip_review_is_single_use_and_scoped_for_every_intent() {
        let now = Instant::now();
        for (input, want) in [
            (json!([]), TurnipIntent::Read),
            (json!([{"path":["games","17","env","TU_DEBUG"],"remove":true}]), TurnipIntent::Auto),
            (json!([{"path":["games","17","env","TU_DEBUG"],"value":"auto"}]), TurnipIntent::Auto),
            (json!([{"path":["games","17","env","TU_DEBUG"],"value":"sysmem,noubwc"}]), TurnipIntent::Sysmem),
            (json!([{"path":["games","17","env","TU_DEBUG"],"value":"gmem"}]), TurnipIntent::Gmem),
        ] {
            let mut q = Queue::default();
            let mut r = req(1);
            r.method = "patch_tweaks".into();
            r.args = vec![input];
            r.target = RequestTarget::CrossPlugin {
                target_plugin: ARMADA_PLUGIN.to_owned(), legacy: false, turnip_game: Some(17),
            };
            let pretty = format!("{ARMADA_PLUGIN}\ngames/17/env/TU_DEBUG\n{}", want.label());
            let review = q.ask_checked(r, pretty, now, false, None).unwrap();
            assert!(!review.persistent && matches!(review.kind, ReviewKind::Request));
            assert!(q.session_candidates(|_| true).is_empty());
            let Some((r, Some(a))) = q.decide(1, true, now) else { panic!("fresh Allow decision") };
            assert_eq!(confirmed_turnip(&r, &a, LSFG_PLUGIN, Some(17)), Some((17, want)));
            for game in [None, Some(18)] { assert!(confirmed_turnip(&r, &a, LSFG_PLUGIN, game).is_none()); }
            assert!(confirmed_turnip(&r, &Approval::Automatic, LSFG_PLUGIN, Some(17)).is_none());
            assert!(confirmed_turnip(&r, &a, "Another plugin", Some(17)).is_none());
            assert!(q.decide(1, true, now).is_none());
        }
    }

    #[test]
    fn wave12_only_exact_native_allow_once_is_power_eligible() {
        let mut r = req(7);
        for action in [Action::Decide(7, false), Action::Decide(8, true),
                       Action::Remember(7), Action::TrustSession(7), Action::Page(json!({"allow":true}))] {
            assert!(!explicit_power_decision(&action, &r, true, || panic!("not a native Allow")));
        }
        let native = Action::Decide(7, true);
        assert!(explicit_power_decision(&native, &r, true, || true));
        assert!(!explicit_power_decision(&native, &r, true, || false));
        assert!(!explicit_power_decision(&native, &r, false, || panic!("not a power view")));
        for t in [RequestTarget::LoaderLegacy, RequestTarget::CrossPlugin {
            target_plugin: ARMADA_PLUGIN.to_owned(), legacy: false, turnip_game: Some(17),
        }] {
            r.target = t;
            assert!(!explicit_power_decision(&native, &r, true, || panic!("not an own Loader call")));
        }
    }

    #[test]
    fn turnip_selector_snapshot_rejects_truncated_or_changed_fixture() {
        use std::{fs::File, io::Write, time::UNIX_EPOCH};

        let temp = tempfile::tempdir().expect("selector fixture");
        let path = temp.path().join("selector.json");
        let mut f = File::create(&path).expect("create fixture");
        f.write_all(b"{}").expect("fill fixture");
        f.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_001))
            .expect("set initial fixture time");
        let initial = f.metadata().expect("initial fixture metadata");
        assert!(same_armada_selector_file(
            &initial,
            &path.symlink_metadata().expect("unchanged fixture"),
        ));

        f.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_010))
            .expect("change same-length fixture metadata");
        let changed = f.metadata().expect("changed fixture metadata");
        assert_eq!(initial.len(), changed.len());
        assert!(!same_armada_selector_file(&initial, &changed));
        f.set_len(1).expect("truncate fixture");
        assert!(!same_armada_selector_file(
            &changed,
            &f.metadata().expect("truncated fixture metadata"),
        ));
    }

    #[test]
    fn wave12_turnip_write_ack_is_typed_and_never_returns_other_game_or_keys() {
        let expected = json!("noubwc,sysmem");
        let ack = json!({"tweaks":{"global":{"env":{"PRIVATE":"private-marker","TU_DEBUG":"gmem"}},
            "games":{"17":{"env":{"TU_DEBUG":expected.clone(),"SECRET":"private-marker"}},
                     "42":{"env":{"TU_DEBUG":"private-marker"}}}}});
        let projected = turnip_write_ack(17, Some(&expected), &ack).unwrap();
        assert_eq!(projected["tweaks"]["games"]["17"]["env"]["TU_DEBUG"], "sysmem");
        assert!(!projected.to_string().contains("private-marker"));
        assert!(projected["tweaks"]["games"].get("42").is_none());
        assert!(turnip_write_ack(17, Some(&json!("auto")), &ack).is_none());
        assert!(turnip_write_ack(17, None, &ack).is_none());
        for bad in [Value::Null, json!({"error":"failed","tweaks":{"games":{}}}),
                    json!({"success":false,"tweaks":{"games":{}}}), json!({"tweaks":{}})] {
            assert!(turnip_write_ack(17, None, &bad).is_none());
        }
        assert!(turnip_write_ack(17, None, &json!({"tweaks":{"games":{}}})).is_some());
    }

    #[test]
    fn wave9b_scoped_turnip_identity_path_flags_and_empty_transaction() {
        let patch = |v: Value| vec![json!([{"path":["games","17","env","TU_DEBUG"],"value":v}])];
        let test = |v: &[Value]| turnip_intent(LSFG_PLUGIN, ARMADA_PLUGIN, false, Some(17), v);
        assert_eq!(test(&[json!([])]), Some(TurnipIntent::Read));
        assert_eq!(test(&patch(json!("NOUBWC,sysmem"))), Some(TurnipIntent::Sysmem));
        assert_eq!(test(&patch(json!("gmem"))), Some(TurnipIntent::Gmem));
        assert_eq!(test(&patch(json!("auto"))), Some(TurnipIntent::Auto));
        for bad in [json!("sysmem,gmem"), json!("unknown"), json!("NOUBWC,noubwc"), json!(" , "), json!(1)] { assert_eq!(test(&patch(bad)), None); }
        for bad in [json!([{"path":["games","18","env","TU_DEBUG"],"value":"gmem"}]),
            json!([{"path":["global","env","TU_DEBUG"],"value":"sysmem"}]),
            json!([{"path":["games","17","env","ANOTHER"],"value":"auto"}]),
            json!([{"path":["games","17","env","TU_DEBUG"],"value":"gmem","extra":true}])] {
            assert_eq!(test(&[bad]), None);
        }
        let args = patch(json!("sysmem"));
        assert_eq!(turnip_intent("Unrelated", ARMADA_PLUGIN, false, Some(17), &args), None);
        assert_eq!(turnip_intent(LSFG_PLUGIN, "Vela", false, Some(17), &args), None);
        assert_eq!(turnip_intent(LSFG_PLUGIN, ARMADA_PLUGIN, true, Some(17), &args), None);
        assert_eq!(test(&[json!([{"path":["games","17","env","TU_DEBUG"],"remove":true}])]), Some(TurnipIntent::Auto));
    }

    #[test]
    fn p06e_lsfg_get_panel_state_requires_confirm_and_scoped_game() {
        assert!(standard::HostSafetyPolicy::is_non_readonly_getter(LSFG_PLUGIN, "get_panel_state"));
        assert_eq!(
            standard::HostSafetyPolicy::session_access(LSFG_PLUGIN, "get_panel_state", &[json!(0)], true),
            Access::Confirm
        );
        assert_eq!(
            standard::HostSafetyPolicy::session_access(LSFG_PLUGIN, "get_panel_state", &[json!(7)], true),
            Access::Confirm
        );
        assert_eq!(lsfg_panel_args(&[json!(0)], None), Some(0));
        assert_eq!(lsfg_panel_args(&[json!(7)], Some(7)), Some(7));
        assert_eq!(lsfg_panel_args(&[json!(7)], None), None);
        assert_eq!(lsfg_panel_args(&[json!(8)], Some(7)), None);
        assert_eq!(lsfg_panel_args(&[json!({"app_id": 7})], Some(7)), None);
        assert_eq!(lsfg_panel_args(&[], Some(7)), None);
    }

    #[test]
    fn wave19a_lsfg_events_never_publish_partial_rate_pairs() {
        for (name, fields) in [
            ("telemetry", json!({})),
            ("fps", json!({"native_fps": 37})),
            ("layer_status", json!({"output_fps": 58, "layers": []})),
            ("framegen", json!({"native_fps": 37, "output_fps": null})),
            ("telemetry", json!({"native_fps": 37, "output_fps": "NaN"})),
            ("telemetry", json!({"native_fps": -1, "output_fps": 72})),
            ("telemetry", json!({"native_fps": 37, "output_fps": 10000})),
        ] {
            let mut sample = fields;
            sample["appid"] = json!(7);
            sample["sampled_at_ms"] = json!(500);
            let mut wire = vec![sample];
            assert!(!filter_lsfg_report(name, &mut wire, Some(7), 0, 600));
        }
        let mut layers = vec![json!({"appid":7,"sampled_at_ms":500,"layer":ODIN_LAYER_FILES[0]})];
        assert!(filter_lsfg_report("layer_status", &mut layers, Some(7), 0, 600));
        assert_eq!(layers, vec![json!({"appid":7,"sampled_at_ms":500,"reported_layers":[ODIN_LAYER_FILES[0]]})]);
    }

    #[test]
    fn wave9b_stale_layer_and_frame_reports_never_imply_output() {
        let mut wire = vec![json!({"appid":7,"sampled_at_ms":500,"layers":[ODIN_LAYER_FILES[1],"obsolete.json"],"native_fps":38,"output_fps":72})];
        assert!(!filter_lsfg_report("layer_status", &mut wire, Some(8), 0, 600));
        assert!(!filter_lsfg_report("layer_status", &mut wire, Some(7), 0, 4000));
        assert!(!filter_lsfg_report("layer_status", &mut wire, Some(7), 550, 600));
        assert!(filter_lsfg_report("layer_status", &mut wire, Some(7), 0, 600));
        assert_eq!(wire[0]["reported_layers"], json!([ODIN_LAYER_FILES[1]]));
        assert_eq!(wire[0]["native_fps"], 38.0);
        assert_eq!(wire[0]["output_fps"], 72.0);
        assert_eq!(lsfg_panel_args(&[json!(15)], Some(16)), None);
        assert_eq!(scoped_game(&json!({"runtime":{"running":true},"viewedAppId":2,"game":{"appid":1}})),None);
    }

    #[test]
    fn p06c_04_protected_process_termination_rpc_is_denied_in_runtime() {
        for (method, args) in [
            ("kill_process", vec![json!("systemd")]),
            ("terminate_process", vec![json!({"name": "sway"})]),
            ("kill_pid", vec![json!(1)]),
            ("cleanup_processes", vec![json!(["aurora", "vela-npu", "InputPlumber"])]),
        ] {
            let req = Request {
                id: 10,
                method: method.into(),
                args,
                target: RequestTarget::Loader,
            };
            assert!(
                !can_dispatch_confirm(&req, None, None, false),
                "protected termination RPC {method} must never be dispatchable"
            );
        }
    }

    #[test]
    fn p09b_09_and_p09b_10_outbound_report_preview_redacts_and_requires_explicit_confirm() {
        let mut q = Queue::default();
        let now = Instant::now();
        let raw_req = Request {
            id: 77,
            method: "upload_diagnostic_report".into(),
            args: vec![json!({
                "username": "deck",
                "steamId": "76561198012345678",
                "log_path": "/home/deck/.local/share/vela/diag.log",
                "ip": "192.168.1.99",
                "token": "vela-bearer-xyz"
            })],
            target: RequestTarget::Loader,
        };
        let review = q.ask_report_preview(raw_req, now).expect("report preview created");
        assert!(!review.persistent, "outbound report must never offer Always allow");
        assert!(matches!(review.kind, ReviewKind::ReportPreview { summary } if summary.total() >= 5));
        for leaked in ["\"deck\"", "76561198012345678", "/home/deck/", "192.168.1.99", "vela-bearer-xyz"] {
            assert!(!review.args.contains(leaked), "leaked {leaked} in preview: {}", review.args);
        }

        // Cancelling returns no approval so nothing is sent.
        let (cancelled_req, approval) = q.decide(77, false, now).unwrap();
        assert!(approval.is_none());
        let cancelled_args = serde_json::to_string(&cancelled_req.args).unwrap();
        assert!(!cancelled_args.contains("76561198012345678"));
        assert!(!cancelled_args.contains("192.168.1.99"));
        assert!(!cancelled_args.contains("vela-bearer-xyz"));

        // Re-submitting with explicit confirmation produces a one-shot Confirmed approval
        // carrying ONLY the redacted payload.
        let raw_req2 = Request {
            id: 78,
            method: "send_diagnostics".into(),
            args: vec![json!("path=/home/odin/vela.log ip=10.0.0.42 steam=76561198099999999 Bearer tok123")],
            target: RequestTarget::Loader,
        };
        let review2 = q.ask_report_preview(raw_req2, now).expect("report preview 2");
        assert!(!review2.persistent);
        let (confirmed_req, approval2) = q.decide(78, true, now).unwrap();
        assert!(matches!(approval2, Some(Approval::Confirmed(_))));
        let confirmed_args = serde_json::to_string(&confirmed_req.args).unwrap();
        for leaked in ["/home/odin/", "10.0.0.42", "76561198099999999", "tok123"] {
            assert!(!confirmed_args.contains(leaked), "confirmed payload leaked {leaked}: {confirmed_args}");
        }
    }

    #[test]
    fn storage_sync_set_remove_clear_round_trips_in_tempdir() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("decky-storage");
        let plugin = "Vela / Test Plugin";

        assert!(load_plugin_storage(&dir, plugin).is_empty());

        assert!(apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "set", "key": "theme", "value": "steam"})
        ));
        assert!(apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "set", "key": "count", "value": 42})
        ));
        let loaded = load_plugin_storage(&dir, plugin);
        assert_eq!(loaded.get("theme"), Some(&json!("steam")));
        assert_eq!(loaded.get("count"), Some(&json!(42)));

        assert!(apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "remove", "key": "theme"})
        ));
        let after_remove = load_plugin_storage(&dir, plugin);
        assert!(!after_remove.contains_key("theme"));
        assert_eq!(after_remove.get("count"), Some(&json!(42)));

        assert!(apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "clear"})
        ));
        assert!(load_plugin_storage(&dir, plugin).is_empty());

        // Oversize value (> 256 KiB) is rejected without corrupting existing storage.
        assert!(!apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "set", "key": "huge", "value": "x".repeat(MAX_STORAGE_BYTES + 16)})
        ));
        assert!(load_plugin_storage(&dir, plugin).is_empty());

        // Legacy/JS `"val"` field is accepted alongside `"value"`, and 512-byte keys are allowed.
        let long_key = "k".repeat(512);
        assert!(apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "set", "key": long_key, "val": "clash-config"})
        ));
        let loaded_val = load_plugin_storage(&dir, plugin);
        assert_eq!(loaded_val.get(&long_key), Some(&json!("clash-config")));

        // Key > 512 bytes is rejected.
        assert!(!apply_storage_sync(
            &dir,
            plugin,
            &json!({"type": "storage_sync", "op": "set", "key": "k".repeat(513), "val": "nope"})
        ));
    }

    #[test]
    fn localized_rejection_keys_and_npu_policy_match_wave19_contract() {
        assert!(!t!("Not approved").is_empty());
        assert!(!t!("Permission denied").is_empty());
        assert!(!t!("Cannot review this request").is_empty());
        assert!(!t!("Too many outstanding calls").is_empty());
        assert!(!t!("Isolated preview").is_empty());
        assert!(!t!("Aurora service unavailable").is_empty());

        // Non-NPU-Power plugins may confirm benign Vela reads like npu_update_status,
        // while NPU hardware write methods and /run/vela-npu/power/ args are always blocked.
        let benign = Request {
            id: 1,
            method: "npu_update_status".into(),
            args: vec![],
            target: RequestTarget::Loader,
        };
        assert!(!standard::HostSafetyPolicy::reserved_npu_method(&benign.method));
        assert!(!standard::HostSafetyPolicy::has_forbidden_npu_path_arg(&benign.args));
        assert!(!can_dispatch_confirm(&benign, None, None, true));

        let npu_write = Request {
            id: 2,
            method: "set_npu_power_mode".into(),
            args: vec![json!("max")],
            target: RequestTarget::Loader,
        };
        assert!(standard::HostSafetyPolicy::reserved_npu_method(&npu_write.method));
        assert!(!can_dispatch_confirm(&npu_write, None, None, false));
        // The same protected target reached through a benign method name is
        // still denied by the path policy, not by the retired classifier.
        assert_eq!(
            standard::HostSafetyPolicy::base_access("Vela", "write_file", &[json!({"path": "/run/vela-npu/power/mode"})]),
            Access::Denied
        );
        assert!(standard::HostSafetyPolicy::has_forbidden_npu_path_arg(&[json!({"path": "/run/vela-npu/power/mode"})]));
    }

    #[test]
    fn wave23_loopback_collection_and_backend_parsers_enforce_safety_policy() {
        // Loopback HTTP parser allows valid loopback ports >= 1024 != 1337 and blocks external / port 1337.
        let ok_req = parse_loopback_http_request(&json!({
            "url": "http://127.0.0.1:9090/configs",
            "method": "PATCH",
            "headers": {"Content-Type": "application/json"},
            "body": "{\"mode\":\"rule\"}"
        }))
        .expect("valid loopback request accepted");
        assert_eq!(ok_req.url, "http://127.0.0.1:9090/configs");
        assert_eq!(ok_req.method, "PATCH");
        assert!(parse_loopback_http_request(&json!({"url": "http://127.0.0.1:1337/auth"})).is_err());
        assert!(parse_loopback_http_request(&json!({"url": "https://example.com/api"})).is_err());
        assert!(parse_loopback_http_request(&json!({"url": "http://127.0.0.1:80/api"})).is_err());

        // Collection sync parser deduplicates non-zero appids and enforces 1..=128 char names.
        let (name, appids) = parse_collection_sync_args(&json!({
            "name": "  Handheld Favorites  ",
            "appids": [400, 620, 400]
        }))
        .expect("valid collection sync accepted");
        assert_eq!(name, "Handheld Favorites");
        assert_eq!(appids, vec![400, 620]);
        assert!(parse_collection_sync_args(&json!({"name": "", "appids": [400]})).is_err());
        assert!(parse_collection_sync_args(&json!({"name": "a".repeat(129), "appids": [400]})).is_err());
        assert!(parse_collection_sync_args(&json!({"name": "Bad\u{202e}Name", "appids": [400]})).is_err());
        assert!(parse_collection_sync_args(&json!({"name": "Valid", "appids": [0]})).is_err());

        // The strict DeckyBackend parser retains its allowlist and blocks NPU Power reload.
        assert!(parse_decky_backend_args(&json!({"route": "loader/get_plugins", "args": []})).is_ok());
        assert!(parse_decky_backend_args(&json!({"route": "utilities/get_user_info"})).is_ok());
        for route in [
            "utilities/install_plugin",
            "utilities/install_plugins",
            "utilities/confirm_plugin_install",
            "utilities/cancel_plugin_install",
        ] {
            for allow_any_route in [false, true] {
                assert!(parse_decky_backend_args_with(
                    &json!({"route": route, "args": ["fixture"]}),
                    allow_any_route,
                ).is_err(), "{route} (full allow = {allow_any_route})");
            }
        }
        assert!(parse_decky_backend_args_with(
            &json!({"route": "loader/fixture_route"}), true,
        ).is_ok());
        assert!(parse_decky_backend_args(&json!({"route": "utilities/disable_plugin", "args": ["Vela"]})).is_err());
        assert!(
            parse_decky_backend_args(&json!({"route": "loader/reload_plugin", "args": ["Odin3 NPU Power"]})).is_err()
        );
    }

    fn retirement_client(capacity: usize) -> (Client, mpsc::Receiver<Notice>) {
        let (events, notices) = mpsc::channel(capacity);
        (Client {
            modal_hub: None,
            view_read_only: Arc::default(),
            events,
            ctx: egui::Context::default(),
            frames: Arc::default(),
        }, notices)
    }

    #[tokio::test]
    async fn full_close_queue_aborts_its_bridge_instead_of_leaving_io_live() {
        use super::super::{Host, LaunchOptionsInbox, Navigation};

        let (tx, _rx) = mpsc::channel(1);
        assert!(tx.try_send(BridgeCommand::Close { id: 1 }).is_ok());
        let (_out_tx, rx) = mpsc::channel(1);
        let (stopped, done) = tokio::sync::oneshot::channel::<()>();
        let worker = tokio::spawn(async move { let _sender = stopped; std::future::pending::<()>().await });
        let (mut commands, mut output, mut task) = (Some(tx), Some(rx), Some(AbortOnDrop(worker)));
        let mut view = BridgeViewState { alive: true, retire_notice_pending: false };

        let (client, events) = retirement_client(1);
        let (actions, mut input) = mpsc::channel(4);
        let (_ui_tx, ui_actions) = mpsc::channel(1);
        let now = Instant::now();
        let mut host = Host {
            actions: Some(actions),
            back_pressure_until: None,
            events,
            pending_notices: VecDeque::new(),
            ui_actions,
            launch_options: LaunchOptionsInbox::new(None).1,
            frames: client.frames.clone(),
            visibility_epoch: 0,
            image_epoch: None,
            resume_painted_frame: None,
            image: None,
            steam_fallback: None,
            reviews: VecDeque::new(),
            focused_review: None,
            session_sweep: None,
            failure: None,
            recovery_focus_pending: false,
            reconnect_sent: false,
            size: [400, 320],
            socket_warning: false,
            warning: false,
            save_failed: None,
            bridge: None,
            read_only: false,
            view_read_only: client.view_read_only.clone(),
            always_render: false,
            paused: false,
            hide_pending: false,
            fixture: true,
            language: "schinese".into(),
            plugin_name: "Wine Cellar".into(),
            plugin_version: Some("0.1.7".into()),
            started_at: now,
            startup_timeout: Duration::from_secs(15),
            last_telemetry: Value::Null,
            last_telemetry_at: now,
            telemetry_retry_at: None,
            telemetry_attempt_frame: None,
            last_playback_appid: None,
            catalog_key: None,
            last_catalog_at: now,
            probe_changed: None,
            editor: Default::default(),
            keys: Vec::new(),
            gesture: None,
            gesture_origin: None,
            last_web_close: None,
            pointer: None,
            wheel: None,
            ctx: egui::Context::default(),
            loopback_view: None,
            loopback_return: None,
        };
        assert!(host.back_pressure_until.is_none());
        assert!(host.telemetry_retry_at.is_none());
        assert!(host.telemetry_attempt_frame.is_none());
        assert!(host.launch_options.scope().is_none());
        let review_id = local_bridge::REVIEW_ID;
        let until = now + Duration::from_secs(30);
        assert!(client.post(Notice::Ask(Review::bridge(
            review_id, until, false, "Synthetic read-only disclosure", false,
        ))).is_ok());
        assert!(matches!(host.update(&client.ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(host.focused_review, Some(review_id));
        assert!(client.post(Notice::Ask(Review {
            id: 7, method: "fixture".into(), args: "[]".into(),
            until, persistent: false, kind: ReviewKind::Request,
        })).is_ok());
        assert!(host.update(&client.ctx).is_none());

        assert!(retire_bridge(Some(2), &mut commands, &mut output, &mut task, &mut view));
        assert!(tokio::time::timeout(Duration::from_secs(2), done)
            .await.expect("retired manager task must drop its sender").is_err());
        assert!(commands.is_none() && output.is_none() && task.is_none());
        assert!(!view.alive && view.retire_notice_pending);

        // Start with no free slots, as in a select iteration that must keep
        // servicing other work. Dropping the pending send must not lose expiry.
        assert!(client.post(Notice::Warning(false)).is_ok());
        tokio::select! {
            biased;
            _ = view.post_retirement(&client) => panic!("expiry unexpectedly fit in a full queue"),
            _ = std::future::ready(()) => {}
        }
        assert!(view.retire_notice_pending);
        assert!(host.update(&client.ctx).is_none());
        assert!(host.warning);
        assert_eq!(host.focused_review, Some(review_id));

        // The queue has exactly one slot. It must carry expiry, not the status.
        tokio::time::timeout(Duration::from_secs(2), view.post_retirement(&client))
            .await.expect("one free slot must be enough");
        assert!(!view.retire_notice_pending);
        assert!(matches!(host.update(&client.ctx), Some(Navigation::Focus("decky-deny"))));
        assert_eq!(host.reviews.len(), 1);
        assert_eq!(host.reviews.front().map(|r| r.id), Some(7));
        assert_eq!(host.focused_review, Some(7));
        assert!(host.failure.is_none() && host.bridge.is_none());
        assert!(host.back_pressure_until.is_none());
        assert!(matches!(input.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    #[tokio::test]
    async fn account_switch_and_closed_bridge_channel_expire_once_before_status() {
        for id in [None, Some(2)] {
            let (tx, mut rx) = mpsc::channel(1);
            if id.is_some() {
                rx.close();
            }
            let (out_tx, out_rx) = mpsc::channel(1);
            assert!(out_tx.try_send(BridgeOutput::Expired(local_bridge::REVIEW_ID)).is_ok());
            let (mut commands, mut output, mut task) = (Some(tx), Some(out_rx), None);
            let mut view = BridgeViewState { alive: true, retire_notice_pending: false };
            let (client, mut notices) = retirement_client(2);

            assert!(retire_bridge(id, &mut commands, &mut output, &mut task, &mut view));
            assert!(out_tx.is_closed());
            assert!(matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Disconnected)));
            assert!(!view.alive && view.retire_notice_pending);
            assert!(!retire_bridge(id, &mut commands, &mut output, &mut task, &mut view));
            assert!(view.retire_notice_pending);

            view.post_retirement(&client).await;
            assert!(matches!(notices.try_recv(), Ok(Notice::Expired(n)) if n == local_bridge::REVIEW_ID));
            assert!(matches!(notices.try_recv(), Ok(Notice::Bridge(BridgeStatus::Disconnected))));
            assert!(!retire_bridge(id, &mut commands, &mut output, &mut task, &mut view));
            view.post_retirement(&client).await;
            assert!(matches!(notices.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        }
    }

    #[tokio::test]
    async fn queued_close_and_no_bridge_manager_emit_no_retirement_notice() {
        let (tx, mut rx) = mpsc::channel(1);
        let (out_tx, out_rx) = mpsc::channel(1);
        let (mut commands, mut output, mut task) = (Some(tx), Some(out_rx), None);
        let mut view = BridgeViewState { alive: true, retire_notice_pending: false };
        let (client, mut notices) = retirement_client(1);

        assert!(!retire_bridge(Some(2), &mut commands, &mut output, &mut task, &mut view));
        assert!(matches!(rx.try_recv(), Ok(BridgeCommand::Close { id: 2 })));
        assert!(view.alive && !view.retire_notice_pending);
        assert!(!out_tx.is_closed());
        view.post_retirement(&client).await;
        assert!(matches!(notices.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        let mut absent = BridgeViewState { alive: false, retire_notice_pending: false };
        assert!(!retire_bridge(None, &mut None, &mut None, &mut None, &mut absent));
        absent.post_retirement(&client).await;
        assert!(matches!(notices.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    #[test]
    fn dropped_runtime_lease_cancels_the_modal_without_explicit_teardown() {
        let ctx = egui::Context::default();
        let hub = native_modal::NativeModalHub::default();
        let replacement = native_modal::NativeModalHub::default();
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(native_modal::HUB_CTX_KEY), replacement.clone()));
        let mut rx = hub.request(99, native_modal::NativeModalKind::CollectionSync {
            plugin_name: "Tech Collections".into(), name: "Local".into(), appid_count: 1,
        }).unwrap();
        let mut next = replacement.request(100, native_modal::NativeModalKind::CollectionSync {
            plugin_name: "Synthetic replacement".into(), name: "Fixture".into(), appid_count: 1,
        }).unwrap();
        drop(ModalLease(Some(hub.clone()), 100));
        assert!(hub.has_active());
        drop(ModalLease(Some(hub.clone()), 99));
        assert_eq!(rx.try_recv().ok(), Some(native_modal::NativeModalOutcome::Cancelled));
        assert!(!hub.has_active());
        assert!(replacement.has_active() && next.try_recv().is_err());
        assert!(!hub.bind_view(99) && !replacement.bind_view(99));
        assert!(hub.request(99, native_modal::NativeModalKind::CollectionSync {
            plugin_name: "Synthetic stale".into(), name: "Fixture".into(), appid_count: 1,
        }).is_none());
    }

    #[tokio::test]
    async fn m57s_same_account_context_transition_retires_http_and_preserves_new_wire_stream() {
        let mut fence = ContextFence::with_owner(&json!({"viewedAppId":100}), Some(9));
        let previous = fence.generation();
        assert_eq!(fence.subscribe(77), Some(previous));
        let (tx, mut rx) = mpsc::channel(2);
        let mut streams = LoopbackHttpStreams::new();
        let task = tokio::spawn(std::future::pending::<()>());
        let old = streams.register_test_stream_for(12, previous, task.abort_handle(), tx.clone()).unwrap();
        tx.try_send(LoopbackStreamEvent::Chunk { key: old, data: "old".into() }).unwrap();
        let transition = fence.apply_page_transition(&json!({"action":"update","data":{"viewedAppId":200}})).unwrap();
        assert!(!transition.account_changed);
        assert_eq!(transition.dropped_subs, [77]);
        assert!(!fence.is_live(previous));
        // The Action::Page branch applies this retirement to every transition,
        // not only account changes. Exact wire formatting runs below.
        streams.close_all();
        assert_eq!(streams.active_count(), 0);
        assert!(http_stream_command(&mut streams, rx.try_recv().unwrap(), fence.generation()).is_none());
        assert_eq!(http_stream_command(&mut streams, rx.try_recv().unwrap(), fence.generation()),
            Some(json!({"action":"bridge","data":{"kind":"http_close","id":12}})));
        assert!(task.await.unwrap_err().is_cancelled());
        let new_task = tokio::spawn(std::future::pending::<()>());
        let new = streams.register_test_stream_for(12, fence.generation(), new_task.abort_handle(), tx.clone()).unwrap();
        assert!(http_stream_command(&mut streams, LoopbackStreamEvent::Chunk { key: old, data: "late".into() }, fence.generation()).is_none());
        assert!(http_stream_command(&mut streams, LoopbackStreamEvent::Closed { key: old, error: None }, fence.generation()).is_none());
        assert_eq!(http_stream_command(&mut streams, LoopbackStreamEvent::Chunk { key: new, data: "new".into() }, fence.generation()),
            Some(json!({"action":"bridge","data":{"kind":"http_chunk","id":12,"data":"new"}})));
        streams.close_all();
        assert_eq!(http_stream_command(&mut streams, rx.try_recv().unwrap(), fence.generation()),
            Some(json!({"action":"bridge","data":{"kind":"http_close","id":12}})));
        assert!(new_task.await.unwrap_err().is_cancelled());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn teardown_view_closes_http_streams_and_cancels_pending_native_modal() {
        let ctx = egui::Context::default();
        let hub = native_modal::NativeModalHub::default();
        let replacement = native_modal::NativeModalHub::default();
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(native_modal::HUB_CTX_KEY), replacement.clone()));
        let mut next = replacement.request(100, native_modal::NativeModalKind::CollectionSync {
            plugin_name: "Synthetic replacement".into(), name: "Fixture".into(), appid_count: 1,
        }).unwrap();
        let mut rx = hub
            .request(
                99,
                native_modal::NativeModalKind::DeckyBackendCall {
                    plugin_name: "Decky Clash ARM64".into(),
                    route: "loader/reload_plugin".into(),
                    args_preview: "[\"Decky Clash ARM64\"]".into(),
                },
            )
            .expect("modal registered");
        assert_eq!(hub.default_focus_key(), native_modal::CANCEL_BUTTON_KEY);
        assert!(hub.has_active());

        let (events_tx, _events_rx) = mpsc::channel(8);
        let client = Client {
            modal_hub: Some(hub.clone()),
            view_read_only: Arc::default(),
            events: events_tx,
            ctx,
            frames: Arc::new(Mutex::new(None)),
        };
        let mut fence = ContextFence::new(&json!({}));
        let view_gen = ViewGen::new();
        let mut calls: BTreeMap<u64, CallFuture<'_>> = BTreeMap::new();
        let mut call_ids = BTreeMap::new();
        let mut call_gens = BTreeMap::new();
        let mut approvals = Approvals::default();
        let mut grant_meta = BTreeMap::new();
        let mut grant_ops = BTreeMap::new();
        let mut session_grants = grants::SessionGrants::new();
        let mut requests = Queue::default();
        let mut http_streams = LoopbackHttpStreams::new();

        teardown_view(
            &mut fence,
            &view_gen,
            &mut calls,
            &mut call_ids,
            &mut call_gens,
            &mut approvals,
            &mut grant_meta,
            &mut grant_ops,
            &mut session_grants,
            &mut requests,
            &mut http_streams,
            99,
            &client,
            &mut services::tech::ViewLease::bind(&json!({}), None, "fixture"),
        );

        assert!(fence.closed);
        assert!(!hub.has_active());
        assert_eq!(rx.try_recv().ok(), Some(native_modal::NativeModalOutcome::Cancelled));
        assert!(replacement.has_active() && next.try_recv().is_err());
        assert!(hub.confirm_current_view(99).is_none());
    }

    fn wave50_tree(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
            let Ok(entries) = std::fs::read_dir(dir) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    out.push((path.to_string_lossy().into_owned(), bytes));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out.sort();
        out
    }

    #[test]
    fn wave50_lsfg_snapshot_is_current_game_only() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let game = 553420u32;
        let config = home.join(".config/lsfg-vk-sgsr");
        fs::create_dir_all(config.join("profiles")).unwrap();
        fs::create_dir_all(home.join(".local/share/lsfg-vk-sgsr")).unwrap();
        fs::create_dir_all(home.join(".local/share/vulkan/implicit_layer.d")).unwrap();
        let dll = home.join("lsfg-vk.dll");
        fs::write(&dll, b"dll").unwrap();
        let layer_so = home.join("layer.so");
        fs::write(&layer_so, b"so").unwrap();
        fs::write(
            home.join(".local/share/lsfg-vk-sgsr/active.json"),
            json!({"active_version": "v1", "layer_so": layer_so.to_string_lossy()}).to_string(),
        ).unwrap();
        fs::write(home.join(".local/share/vulkan/implicit_layer.d/VkLayer_LSFG_SGSR.json"), b"{}").unwrap();
        let global = json!({
            "schema_version": 3, "fg_enabled": true, "multiplier": 2, "ui_language": "en",
            "dll_path": dll.to_string_lossy(), "sgsr_sharpness": 2.0, "thermal_target_c": 115,
        });
        fs::write(config.join("global.json"), global.to_string()).unwrap();
        fs::write(config.join("profiles").join(format!("{game}.json")), json!({
            "schema_version": 3, "fg_enabled": false, "multiplier": 3, "vela_active_hint": true,
            "override_lsfg": true, "override_sgsr": false, "override_opt": false,
        }).to_string()).unwrap();
        fs::write(config.join("profiles/999999.json"), json!({
            "schema_version": 3, "fg_enabled": false, "sgsr_sharpness": 1.5,
            "override_lsfg": false, "override_sgsr": true, "override_opt": false,
        }).to_string()).unwrap();
        fs::create_dir_all(home.join(".cache/lsfg-vk-sgsr/live")).unwrap();
        fs::write(home.join(".cache/lsfg-vk-sgsr/live/status-553420.json"), json!({
            "app_id": "553420", "native_fps": 60.0, "output_fps": 120.0, "fg_active": true,
        }).to_string()).unwrap();

        let before = wave50_tree(home);
        use std::time::{Duration, UNIX_EPOCH};
        let since = UNIX_EPOCH + Duration::from_secs(100);
        let stamp = since + Duration::from_secs(1);
        let state = lsfg_snapshot_at(home, game, || lsfg_host_telemetry_from_receipt(
            game, since, stamp, stamp,
            br#"{"app_id":"553420","native_fps":59.0,"output_fps":118.0,"fg_active":true,"multiplier":3}"#,
        )).expect("snapshot");
        assert_eq!(state["app_id"], json!(game));
        assert_eq!(state["running_app_id"], json!(game));
        assert_eq!(state["has_app_override"], json!(true));
        assert_eq!(state["section_overrides"], json!({"lsfg": true, "sgsr": false, "opt": false}));
        assert_eq!(state["ui_language"], json!("en"));
        assert_eq!(state["profile"]["fg_enabled"], json!(false));
        assert_eq!(state["profile"]["multiplier"], json!(3));
        assert_eq!(state["profile"]["vela_active_hint"], json!(true));
        assert!(state["profile"].get("dll_path").is_none());
        assert!(state["global_profile"].get("dll_path").is_none());
        assert_eq!(state["global_profile"]["fg_enabled"], json!(true));
        assert_eq!(state["global_profile"]["multiplier"], json!(2));
        assert_eq!(state["runtime"]["ready"], json!(true));
        assert_eq!(state["runtime"]["active_version"], json!("v1"));
        assert!(state["runtime"].get("layer_so").is_none());
        assert_eq!(state["dll"], json!({"found": true, "filename": "lsfg-vk.dll"}));
        // The home cache says 120; only the independent canonical receipt is live evidence.
        assert_eq!(state["telemetry"]["output_fps"], json!(118.0));
        assert!(state["telemetry"].get("multiplier").is_none());
        assert_eq!(state["overrides"], json!([game.to_string()]));
        assert_eq!(state["override_details"].as_array().unwrap().len(), 1);
        assert_eq!(state["override_details"][0]["app_id"], json!(game));
        assert_eq!(state["override_details"][0]["profile"]["fg_enabled"], json!(false));
        let serialized = serde_json::to_string(&state).unwrap();
        assert!(!serialized.contains("999999"), "another game's profile leaked: {serialized}");
        assert!(!serialized.contains("dll_path"));
        assert!(!serialized.contains("layer_so"));
        assert!(!serialized.contains("manifest_path"));
        // No migration, no hint write, no live mirror write: the tree is identical.
        assert_eq!(before, wave50_tree(home));

        // A different game gets only its own snapshot; the runtime gates it to
        // the host-confirmed active game before calling this.
        let other = lsfg_snapshot_at(home, 999999, || None).expect("other snapshot");
        assert_eq!(other["app_id"], json!(999999));
        assert_eq!(other["section_overrides"], json!({"lsfg": false, "sgsr": true, "opt": false}));
        assert_eq!(other["profile"]["sgsr_sharpness"], json!(1.5));
        assert!(other["override_details"].as_array().unwrap().iter().all(|d| d["app_id"] == json!(999999)));
        assert!(!serde_json::to_string(&other).unwrap().contains("553420"));

        // A game without a profile follows the global values and is not an override.
        let plain = lsfg_snapshot_at(home, 123456, || None).expect("plain snapshot");
        assert_eq!(plain["has_app_override"], json!(false));
        assert_eq!(plain["profile"]["fg_enabled"], json!(true));
        assert_eq!(plain["override_details"], json!([]));

        // 0 is never a valid capability target.
        assert!(lsfg_snapshot_at(home, 0, || None).is_none());

        // An older global schema would be migrated by the plugin's own read.
        // The snapshot refuses it and leaves the file untouched.
        let before_old = fs::read(config.join("global.json")).unwrap();
        fs::write(config.join("global.json"), json!({"schema_version": 2}).to_string()).unwrap();
        let old_bytes = fs::read(config.join("global.json")).unwrap();
        assert!(lsfg_snapshot_at(home, game, || None).is_none());
        assert_eq!(old_bytes, fs::read(config.join("global.json")).unwrap());
        fs::write(config.join("global.json"), &before_old).unwrap();

        // Missing global configuration is not guessed either.
        fs::remove_file(config.join("global.json")).unwrap();
        assert!(lsfg_snapshot_at(home, game, || None).is_none());
        fs::write(config.join("global.json"), &before_old).unwrap();

        // The plugin's full reply is projected to the same current-game-only
        // shape: other games, paths and unknown fields are dropped.
        let mut raw = state.clone();
        raw["override_details"].as_array_mut().unwrap().push(json!({
            "app_id": 999999, "name": "Other", "override_lsfg": true, "override_sgsr": true,
            "override_opt": true, "profile": {"fg_enabled": true, "dll_path": "/tmp/secret.dll"},
        }));
        raw["overrides"] = json!(["553420", "999999"]);
        raw["profile"]["dll_path"] = json!("/tmp/secret.dll");
        raw["runtime"]["layer_so"] = json!("/tmp/layer.so");
        raw["vela_enhancer"] = json!({"wrapper": "/tmp/wrapper"});
        raw["secret"] = json!("must not leak");
        raw["telemetry"] = json!({"app_id": "999999", "output_fps": 99.0});
        assert!(project_lsfg_state(&raw, 0).is_none());
        assert!(project_lsfg_state(&raw, 999999).is_none(), "app_id must match the active game");
        let projected = project_lsfg_state(&raw, game).expect("projected");
        assert_eq!(projected["override_details"].as_array().unwrap().len(), 1);
        assert_eq!(projected["override_details"][0]["app_id"], json!(game));
        assert_eq!(projected["overrides"], json!([game.to_string()]));
        assert!(projected.get("secret").is_none());
        assert!(projected["profile"].get("dll_path").is_none());
        assert!(projected["runtime"].get("layer_so").is_none());
        assert_eq!(projected["telemetry"], Value::Null, "another game's telemetry is dropped");
        assert_eq!(projected["vela_enhancer"], json!({}));
        let text = serde_json::to_string(&projected).unwrap();
        assert!(!text.contains("999999"));
        assert!(!text.contains("secret"));
    }

    #[test]
    fn w52_lsfg_host_telemetry_withdraws_old_context_and_unmeasured_output() {
        use std::time::{Duration, UNIX_EPOCH};
        let since = UNIX_EPOCH + Duration::from_millis(100_500);
        let same_second = since + Duration::from_millis(200);
        let next = since + Duration::from_secs(1);
        let valid = br#"{"app_id":"7","launch_revision":9,"native_fps":60,"output_fps":120,"fg_active":true,"multiplier":2,"actual_gen_frames":184}"#;
        let stale = next + Duration::from_millis(4001);
        assert!(lsfg_host_telemetry_from_receipt(7, since, same_second, next, valid).is_none());
        assert!(lsfg_host_telemetry_from_receipt(7, since, since - Duration::from_secs(1), next, valid).is_none());
        assert!(lsfg_host_telemetry_from_receipt(7, since, next, since, valid).is_none());
        assert!(lsfg_host_telemetry_from_receipt(7, since, next, stale, valid).is_none());
        assert!(lsfg_host_telemetry_from_receipt(8, since, next, next, valid).is_none());
        assert!(lsfg_host_telemetry_from_receipt(7, since, next, next,
            br#"{"app_id":"7","launch_revision":0,"native_fps":60}"#).is_none());
        let live = lsfg_host_telemetry_from_receipt(7, since, next, next, valid).unwrap();
        assert_eq!(live["native_fps"].as_f64(), Some(60.0));
        assert_eq!(live["output_fps"].as_f64(), Some(120.0));
        assert_eq!(live["actual_gen_frames"].as_u64(), Some(184));
        assert!(live.get("multiplier").is_none());
        let no_fg = br#"{"app_id":"7","native_fps":60,"output_fps":120,"fg_active":false,"actual_gen_frames":184}"#;
        let live = lsfg_host_telemetry_from_receipt(7, since, next, next, no_fg).unwrap();
        assert_eq!(live["native_fps"].as_f64(), Some(60.0));
        assert!(live.get("output_fps").is_none());
        assert!(live.get("actual_gen_frames").is_none());
        let out_of_range = br#"{"app_id":"7","native_fps":0.0004,"output_fps":10000,"fg_active":true,"actual_gen_frames":"19"}"#;
        let live = lsfg_host_telemetry_from_receipt(7, since, next, next, out_of_range).unwrap();
        assert_eq!(live["native_fps"].as_f64(), Some(0.001));
        assert!(live.get("output_fps").is_none());
        assert!(live.get("actual_gen_frames").is_none());
    }

    #[test]
    fn m29yz_lsfg_host_telemetry_strips_generated_frames_in_bypass_and_inactive() {
        use std::time::{Duration, UNIX_EPOCH};
        let since = UNIX_EPOCH + Duration::from_millis(100_500);
        let next = since + Duration::from_secs(1);
        let cases = [
            ("inactive", Some(json!(false)), Some(json!(false)), Some(json!(184)), None),
            ("unknown activation", None, None, Some(json!(184)), None),
            ("malformed activation", Some(json!("true")), None, Some(json!(184)), None),
            ("bypass", Some(json!(true)), Some(json!(true)), Some(json!(184)), None),
            ("malformed bypass", Some(json!(true)), Some(json!("false")), Some(json!(184)), None),
            ("null bypass", Some(json!(true)), Some(Value::Null), Some(json!(184)), None),
            ("explicit generating", Some(json!(true)), Some(json!(false)), Some(json!(184)), Some(184)),
            ("legacy generating", Some(json!(true)), None, Some(json!(184)), Some(184)),
            ("zero count", Some(json!(true)), Some(json!(false)), Some(json!(0)), Some(0)),
            ("u64 maximum", Some(json!(true)), None, Some(json!(u64::MAX)), Some(u64::MAX)),
            ("negative count", Some(json!(true)), Some(json!(false)), Some(json!(-1)), None),
            ("string count", Some(json!(true)), Some(json!(false)), Some(json!("19")), None),
            ("fractional count", Some(json!(true)), None, Some(json!(19.5)), None),
            ("null count", Some(json!(true)), None, Some(Value::Null), None),
            ("missing count", Some(json!(true)), None, None, None),
        ];

        for (label, fg, bypass, count, expected) in cases {
            let active = fg.as_ref().and_then(Value::as_bool) == Some(true);
            let mut receipt = json!({
                "app_id": "7", "launch_revision": 9,
                "native_fps": 60, "output_fps": 120, "multiplier": 2,
            });
            let object = receipt.as_object_mut().unwrap();
            for (key, field) in [
                ("fg_active", fg), ("passthrough_active", bypass), ("actual_gen_frames", count),
            ] {
                if let Some(value) = field {
                    object.insert(key.into(), value);
                }
            }
            let bytes = serde_json::to_vec(&receipt).unwrap();
            let live = lsfg_host_telemetry_from_receipt(7, since, next, next, &bytes)
                .expect("valid current receipt identity");
            let expected_counter = expected.map(|count| json!(count));
            assert_eq!(live.get("actual_gen_frames"), expected_counter.as_ref(), "{label}");
            assert_eq!(live["native_fps"].as_f64(), Some(60.0), "{label}");
            // Bypass invalidates generation evidence, not a measured output rate
            // while the layer is active. Preserve this native parser distinction.
            if active {
                assert_eq!(live["output_fps"].as_f64(), Some(120.0), "{label}");
            } else {
                assert!(live.get("output_fps").is_none(), "{label}");
            }
            assert!(live.get("multiplier").is_none(), "{label}");
            assert_eq!(live["app_id"], json!("7"), "{label}");
            assert_eq!(live["launch_revision"], json!(9), "{label}");
        }
    }

    #[test]
    fn wave50_lsfg_snapshot_policy_is_strict_and_context_bound() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let (mut plugin, bundle) = super::super::super::bundle::fixture_install(
            &home, LSFG_PLUGIN, "1.0.4-motion862.research.2", true,
        ).unwrap();
        plugin.status = super::super::super::inventory::Status::Loaded;
        plugin.loaded_version = Some("1.0.4-motion862.research.2".into());
        let fingerprint = bundle.grant_fingerprint().unwrap();
        let owner = 76561198077775054u64;
        let game = 553420u32;
        let scope = grants::test_view_scope(&tmp.path().join("config"), owner, &plugin, &fingerprint);
        // The real store snapshot (not a hand-filled epoch): a fresh scope has
        // verified absence, which is the default non-strict mode.
        let live_epoch = scope.policy_epoch();
        assert_eq!(live_epoch, Some(None), "fresh store must be the live default policy epoch");
        let info = json!({"runtime": {"running": true}, "viewedAppId": game, "game": {"appid": game}});
        let fence = ContextFence::with_owner(&info, Some(owner));
        let view = ViewGen::new();
        let bundle = Arc::new(bundle);
        let grant = GrantState {
            owner, plugin: plugin.clone(), bundle: Arc::clone(&bundle), fingerprint: fingerprint.clone(),
            scope: scope.clone(), policy_epoch: live_epoch,
        };
        let strict = GrantState { policy_epoch: None, ..grant.clone() };
        let get = Request { id: 1, method: "get_panel_state".into(), args: vec![json!(game)], target: RequestTarget::Loader };
        let set = Request {
            id: 2, method: "set_section_override".into(),
            args: vec![json!(game), json!("lsfg"), json!(true), json!(game)], target: RequestTarget::Loader,
        };
        let update = Request {
            id: 3, method: "update_settings".into(),
            args: vec![json!(game), json!({"fg_enabled": false}), json!(false), json!("lsfg"), json!(game)],
            target: RequestTarget::Loader,
        };
        let req = |method: &str, args: Vec<Value>| Request {
            id: 9, method: method.into(), args, target: RequestTarget::Loader,
        };

        // Getter: host snapshot for the same active game only. Default
        // (non-strict) local policy no longer has an LSFG method exclusion:
        // the manifest-free action permit is eligible for every LSFG method.
        assert_eq!(grant.lsfg_snapshot_game(&get, &fence), Some(game));
        assert!(grant.policy_action(&get, &fence, &view).is_some());
        for args in [vec![json!(0)], vec![json!(game + 1)], vec![], vec![json!(game), json!(game)]] {
            let r = req("get_panel_state", args);
            assert_eq!(grant.lsfg_snapshot_game(&r, &fence), None);
        }
        // Strict mode withholds the policy epoch: no snapshot and no action.
        assert_eq!(strict.lsfg_snapshot_game(&get, &fence), None);
        assert!(strict.policy_action(&get, &fence, &view).is_none());
        // The old snapshot-only LSFG carve-out is retired: default (non-strict)
        // policy has no LSFG method denial any more, so all three are eligible
        // for the same manifest-free permit. Strict mode still mints nothing.
        for request in [&get, &set, &update] {
            assert!(grant.policy_action(request, &fence, &view).is_some(), "{}", request.method);
            assert!(strict.policy_action(request, &fence, &view).is_none(), "{}", request.method);
        }
        // running_appid == viewed_appid == Some(game) is required. A
        // viewed-only (library browsing) id, a running-only id, differing ids
        // and zero never qualify.
        for badinfo in [
            json!({"runtime": {"running": true}, "viewedAppId": game}),
            json!({"runtime": {"running": true}, "game": {"appid": game}}),
            json!({"runtime": {"running": true}, "viewedAppId": game, "game": {"appid": game + 1}}),
            json!({"runtime": {"running": false}, "viewedAppId": game, "game": {"appid": game}}),
            json!({"runtime": {"running": true}, "viewedAppId": 0, "game": {"appid": 0}}),
            json!({"runtime": {"running": true}, "viewedAppId": u64::from(u32::MAX) + 5,
                   "game": {"appid": u64::from(u32::MAX) + 5}}),
        ] {
            let bad = ContextFence::with_owner(&badinfo, Some(owner));
            assert_eq!(grant.lsfg_snapshot_game(&get, &bad), None, "{badinfo}");
        }
        // Owner mismatch, a closed fence and a stale revocation epoch snapshot
        // never inherit the capability.
        let other_owner = ContextFence::with_owner(&info, Some(owner + 1));
        assert_eq!(grant.lsfg_snapshot_game(&get, &other_owner), None);
        let mut closed = ContextFence::with_owner(&info, Some(owner));
        closed.closed = true;
        assert_eq!(grant.lsfg_snapshot_game(&get, &closed), None);
        let wrong_owner = GrantState { owner: owner + 1, ..grant.clone() };
        assert_eq!(wrong_owner.lsfg_snapshot_game(&get, &fence), None);
        let wrong_epoch = GrantState { policy_epoch: Some(Some(12345)), ..grant.clone() };
        assert_eq!(wrong_epoch.lsfg_snapshot_game(&get, &fence), None);
        // The old explicit-review classification remains in place.
        assert!(standard::HostSafetyPolicy::is_non_readonly_getter(LSFG_PLUGIN, "get_panel_state"));
        assert_eq!(standard::HostSafetyPolicy::session_access(LSFG_PLUGIN, "get_panel_state", &[json!(game)], true), Access::Confirm);
    }

    #[test]
    fn wave50_lsfg_snapshot_revalidates_after_await() {
        use std::fs;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let (mut plugin, bundle) = super::super::super::bundle::fixture_install(
            &home, LSFG_PLUGIN, "1.0.4-motion862.research.2", true,
        ).unwrap();
        plugin.status = super::super::super::inventory::Status::Loaded;
        plugin.loaded_version = Some("1.0.4-motion862.research.2".into());
        let fingerprint = bundle.grant_fingerprint().unwrap();
        let owner = 76561198077775054u64;
        let game = 553420u32;
        let scope = grants::test_view_scope(&tmp.path().join("config"), owner, &plugin, &fingerprint);
        let info = json!({"runtime": {"running": true}, "viewedAppId": game, "game": {"appid": game}});
        let fence = ContextFence::with_owner(&info, Some(owner));
        let view = ViewGen::new();
        let bundle = Arc::new(bundle);
        let grant = GrantState {
            owner, plugin: plugin.clone(), bundle: Arc::clone(&bundle), fingerprint: fingerprint.clone(),
            scope: scope.clone(), policy_epoch: scope.policy_epoch(),
        };
        let get = Request { id: 1, method: "get_panel_state".into(), args: vec![json!(game)], target: RequestTarget::Loader };
        let at_start = view.active();
        assert!(lsfg_snapshot_still_current(Some(&grant), &get, &fence, &view, at_start, game));
        assert!(lsfg_snapshot_outcome(Some(json!({"ok": true})), true).is_ok());
        // No snapshot (missing/old global, unreadable) and every stale result
        // are unavailable, never a signal to fall through to the native path.
        assert!(lsfg_snapshot_outcome(None, true).is_err());
        assert!(lsfg_snapshot_outcome(Some(json!({"ok": true})), false).is_err());

        // 1) view generation changed (view closed/reopened during the read).
        view.advance();
        assert!(!lsfg_snapshot_still_current(Some(&grant), &get, &fence, &view, at_start, game));
        assert!(lsfg_snapshot_still_current(Some(&grant), &get, &fence, &view, view.active(), game));
        // 2) game switch: another running game, or browsing a different game.
        let switched = ContextFence::with_owner(
            &json!({"runtime": {"running": true}, "viewedAppId": game + 1, "game": {"appid": game + 1}}), Some(owner));
        assert!(!lsfg_snapshot_still_current(Some(&grant), &get, &switched, &view, view.active(), game));
        let browsed = ContextFence::with_owner(
            &json!({"runtime": {"running": true}, "viewedAppId": game + 1, "game": {"appid": game}}), Some(owner));
        assert!(!lsfg_snapshot_still_current(Some(&grant), &get, &browsed, &view, view.active(), game));
        assert_eq!(grant.lsfg_snapshot_game(&get, &switched), None);
        // 3) owner mismatch.
        let other_owner = ContextFence::with_owner(&info, Some(owner + 1));
        assert!(!lsfg_snapshot_still_current(Some(&grant), &get, &other_owner, &view, view.active(), game));
        // 4) revocation epoch bump, observed in the store after the await.
        let bumped = scope.epoch().unwrap();
        assert_eq!(scope.policy_epoch(), Some(Some(bumped)));
        assert_eq!(grant.lsfg_snapshot_game(&get, &fence), None);
        assert!(!lsfg_snapshot_still_current(Some(&grant), &get, &fence, &view, view.active(), game));
        // A fresh grant that carries the new epoch is checked again normally.
        let regrant = GrantState { policy_epoch: Some(Some(bumped)), ..grant.clone() };
        assert_eq!(regrant.lsfg_snapshot_game(&get, &fence), Some(game));
        // 5) a changed bundle invalidates the reviewed install fingerprint
        // anchor that the owner's view consent recorded.
        fs::write(home.join("homebrew/plugins/lsfg-vk-+-sgsr/dist/index.js"), b"export default 2;").unwrap();
        assert_eq!(bundle.grant_fingerprint(), None);
        assert_eq!(regrant.lsfg_snapshot_game(&get, &fence), None);
        assert!(!lsfg_snapshot_still_current(Some(&regrant), &get, &fence, &view, view.active(), game));
    }

    #[test]
    fn wave50_lsfg_telemetry_is_field_whitelisted() {
        let game = 553420u32;
        let good = json!({
            "app_id": "553420", "native_fps": 60.5, "output_fps": 121.0, "multiplier": 2,
            "sgsr_sharpness": 1.5, "native_frametime_ms": 16.5, "output_frametime_ms": 8.2,
            "output_frametime_p95_ms": 9.1, "present_latency_ms": 20, "output_width": 1920,
            "output_height": 1080, "post_fg_width": 1920, "post_fg_height": 1080,
            "render_width": 1280, "render_height": 720, "r31_tail_admissions": 5,
            "r31_tail_requested": 6, "fg_active": true, "sgsr_active": false,
            "low_latency_pacing_active": false, "lsfg_fp16_active": true,
            "panel_divisor_pacing_active": false, "passthrough_active": false,
            "phase_fifo_active": true, "sgsr_fp16_active": false, "vela_detected": false,
            "vela_yielded_sgsr": false, "fg_backend": "odin", "skip_reason": "native_res",
            "odin_model": "cunny", "odin_paired_4x_reason": "none",
            "odin_batch_4x_reason": "none", "r20_fusion_route": "inactive",
            "r22_fusion_route": "inactive",
            "name": "Other Game", "game_name": "Other Game", "dll_path": "/tmp/x.dll",
            "nested": {"name": "leak"}, "flag_string": "x", "native_fps_bad": 1
        });
        let out = lsfg_project_telemetry(Some(&good), game);
        assert_eq!(out["app_id"], json!(game));
        assert_eq!(out["native_fps"], json!(60.5));
        assert_eq!(out["fg_active"], json!(true));
        assert_eq!(out["fg_backend"], json!("odin"));
        assert_eq!(out["output_width"], json!(1920));
        let s = serde_json::to_string(&out).unwrap();
        for needle in ["Other Game", "dll_path", "nested", "flag_string", "native_fps_bad", "game_name"] {
            assert!(!s.contains(needle), "{needle} leaked: {s}");
        }
        assert!(out.get("name").is_none());
        // Strict app id: missing, mismatched, zero or odd shapes -> null.
        for raw in [json!({}), json!({"app_id": "999999"}), json!({"app_id": game + 1}),
                    json!({"app_id": null}), json!({"app_id": " 553420"}), json!({"app_id": "553420.0"}),
                    json!({"app_id": 0})] {
            assert_eq!(lsfg_project_telemetry(Some(&raw), game), Value::Null, "{raw}");
        }
        assert_eq!(lsfg_project_telemetry(None, game), Value::Null);
        // Numeric app id is fine; bad field values are dropped field by field.
        let mixed = json!({"app_id": game, "native_fps": "60", "output_fps": 1e308,
                           "fg_active": 1, "fg_backend": "has space", "sgsr_sharpness": null,
                           "output_width": 1920});
        let out = lsfg_project_telemetry(Some(&mixed), game);
        assert_eq!(out["app_id"], json!(game));
        assert_eq!(out["output_width"], json!(1920));
        assert!(out.get("native_fps").is_none());
        assert!(out.get("output_fps").is_none());
        assert!(out.get("fg_active").is_none());
        assert!(out.get("fg_backend").is_none());
        assert!(out.get("sgsr_sharpness").is_none());
    }

    #[test]
    fn wave51_default_full_local_allow_gate_requires_bridge_owner_session_and_non_strict_consent() {
        use std::ffi::OsStr;
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(OsStr::new("1")));
        assert!(default_full_local_allow(default, true, false, false, true, true, false));
        // A missing document token/bridge, public page, fixture/probe,
        // synthetic context, missing owner or missing Loader session never allow.
        assert!(!default_full_local_allow(default, false, false, false, true, true, false));
        assert!(!default_full_local_allow(default, true, true, false, true, true, false));
        // Collection preview is compatible with default full local allow.
        assert!(default_full_local_allow(default, true, false, true, true, true, false));
        assert!(!default_full_local_allow(default, true, false, false, false, true, false));
        assert!(!default_full_local_allow(default, true, false, false, true, false, false));
        assert!(!default_full_local_allow(default, true, false, false, true, true, true));
        // strict_consent=true keeps the complete legacy per-request review model.
        assert!(!default_full_local_allow(strict, true, false, false, true, true, false));
        for value in ["0", "false", "true", "1", "invalid"] {
            let consent = grants::ConsentMode::from_setting(Some(OsStr::new(value)));
            assert_eq!(
                default_full_local_allow(consent, true, false, false, true, true, false),
                value == "0" || value == "false",
                "{value}"
            );
        }
    }

    #[test]
    fn wave52_default_full_local_allow_with_preview_keeps_bridge_owner_session_gates() {
        use std::ffi::OsStr;
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(OsStr::new("1")));
        // has_preview=true is the normal default auto-disclosure path. It must
        // still be full_local_allow while the document-token bridge, owner and
        // live Loader session are present.
        assert!(default_full_local_allow(default, true, false, true, true, true, false));
        for (bridge_ok, fixture, owner, session, synthetic, label) in [
            (false, false, true, true, false, "missing document-token bridge"),
            (true, true, true, true, false, "fixture/public probe"),
            (true, false, false, true, false, "ownerless view"),
            (true, false, true, false, false, "missing live Loader session"),
            (true, false, true, true, true, "synthetic context"),
        ] {
            assert!(
                !default_full_local_allow(default, bridge_ok, fixture, true, owner, session, synthetic),
                "{label}"
            );
        }
        // Strict mode never obtains the default allow, preview or not.
        assert!(!default_full_local_allow(strict, true, false, true, true, true, false));
    }

    #[test]
    fn p06b_boot_strict_consent_only_opens_cross_plugin_connect_when_full_local_allow_passes() {
        use std::ffi::OsStr;
        let default = grants::ConsentMode::from_setting(None);
        let strict = grants::ConsentMode::from_setting(Some(OsStr::new("1")));
        let full_real = default_full_local_allow(default, true, false, false, true, true, false);
        assert!(!boot_strict_consent(full_real));

        // Strict consent, fixtures, ownerless, unbridged, missing-session, and
        // synthetic views must ALWAYS advertise strictConsent=true to JS.
        for disallowed in [
            default_full_local_allow(strict, true, false, false, true, true, false),
            default_full_local_allow(default, false, false, false, true, true, false),
            default_full_local_allow(default, true, true, false, true, true, false),
            default_full_local_allow(default, true, false, false, false, true, false),
            default_full_local_allow(default, true, false, false, true, false, false),
            default_full_local_allow(default, true, false, false, true, true, true),
        ] {
            assert!(boot_strict_consent(disallowed));
        }
    }

    #[test]
    fn p01a_06_classify_external_url_target_distinguishes_loopback_webui_and_blocks_unsafe_targets() {
        assert_eq!(
            classify_external_url_target(
                "http://127.0.0.1:9090/ui/yacd/#/proxies?hostname=127.0.0.1&port=9090&secret=tok"
            ),
            ExternalUrlTarget::LoopbackWebUi(
                "http://127.0.0.1:9090/ui/yacd/#/proxies?hostname=127.0.0.1&port=9090&secret=tok"
                    .into()
            )
        );
        assert_eq!(
            classify_external_url_target("http://localhost:9090/ui/yacd/"),
            ExternalUrlTarget::LoopbackWebUi("http://localhost:9090/ui/yacd/".into())
        );
        assert_eq!(
            classify_external_url_target("http://[::1]:9090/ui/metacubexd/"),
            ExternalUrlTarget::LoopbackWebUi("http://[::1]:9090/ui/metacubexd/".into())
        );
        assert_eq!(
            classify_external_url_target("https://example.org/docs"),
            ExternalUrlTarget::ExternalBrowser("https://example.org/docs".into())
        );
        for blocked in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "http://127.0.0.1:1337/auth/token",
            "http://localhost:1337/plugins",
            "http://0.0.0.0:1337/plugins",
            "http://127.0.0.1:8887/",
            "http://127.0.0.1:80/",
            "http://127.0.0.1/ui",
            "http://user:pass@127.0.0.1:9090/ui",
            "http://127.0.0.1:9090/ui/../secret",
            "http://127.0.0.1:9090/run/vela-npu/power/mode",
            "http://127.0.0.1:9090/ui\nX-Injected: 1",
        ] {
            assert_eq!(
                classify_external_url_target(blocked),
                ExternalUrlTarget::Rejected,
                "{blocked}"
            );
        }
    }

    fn m31l_publish_visual_prefs(
        ctx: &egui::Context,
        reduced_motion: bool,
        high_contrast: bool,
        scale_pct: u8,
        cache_css: bool,
    ) -> String {
        use super::super::super::theme_bridge::{
            DeckySkinTheme, DeckyVisualPrefs, VISUAL_PREF_CACHE_KEY,
        };
        let prefs = DeckyVisualPrefs::new(
            DeckySkinTheme::SteamGameMode,
            reduced_motion,
            high_contrast,
            scale_pct,
        );
        let css = prefs.render_css_variables();
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique("aurora_decky_live_reduced_motion"), reduced_motion);
            d.insert_temp(egui::Id::unique("aurora_decky_live_high_contrast"), high_contrast);
            d.insert_temp(
                egui::Id::unique("aurora_decky_live_scale_pct"),
                prefs.clamped_ui_scale_pct(),
            );
            if cache_css {
                d.insert_temp(egui::Id::unique(VISUAL_PREF_CACHE_KEY), prefs);
                d.insert_temp(egui::Id::unique(native_modal::LIVE_THEME_CTX_KEY), css.clone());
            } else {
                // Simulate Odin secondary drawer wake-up invalidating cached CSS.
                let _ = d.remove_temp::<String>(egui::Id::unique(native_modal::LIVE_THEME_CTX_KEY));
            }
        });
        css
    }

    fn m31l_assert_theme_css(
        css: &str,
        reduced_motion: bool,
        high_contrast: bool,
        scale_pct: u8,
    ) {
        assert!(css.contains(&format!("--aurora-ui-scale-pct: {scale_pct}%;")), "{css}");
        assert!(css.contains(&format!("font-size: {scale_pct}%;")), "{css}");
        let contrast = if high_contrast {
            "--decky-contrast: more;"
        } else {
            "--decky-contrast: normal;"
        };
        assert!(css.contains(contrast), "missing {contrast}");
        assert_eq!(
            css.contains("transition-duration: 0ms !important;"),
            reduced_motion,
            "reduced_motion={reduced_motion}"
        );
    }

    fn m31l_fixture_plugin() -> Plugin {
        Plugin {
            name: "M31lThemeSyncFixture".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: super::super::super::inventory::Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        }
    }

    #[tokio::test]
    async fn m31l_live_theme_sync_on_mount_resume_and_running_prefs_change() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            let ctx = egui::Context::default();
            let boot_css = m31l_publish_visual_prefs(&ctx, false, false, 100, true);
            m31l_assert_theme_css(&boot_css, false, false, 100);
            let info = json!({
                "themeCss": boot_css,
                "lockScreenActive": false,
                "language": lang.steam_name(),
            });
            let (events_tx, mut events_rx) = mpsc::channel(16);
            let (actions_tx, mut actions_rx) = mpsc::channel(16);
            let (write_tx, mut write_rx) = mpsc::channel(16);
            let (recv_tx, mut recv_rx) = mpsc::channel(16);
            let client = Client {
                modal_hub: Some(native_modal::NativeModalHub::default()),
                view_read_only: Arc::default(),
                events: events_tx,
                ctx: ctx.clone(),
                frames: Arc::new(Mutex::new(None)),
            };
            let plugin = m31l_fixture_plugin();
            let hooks = RuntimeHooks {
                live_theme_css: Some(super::super::read_live_theme_css),
                ..Default::default()
            };
            let task = tokio::spawn(async move {
                serve_fixture_for_test(
                    &plugin,
                    info,
                    &client,
                    &mut actions_rx,
                    &write_tx,
                    &mut recv_rx,
                    hooks,
                )
                .await
            });

            // Let serve() consume the initial t=0 interval tick while !mounted.
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert!(write_rx.try_recv().is_err());

            // (1) Startup window theme change: SyncLiveTheme must wait until
            // mounted, and mounted must immediately emit update(themeCss) ahead
            // of any subsequent Page action.
            let mount_css = m31l_publish_visual_prefs(&ctx, true, true, 125, true);
            m31l_assert_theme_css(&mount_css, true, true, 125);
            actions_tx.send(Action::SyncLiveTheme).await.unwrap();
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
            assert!(write_rx.try_recv().is_err(), "{lang:?}: no update before mounted");

            recv_tx
                .send(renderer::Event::Message(json!({"type": "mounted", "alwaysRender": true})))
                .await
                .unwrap();
            recv_tx
                .send(renderer::Event::Frame(renderer::PaintFrame::new(egui::ColorImage::filled(
                    [2, 2],
                    egui::Color32::BLACK,
                ), 0)))
                .await
                .unwrap();
            let notice = timeout(Duration::from_secs(2), events_rx.recv())
                .await
                .expect("alwaysRender notice")
                .expect("events open");
            assert!(matches!(notice, Notice::AlwaysRender(true)));
            actions_tx
                .send(Action::Page(json!({"action": "key", "data": "accept"})))
                .await
                .unwrap();
            let mount_update = timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("immediate mount themeCss update")
                .expect("write open");
            let mount_sentinel = timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("post-mount sentinel")
                .expect("write open");
            assert_eq!(
                mount_update,
                json!({"action": "update", "data": {"themeCss": mount_css}}),
                "{lang:?}: mounted must immediately push startup theme delta"
            );
            assert_eq!(mount_sentinel, json!({"action": "key", "data": "accept"}));
            assert!(write_rx.try_recv().is_err());

            // (2) always_render paused (visible=false): theme changed while hidden
            // (including Odin cache invalidation) must push update(themeCss)
            // strictly before visible(true).
            actions_tx
                .send(Action::Page(json!({"action": "visible", "data": false})))
                .await
                .unwrap();
            assert_eq!(
                timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false})
            );

            let resume_150_css = m31l_publish_visual_prefs(&ctx, false, true, 150, false);
            m31l_assert_theme_css(&resume_150_css, false, true, 150);
            actions_tx
                .send(Action::Page(json!({"action": "visible", "data": true})))
                .await
                .unwrap();
            let pre_show_update = timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("pre-visible themeCss update")
                .expect("write open");
            let show = timeout(Duration::from_secs(2), write_rx.recv())
                .await
                .expect("visible true after themeCss")
                .expect("write open");
            assert_eq!(
                pre_show_update,
                json!({"action": "update", "data": {"themeCss": resume_150_css}}),
                "{lang:?}: update(themeCss) must precede visible(true)"
            );
            assert_eq!(show, json!({"action": "visible", "data": true}));
            assert!(write_rx.try_recv().is_err());

            // Pause and resume with no theme change: only visible(true) is emitted.
            actions_tx
                .send(Action::Page(json!({"action": "visible", "data": false})))
                .await
                .unwrap();
            assert_eq!(
                timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": false})
            );
            actions_tx
                .send(Action::Page(json!({"action": "visible", "data": true})))
                .await
                .unwrap();
            assert_eq!(
                timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
                json!({"action": "visible", "data": true})
            );
            assert!(write_rx.try_recv().is_err());

            // (3) Running visual_prefs transitions across 100%/125%/150%,
            // high-contrast and reduced-motion push immediately via SyncLiveTheme,
            // and unchanged sync emits zero duplicate packets.
            for (rm, hc, scale) in [
                (true, false, 125_u8),
                (true, true, 150_u8),
                (false, false, 100_u8),
            ] {
                let next_css = m31l_publish_visual_prefs(&ctx, rm, hc, scale, true);
                m31l_assert_theme_css(&next_css, rm, hc, scale);
                actions_tx.send(Action::SyncLiveTheme).await.unwrap();
                actions_tx
                    .send(Action::Page(json!({"action": "key", "data": "down"})))
                    .await
                    .unwrap();
                let pushed = timeout(Duration::from_secs(2), write_rx.recv())
                    .await
                    .expect("immediate live theme update")
                    .expect("write open");
                let sentinel = timeout(Duration::from_secs(2), write_rx.recv())
                    .await
                    .expect("sentinel key")
                    .expect("write open");
                assert_eq!(
                    pushed,
                    json!({"action": "update", "data": {"themeCss": next_css}}),
                    "{lang:?}: rm={rm} hc={hc} scale={scale}"
                );
                assert_eq!(sentinel, json!({"action": "key", "data": "down"}));

                actions_tx.send(Action::SyncLiveTheme).await.unwrap();
                actions_tx
                    .send(Action::Page(json!({"action": "key", "data": "up"})))
                    .await
                    .unwrap();
                let only_sentinel = timeout(Duration::from_secs(2), write_rx.recv())
                    .await
                    .expect("sentinel without duplicate update")
                    .expect("write open");
                assert_eq!(only_sentinel, json!({"action": "key", "data": "up"}));
                assert!(write_rx.try_recv().is_err());
            }

            drop(actions_tx);
            assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Ok(()));
        }
    }

    #[tokio::test]
    async fn m31l_mounted_without_theme_delta_emits_no_redundant_update() {
        let ctx = egui::Context::default();
        let boot_css = m31l_publish_visual_prefs(&ctx, false, false, 100, true);
        let info = json!({"themeCss": boot_css, "lockScreenActive": false, "language": "schinese"});
        let (events_tx, mut events_rx) = mpsc::channel(8);
        let (actions_tx, mut actions_rx) = mpsc::channel(8);
        let (write_tx, mut write_rx) = mpsc::channel(8);
        let (recv_tx, mut recv_rx) = mpsc::channel(8);
        let client = Client {
            modal_hub: Some(native_modal::NativeModalHub::default()),
            view_read_only: Arc::default(),
            events: events_tx,
            ctx,
            frames: Arc::new(Mutex::new(None)),
        };
        let plugin = m31l_fixture_plugin();
        let hooks = RuntimeHooks {
            live_theme_css: Some(super::super::read_live_theme_css),
            ..Default::default()
        };
        let task = tokio::spawn(async move {
            serve_fixture_for_test(
                &plugin,
                info,
                &client,
                &mut actions_rx,
                &write_tx,
                &mut recv_rx,
                hooks,
            )
            .await
        });

        recv_tx
            .send(renderer::Event::Message(json!({"type": "mounted", "alwaysRender": true})))
            .await
            .unwrap();
        recv_tx
            .send(renderer::Event::Frame(renderer::PaintFrame::new(egui::ColorImage::filled(
                [2, 2],
                egui::Color32::BLACK,
            ), 0)))
            .await
            .unwrap();
        assert!(matches!(
            timeout(Duration::from_secs(2), events_rx.recv()).await.unwrap(),
            Some(Notice::AlwaysRender(true))
        ));
        actions_tx
            .send(Action::Page(json!({"action": "key", "data": "accept"})))
            .await
            .unwrap();
        assert_eq!(
            timeout(Duration::from_secs(2), write_rx.recv()).await.unwrap().unwrap(),
            json!({"action": "key", "data": "accept"})
        );
        assert!(write_rx.try_recv().is_err());

        drop(actions_tx);
        assert_eq!(timeout(Duration::from_secs(2), task).await.unwrap().unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn m31l_live_theme_sync_helper_dedupes_and_cancels_native_modal_on_lock() {
        let ctx = egui::Context::default();
        let mut last_theme_css = m31l_publish_visual_prefs(&ctx, false, false, 100, true);
        let mut last_lock_screen = false;
        let hub = native_modal::NativeModalHub::default();
        assert!(hub.bind_view(77));
        let mut modal_rx = hub
            .request(
                77,
                native_modal::NativeModalKind::CollectionSync {
                    plugin_name: "M31lThemeSyncFixture".into(),
                    name: "Local".into(),
                    appid_count: 1,
                },
            )
            .expect("modal armed");
        assert!(hub.has_active());

        let (events_tx, _events_rx) = mpsc::channel(8);
        let (write_tx, mut write_rx) = mpsc::channel(8);
        let client = Client {
            modal_hub: Some(hub.clone()),
            view_read_only: Arc::default(),
            events: events_tx,
            ctx: ctx.clone(),
            frames: Arc::new(Mutex::new(None)),
        };
        let mut projection = services::tech::ViewLease::bind(&json!({}), None, "fixture");
        let mut install_prompt_qa: Option<InstallPromptQa<'_>> = None;

        // Unchanged state emits nothing and preserves active native modal.
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert!(write_rx.try_recv().is_err());
        assert!(hub.has_active());
        assert!(modal_rx.try_recv().is_err());

        // Theme-only change emits themeCss only and keeps native modal active.
        let css_125 = m31l_publish_visual_prefs(&ctx, true, true, 125, true);
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"themeCss": css_125}})
        );
        assert!(hub.has_active());

        // Deduplicated on repeat.
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert!(write_rx.try_recv().is_err());

        // Lock-screen activation + theme restore emits both fields and cancels modal.
        let css_100 = m31l_publish_visual_prefs(&ctx, false, false, 100, true);
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(native_modal::LIVE_LOCK_CTX_KEY), true);
        });
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"themeCss": css_100, "lockScreenActive": true}})
        );
        assert!(!hub.has_active());
        assert_eq!(modal_rx.try_recv().ok(), Some(native_modal::NativeModalOutcome::Cancelled));

        // Repeat while locked is deduplicated; unlock emits lockScreenActive=false only.
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert!(write_rx.try_recv().is_err());

        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(native_modal::LIVE_LOCK_CTX_KEY), false);
        });
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"lockScreenActive": false}})
        );
        assert!(write_rx.try_recv().is_err());

        // Lock revocation is independent of hidden cosmetic state. The
        // last presented CSS remains unchanged until a later show refresh.
        let mut hidden_modal_rx = hub
            .request(
                77,
                native_modal::NativeModalKind::CollectionSync {
                    plugin_name: "M31lThemeSyncFixture".into(),
                    name: "Local".into(),
                    appid_count: 1,
                },
            )
            .expect("hidden modal armed");
        let deferred_css = m31l_publish_visual_prefs(&ctx, false, true, 150, true);
        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(native_modal::LIVE_LOCK_CTX_KEY), true);
        });
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            false,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"lockScreenActive": true}})
        );
        assert_eq!(last_theme_css, css_100);
        assert!(!hub.has_active());
        assert_eq!(hidden_modal_rx.try_recv().ok(), Some(native_modal::NativeModalOutcome::Cancelled));

        ctx.data_mut(|d| {
            d.insert_temp(egui::Id::unique(native_modal::LIVE_LOCK_CTX_KEY), false);
        });
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            false,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"lockScreenActive": false}})
        );
        assert_eq!(last_theme_css, css_100);
        sync_live_theme_and_lock(
            &client,
            Some(super::super::read_live_theme_css),
            true,
            &mut last_theme_css,
            &mut last_lock_screen,
            &mut projection,
            77,
            &mut install_prompt_qa,
            false,
            &write_tx,
        )
        .await
        .unwrap();
        assert_eq!(
            write_rx.try_recv().unwrap(),
            json!({"action": "update", "data": {"themeCss": deferred_css}})
        );
        assert_eq!(last_theme_css, deferred_css);
        assert!(write_rx.try_recv().is_err());
    }
}
