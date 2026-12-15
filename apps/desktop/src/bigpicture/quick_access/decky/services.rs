//! Read-only SteamUI requests. The host owns the snapshot. JavaScript may
//! supply a method and arguments, never a source of inventory or settings.
use super::context::{DEMO, GAME, MAX_BYTES, SHORTCUT, title};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Write};

const MAX_TOOLS: usize = 128;
const TOOLS: &str = "compatTools";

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
    // Aurora does not currently persist a Gamescope resolution override.
    // Only an explicit value from a trusted snapshot can answer this API.
    let raw = row.get("resolution")?;
    if raw.is_null() {
        return Some(Value::Null);
    }
    let text = raw.as_str()?;
    let dimension = |d: &str| {
        !d.starts_with('0') && d.len() <= 5 && d.bytes().all(|b| b.is_ascii_digit()) && d.parse::<u16>().is_ok_and(|v| v != 0)
    };
    if matches!(text, "Default" | "Native") || text.split_once('x').is_some_and(|(x, y)| dimension(x) && dimension(y)) {
        Some(json!(text))
    } else {
        None
    }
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
    // Never return a non-empty command, even if a future producer adds one.
    if row["launch_options"].as_str() == Some("") {
        value["launch_options"] = json!("");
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
}
