//! One-shot metadata for the Decky frontend. No service calls, filesystem
//! probes, subscriptions, or user configuration writes are made here.
use crate::bigpicture::{Frame, Playback, screens};
use crate::builtin::library::Library;
use model::{AppId, InstallState};
#[cfg(test)]
use model::SteamId;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;
pub(super) const ODIN3_NPU_POWER_PLUGIN: &str = "Odin3 NPU Power";
// EProtoAppType in crates/proto/protos/enums.proto.
pub(super) const GAME: u32 = 1;
pub(super) const DEMO: u32 = 8;
pub(super) const SHORTCUT: u32 = 0x4000_0000;

/// The runtime isolates reserved plugin identities. This is distinct from
/// whether one exact typed power change can be submitted for native review.
pub(super) fn is_strictly_read_only_plugin(plugin_name: &str) -> bool {
    plugin_name == ODIN3_NPU_POWER_PLUGIN || super::grants::is_npu_plugin(plugin_name)
}

/// Enforce host read-only policy on an outbound Decky context snapshot.
pub(super) fn enforce_plugin_policy(data: &mut Value, plugin_name: &str) {
    let Some(obj) = data.as_object_mut() else { return };
    let isolated = is_strictly_read_only_plugin(plugin_name);
    if isolated {
        obj.insert("readOnly".into(), Value::Bool(true));
    }
    if isolated || plugin_name == "Vela" {
        // Never claim that enabling a writer grants access, or that the
        // ability to change another Vela preference grants hardware access.
        // An unopened view cannot claim that a writer attests this plugin.
        let access = "unavailable";
        obj.insert("npuPowerWriteAccess".into(), Value::String(access.into()));
        if matches!(plugin_name, ODIN3_NPU_POWER_PLUGIN | "Vela") {
            obj.insert("npuPowerConfirmation".into(), Value::String("perRequest".into()));
        }
    }
}

/// Only the native runtime calls this after opening and checking a real session.
pub(super) fn publish_power_review(data: &mut Value, name: &str, available: bool) {
    if matches!(name, ODIN3_NPU_POWER_PLUGIN | "Vela") {
        data["npuPowerWriteAccess"] = json!(if available { "requiresNativeReview" } else { "unavailable" });
        data["npuPowerConfirmation"] = json!("perRequest");
    }
}

/// Map a Steam language name or BCP-47 tag to a standardized locale code
/// (e.g. `"schinese"` -> `"zh-CN"`, `"english"` -> `"en"`).
pub(super) fn locale_for_language(language: &str) -> &'static str {
    i18n::Lang::from_code(language.trim())
        .unwrap_or_else(i18n::language)
        .code()
}

/// An explicit allowlist. Never serialize a client model or shortcut directly.
#[derive(Clone, Copy, Serialize)]
struct App<'a> {
    appid: AppId,
    display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_type: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed: Option<bool>,
    // Sanitized Aurora-local launch options only; credential-bearing or
    // control-character strings are omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_options: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    global_compat_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minutes_playtime_forever: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rt_last_time_played: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_on_disk: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steam_deck_compat_category: Option<u8>,
}

const MAX_LAUNCH_OPTIONS_BYTES: usize = 2048;

/// Sanitize an Aurora-local launch-options string so plugins (e.g. LSFG-VK,
/// Vela, Armada Control) can read safe launch wrappers (`lsfg %command%`,
/// `MANGOHUD=1 %command%`) while credentials, control/bidi characters, and
/// `/run/vela-npu/power` paths are never exposed.
pub(super) fn sanitize_launch_options(raw: &str) -> Option<&str> {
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
        "refresh_token",
        "access_token",
        "sessionid",
        " -token ",
        " -password ",
        " -auth ",
        "/run/vela-npu/power",
    ] {
        if lower.contains(sensitive) {
            return None;
        }
    }
    Some(raw)
}

type Catalog<'a> = BTreeMap<AppId, App<'a>>;

/// Local names are user-editable. A name containing a command, path or
/// account identifier is not a useful public title. Drop the entire entry.
pub(super) fn title(s: &str) -> Option<&str> {
    if s.len() > 512 || s.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    }) {
        return None;
    }
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    if s.is_empty()
        || s.contains(['/', '\\', '@', '<', '>', '='])
        || s.starts_with(['-', '~'])
        || [
            "www.",
            "http:",
            "https:",
            "steam:",
            "file:",
            "data:",
            "javascript:",
            "mailto:",
            "%command%",
            " --",
            "bearer ",
            "token:",
            "password:",
            "passwd:",
            "refresh_token",
            "access_token",
            "authorization:",
            "api_key:",
            "apikey:",
            "sessionid:",
            " -token ",
            " -password ",
            " -auth ",
            "accountid:",
            "steamid:",
        ]
        .iter()
        .any(|pattern| lower.contains(pattern))
        || s.split(|c: char| !c.is_ascii_digit()).any(|v| v.len() >= 16)
    {
        return None;
    }
    Some(s)
}

/// The Compatibility page only offers the entire registered list when
/// a Linux-only build cannot be selected. A Windows-only launch table
/// establishes that without checking any executable or mount.
fn windows_only(launch: &[model::LaunchOption]) -> bool {
    !launch.is_empty()
        && launch.iter().all(|opt| {
            if opt.executable.trim().is_empty() {
                return false;
            }
            if opt.os_list.is_empty() {
                let exe = opt.executable.to_ascii_lowercase();
                return exe.ends_with(".exe") || exe.ends_with(".bat");
            }
            opt.os_list.split(',').all(|platform| platform.trim() == "windows")
        })
}

fn install_state(state: InstallState) -> Option<bool> {
    match state {
        InstallState::Installed | InstallState::UpdateRequired => Some(true),
        InstallState::Downloading => Some(false),
        InstallState::Unknown => None,
    }
}

/// Never expose the last library owner's options while State has already
/// switched accounts. Missing authority is omitted, not a confirmed empty string.
fn scoped_launch_options<'a>(library: &'a Library, state: &client::State, id: AppId) -> Option<&'a str> {
    if state.steam_id == 0 || state.account == "demo"
        || !matches!(state.phase, client::state::Phase::LoggedIn)
    {
        return None;
    }
    sanitize_launch_options(library.game_launch_options_for(state.steam_id, id)?)
}

fn catalog<'a>(library: &'a Library, state: &'a client::State, local: &'a local::LocalState) -> Catalog<'a> {
    let mut rows = Catalog::new();
    // Local manifests are shared across accounts; play history is not.
    let owns_history = crate::offline_ui::owns_local_history(state, &local.accounts);
    let owned = state.apps.as_ref();
    // Aurora's local inventory is already cached. Prefer a complete manifest
    // when the same title occurs on multiple drives.
    let mut inventory = BTreeMap::new();
    for game in &local.games {
        if install_state(game.state) == Some(true) {
            inventory.insert(game.app_id, game);
        } else {
            inventory.entry(game.app_id).or_insert(game);
        }
    }
    if let Some(apps) = owned {
        for (&id, app) in apps {
            let installed = inventory.remove(&id);
            if id != app.app_id || !library.visible_to_plugins(id) {
                continue;
            }
            let app_type = match app.kind.as_str() {
                "game" => Some(GAME),
                "demo" => Some(DEMO),
                "" => None,
                _ => continue, // Don't reintroduce DLC or tools as local games.
            };
            let name = if app.name.trim().is_empty() {
                installed.map_or("", |g| g.name.as_str())
            } else {
                &app.name
            };
            let Some(display_name) = title(name) else { continue };
            let installed_game = installed;
            let history = installed_game.filter(|_| owns_history);
            let installed = match installed_game {
                Some(game) => install_state(game.state),
                None => (!local.libraries.is_empty()).then_some(false),
            };
            rows.insert(
                id,
                App {
                    appid: id,
                    display_name,
                    app_type,
                    installed,
                    launch_options: scoped_launch_options(library, state, id),
                    global_compat_tools: (installed == Some(true) && windows_only(&app.launch)).then_some(true),
                    minutes_playtime_forever: history.and_then(|g| g.playtime_minutes),
                    rt_last_time_played: history.and_then(|g| g.last_played),
                    size_on_disk: installed_game.filter(|g| g.size_on_disk > 0).map(|g| g.size_on_disk),
                    steam_deck_compat_category: (app.deck > 0).then_some(app.deck),
                },
            );
        }
    }
    for (id, game) in inventory {
        if library.visible_to_plugins(id)
            && let Some(display_name) = title(&game.name)
        {
            rows.insert(
                id,
                App {
                    appid: id,
                    display_name,
                    app_type: Some(GAME),
                    installed: install_state(game.state),
                    launch_options: scoped_launch_options(library, state, id),
                    global_compat_tools: None,
                    minutes_playtime_forever: if owns_history { game.playtime_minutes } else { None },
                    rt_last_time_played: if owns_history { game.last_played } else { None },
                    size_on_disk: (game.size_on_disk > 0).then_some(game.size_on_disk),
                    steam_deck_compat_category: None,
                },
            );
        }
    }
    for (id, name) in library.imported_shortcut_names(state.steam_id) {
        // A Steam title wins a malformed shortcut ID collision. A shortcut
        // cannot prove that its target is installed without probing it.
        if !owned.is_some_and(|apps| apps.contains_key(&id))
            && let Some(display_name) = title(name)
        {
            rows.entry(id).or_insert(App {
                appid: id,
                display_name,
                app_type: Some(SHORTCUT),
                installed: None,
                launch_options: None,
                global_compat_tools: None,
                minutes_playtime_forever: None,
                rt_last_time_played: None,
                size_on_disk: None,
                steam_deck_compat_category: None,
            });
        }
    }
    rows
}

fn local_inventory_entry<'a>(
    local: &'a local::LocalState,
    id: AppId,
) -> Option<&'a model::InstalledGame> {
    let mut chosen: Option<&'a model::InstalledGame> = None;
    for game in &local.games {
        if game.app_id != id {
            continue;
        }
        if install_state(game.state) == Some(true) {
            chosen = Some(game);
        } else if chosen.is_none() {
            chosen = Some(game);
        }
    }
    chosen
}

fn lookup_playback_app<'a>(
    library: &'a Library,
    state: &'a client::State,
    local: &'a local::LocalState,
    playback: Playback,
) -> Option<App<'a>> {
    if state.steam_id == 0 || !matches!(state.phase, client::state::Phase::LoggedIn) {
        return None;
    }
    match playback {
        Playback::Idle | Playback::Multiple | Playback::Shortcut { profile: None, .. } => None,
        Playback::Steam(id) => {
            if !library.visible_to_plugins(id) {
                return None;
            }
            if let Some(app) = state.apps.as_ref().and_then(|apps| apps.get(&id)) {
                if id != app.app_id {
                    return None;
                }
                let app_type = match app.kind.as_str() {
                    "game" => Some(GAME),
                    "demo" => Some(DEMO),
                    "" => None,
                    _ => return None, // Don't reintroduce DLC or tools as local games.
                };
                let installed_game = local_inventory_entry(local, id);
                let name = if app.name.trim().is_empty() {
                    installed_game.map_or("", |g| g.name.as_str())
                } else {
                    &app.name
                };
                let display_name = title(name)?;
                let owns_history = crate::offline_ui::owns_local_history(state, &local.accounts);
                let history = installed_game.filter(|_| owns_history);
                let installed = match installed_game {
                    Some(game) => install_state(game.state),
                    None => (!local.libraries.is_empty()).then_some(false),
                };
                return Some(App {
                    appid: id,
                    display_name,
                    app_type,
                    installed,
                    launch_options: scoped_launch_options(library, state, id),
                    global_compat_tools: (installed == Some(true) && windows_only(&app.launch)).then_some(true),
                    minutes_playtime_forever: history.and_then(|g| g.playtime_minutes),
                    rt_last_time_played: history.and_then(|g| g.last_played),
                    size_on_disk: installed_game.filter(|g| g.size_on_disk > 0).map(|g| g.size_on_disk),
                    steam_deck_compat_category: (app.deck > 0).then_some(app.deck),
                });
            }
            let game = local_inventory_entry(local, id)?;
            let display_name = title(&game.name)?;
            let owns_history = crate::offline_ui::owns_local_history(state, &local.accounts);
            Some(App {
                appid: id,
                display_name,
                app_type: Some(GAME),
                installed: install_state(game.state),
                launch_options: scoped_launch_options(library, state, id),
                global_compat_tools: None,
                minutes_playtime_forever: if owns_history { game.playtime_minutes } else { None },
                rt_last_time_played: if owns_history { game.last_played } else { None },
                size_on_disk: (game.size_on_disk > 0).then_some(game.size_on_disk),
                steam_deck_compat_category: None,
            })
        }
        Playback::Shortcut { profile: Some(id), .. } => {
            if !library.visible_to_plugins(id) {
                return None;
            }
            if state.apps.as_ref().is_some_and(|apps| apps.contains_key(&id)) {
                return None;
            }
            if local_inventory_entry(local, id).is_some_and(|game| title(&game.name).is_some()) {
                return None;
            }
            library
                .imported_shortcut_names(state.steam_id)
                .find_map(|(sid, name)| {
                    (sid == id)
                        .then(|| title(name))
                        .flatten()
                        .map(|display_name| App {
                            appid: id,
                            display_name,
                            app_type: Some(SHORTCUT),
                            installed: None,
                            launch_options: None,
                            global_compat_tools: None,
                            minutes_playtime_forever: None,
                            rt_last_time_played: None,
                            size_on_disk: None,
                            steam_deck_compat_category: None,
                        })
                })
        }
    }
}

fn visible_catalog<'a>(library: &'a Library, state: &'a client::State, local: &'a local::LocalState) -> Option<Catalog<'a>> {
    if state.steam_id == 0 || !matches!(state.phase, client::state::Phase::LoggedIn) {
        return None;
    }
    let rows = catalog(library, state, local);
    // On cold start, neither PICS nor a local scan may have answered yet.
    // An empty array would incorrectly tell JS that the library has loaded.
    (!rows.is_empty() || state.apps.is_some() || !local.libraries.is_empty()).then_some(rows)
}

fn screen(content: egui::Vec2, scale: f32, monitor: Option<egui::Vec2>) -> Value {
    // The page excludes the top and bottom bars. Only a real cached monitor
    // measurement can supply a pixel size. Never synthesize a game override.
    let mut out = json!({});
    let valid = |size: egui::Vec2| size.is_finite() && size.min_elem() >= 1. && size.max_elem() <= 65536.;
    if valid(content) {
        out["contentWidthPoints"] = json!(content.x);
        out["contentHeightPoints"] = json!(content.y);
    }
    if scale.is_finite() && scale > 0. {
        out["uiScale"] = json!(scale);
    }
    if let Some(size) = monitor.filter(|s| valid(*s)) {
        out["width"] = json!(size.x.round() as u32);
        out["height"] = json!(size.y.round() as u32);
    }
    out
}

fn build(rows: Option<&Catalog<'_>>, playback: Playback, detail: Option<u32>, screen: Value, limit: usize) -> Value {
    let current = match playback {
        Playback::Steam(id) => rows.and_then(|r| r.get(&id)).filter(|app| app.app_type != Some(SHORTCUT)),
        Playback::Shortcut { profile: Some(id), .. } => {
            rows.and_then(|r| r.get(&id)).filter(|app| app.app_type == Some(SHORTCUT))
        }
        _ => None,
    };
    let viewed = detail.filter(|id| rows.is_some_and(|r| r.contains_key(id)));
    let mut data = json!({
        "readOnly":true,
        "language":i18n::language().steam_name(),
        "game":current,
        "viewedAppId":viewed,
    });
    if screen.as_object().is_some_and(|m| !m.is_empty()) {
        data["screen"] = screen;
    }
    if current.is_some() || playback == Playback::Idle {
        data["runtime"] = json!({"running":current.is_some()});
    }
    let Some(rows) = rows else { return data };
    // The JS adapter treats any array as the complete library. If it would
    // exceed the cap, withhold it instead of exposing a misleading prefix.
    // Count actual compact UTF-8 including escaping, punctuation and commas.
    let mut used = serde_json::to_vec(&data).map_or(limit, |v| v.len()) + br#","apps":[]"#.len();
    let mut scratch = Vec::new();
    if used > limit {
        return data;
    }
    for (index, row) in rows.values().enumerate() {
        scratch.clear();
        if serde_json::to_writer(&mut scratch, row).is_err() {
            return data;
        }
        used += scratch.len() + usize::from(index != 0);
        if used > limit {
            return data;
        }
    }
    data["apps"] = json!(rows.values().collect::<Vec<_>>());
    data
}

fn safe_account_name(raw: &str) -> Option<&str> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 128
        || s.chars().any(|c| {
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
        return None;
    }
    Some(s)
}

/// Sanitized read-only login identity for the Decky `loginStore` shim.
/// Populated only while an Aurora account is signed in; never contains tokens
/// or credentials, and is omitted whenever logged out.
pub(super) fn account_snapshot(state: &client::State) -> Option<Value> {
    if state.steam_id == 0 || !matches!(state.phase, client::state::Phase::LoggedIn) {
        return None;
    }
    let account_name = safe_account_name(&state.account)
        .or_else(|| safe_account_name(&state.persona_name))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("steam_{}", state.steam_id));
    Some(json!({
        "accountName": account_name,
        "steamId": state.steam_id.to_string(),
    }))
}

fn valid_steam_id_str(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 20
        && raw.as_bytes()[0].is_ascii_digit()
        && raw.as_bytes()[0] != b'0'
        && raw.bytes().all(|b| b.is_ascii_digit())
}

/// Build a sanitized, read-only Decky `loginStore` payload from an allowlisted
/// account object. Returns `None` when logged out or invalid.
pub(super) fn login_store_from_account(account: Option<&Value>) -> Option<Value> {
    let obj = account?.as_object()?;
    let account_name = safe_account_name(obj.get("accountName")?.as_str()?)?;
    let steam_id = obj
        .get("steamId")
        .and_then(Value::as_str)
        .filter(|s| valid_steam_id_str(s))?;
    Some(json!({
        "m_strAccountName": account_name,
        "accountName": account_name,
        "strAccountName": account_name,
        "m_steamid": steam_id,
    }))
}

/// Project the standardized Decky `MainRunningApp` object from a sanitized
/// snapshot. Returns `None` when idle, ambiguous, logged out, or invalid.
/// Public launch classification, never a command line, executable path,
/// account identifier, or a capability to change settings.
pub(super) fn launcher_class(row:&Value)->Option<&'static str>{
    if row.get("hidden")==Some(&Value::Bool(true)) || row.get("private")==Some(&Value::Bool(true)){return None;}
    match row.get("app_type").and_then(Value::as_u64).and_then(|n|u32::try_from(n).ok()){
        Some(SHORTCUT)=>Some("non_steam_shortcut"),
        Some(GAME|DEMO)=>Some(if row.get("global_compat_tools").and_then(Value::as_bool)==Some(true)
            || row.get("compat_tool").and_then(Value::as_str).is_some_and(|s|!s.trim().is_empty()) {"steam_proton"}else{"steam"}),
        _=>None,
    }
}

fn identity_row(row:&Value,expected:u32)->Option<Value>{
    if expected==0 || row.get("appid").and_then(Value::as_u64)!=Some(u64::from(expected)){return None;}
    let name=title(row.get("display_name")?.as_str()?)?;
    Some(json!({"appid":expected,"display_name":name,"launcher":launcher_class(row)?}))
}

/// Running and explicitly viewed are independent. An ambiguous runtime
/// has no effective target; an old app's launch options never fill a gap.
pub(super) fn game_identity_snapshot(snapshot:&Value)->Value{
    let mut out=json!({"readOnly":true,"running":null,"selected":null,"target":null,"source":"none"});
    if snapshot.get("readOnly")!=Some(&Value::Bool(true)){return out;}
    let active=snapshot.pointer("/runtime/running").and_then(Value::as_bool);
    if active==Some(true) && let Some(game)=snapshot.get("game")
        && let Some(id)=game.get("appid").and_then(Value::as_u64).and_then(|n|u32::try_from(n).ok())
        && let Some(row)=identity_row(game,id){out["running"]=row;}
    if let Some(id)=snapshot.get("viewedAppId").and_then(Value::as_u64).and_then(|n|u32::try_from(n).ok()).filter(|n|*n>0){
        // Use only the selected ID's catalog row. If the complete catalog was
        // withheld, do not substitute a previous or currently running title.
        if let Some(rows)=snapshot.get("apps").and_then(Value::as_array){
            if let Ok(at)=rows.binary_search_by_key(&Some(u64::from(id)),|v|v.get("appid").and_then(Value::as_u64)){
                let same=|r:Option<&Value>|r.and_then(|v|v.get("appid")).and_then(Value::as_u64)==Some(u64::from(id));
                if !same(at.checked_sub(1).and_then(|i|rows.get(i))) && !same(rows.get(at+1))
                    && let Some(row)=identity_row(&rows[at],id){out["selected"]=row;}
            }
        }
    }
    let source=match active{Some(true) if !out["running"].is_null()=>Some("running"),
        Some(false) if !out["selected"].is_null()=>Some("selected"),_=>None};
    if let Some(source)=source {out["target"]=out[source].clone();out["source"]=json!(source);}
    out
}

pub(super) fn main_running_app_from_snapshot(snapshot: &Value) -> Option<Value> {
    let ctx = RunningGameContext::from_snapshot(snapshot)?;
    let game = snapshot.get("game")?.as_object()?;
    if game.get("hidden")==Some(&Value::Bool(true)) || game.get("private")==Some(&Value::Bool(true)){return None;}
    let mut out = json!({
        "appid": ctx.app_id,
        "display_name": ctx.display_name,
        "displayName": ctx.display_name,
    });
    // Unknown app types are not projected; expose a public class, never a command or path.
    if matches!(game.get("app_type").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()),
                Some(GAME | DEMO | SHORTCUT)) {
        out["launcher"] = json!(match ctx.kind {
            RunningGameKind::NonSteamShortcut => "non_steam_shortcut",
            RunningGameKind::SteamProton => "steam_proton",
            RunningGameKind::SteamNative => "steam",
        });
    }
    if let Some(app_type) = game.get("app_type").and_then(Value::as_u64) {
        out["app_type"] = json!(app_type);
    }
    Some(out)
}

/// Attach standardized Decky runtime context fields (`locale`,
/// `MainRunningApp`, `RunningApps`, and sanitized `loginStore` when logged in)
/// to a host snapshot for any third-party Decky plugin.
pub(super) fn publish_standard_context(data: &mut Value) {
    let language = data
        .get("language")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| i18n::language().steam_name());
    let locale = locale_for_language(language);
    let identity=game_identity_snapshot(data);
    let main_app = main_running_app_from_snapshot(data);
    let lifetime = main_app.as_ref()
        .and_then(|app| app.get("appid")?.as_u64())
        .and_then(|id| u32::try_from(id).ok())
        .map(|id| app_lifetime_event(id, true))
        .unwrap_or(Value::Null);
    let running_apps = match &main_app {
        Some(app) => json!([app]),
        None => json!([]),
    };
    let login_store = if data.get("readOnly") == Some(&Value::Bool(true)) {
        login_store_from_account(data.get("account"))
    } else {
        None
    };
    if let Some(obj) = data.as_object_mut() {
        obj.insert("locale".to_owned(), json!(locale));
        obj.insert("pluginGameContext".to_owned(), identity);
        obj.insert("MainRunningApp".to_owned(), main_app.unwrap_or(Value::Null));
        obj.insert("RunningApps".to_owned(), running_apps);
        obj.insert("appLifetime".to_owned(), lifetime);
        if let Some(store) = login_store {
            obj.insert("loginStore".to_owned(), store);
        } else {
            obj.remove("loginStore");
        }
    }
}

const TELEMETRY_SYSFS_CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct CachedSysfsTelemetry {
    captured_at: Instant,
    battery: Value,
    brightness: Option<f32>,
}

#[derive(Default, Debug)]
struct SysfsTelemetryCache {
    last_spawn: Option<Instant>,
    in_flight: bool,
    value: Option<CachedSysfsTelemetry>,
}

fn default_battery_state() -> Value {
    json!({
        "bHasBattery": false,
        "bShutdownRequested": false,
    })
}

impl SysfsTelemetryCache {
    fn poll_refresh(&mut self, now: Instant, ttl: Duration) -> ((Value, Option<f32>), bool) {
        let current = self
            .value
            .as_ref()
            .map_or_else(|| (default_battery_state(), None), |c| (c.battery.clone(), c.brightness));
        let spawn_due = self
            .last_spawn
            .is_none_or(|at| now.saturating_duration_since(at) >= ttl);
        let value_stale = self
            .value
            .as_ref()
            .is_none_or(|c| now.saturating_duration_since(c.captured_at) >= ttl);
        let should_spawn = !self.in_flight && spawn_due && value_stale;
        if should_spawn {
            self.in_flight = true;
            self.last_spawn = Some(now);
        }
        (current, should_spawn)
    }

    fn store(&mut self, now: Instant, battery: Value, brightness: Option<f32>) {
        self.in_flight = false;
        self.value = Some(CachedSysfsTelemetry {
            captured_at: now,
            battery,
            brightness,
        });
    }
}

struct SysfsRefreshGuard {
    completed: bool,
}

impl SysfsRefreshGuard {
    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for SysfsRefreshGuard {
    fn drop(&mut self) {
        if !self.completed
            && let Ok(mut guard) = sysfs_telemetry_cache().lock()
        {
            guard.in_flight = false;
        }
    }
}

fn sysfs_telemetry_cache() -> &'static Mutex<SysfsTelemetryCache> {
    static CACHE: OnceLock<Mutex<SysfsTelemetryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(SysfsTelemetryCache::default()))
}

#[cfg(target_os = "linux")]
fn read_sysfs_battery_and_brightness() -> (Value, Option<f32>) {
    let mut battery = default_battery_state();
    if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let dir = entry.path();
            let kind = std::fs::read_to_string(dir.join("type")).unwrap_or_default();
            if !kind.trim().eq_ignore_ascii_case("battery") {
                continue;
            }
            let cap_raw = std::fs::read_to_string(dir.join("capacity")).unwrap_or_default();
            let status_raw = std::fs::read_to_string(dir.join("status")).unwrap_or_default();
            if let Some((pct, charging)) =
                crate::bigpicture::system::parse_battery_reading(&cap_raw, &status_raw)
            {
                let status_lower = status_raw.trim().to_ascii_lowercase();
                let ac_state = if charging {
                    2
                } else if status_lower == "full" {
                    3
                } else {
                    1
                };
                battery = json!({
                    "bHasBattery": true,
                    "flLevel": (f32::from(pct) / 100.0).clamp(0.0, 1.0),
                    "percent": pct,
                    "eACState": ac_state,
                    "charging": charging,
                    "bShutdownRequested": false,
                });
                break;
            }
        }
    }
    let mut brightness = None;
    if let Ok(entries) = std::fs::read_dir("/sys/class/backlight") {
        for entry in entries.flatten() {
            let dir = entry.path();
            let cur = std::fs::read_to_string(dir.join("brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok());
            let max = std::fs::read_to_string(dir.join("max_brightness"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .filter(|&m| m > 0);
            if let (Some(cur), Some(max)) = (cur, max) {
                let pct = crate::bigpicture::system::scale_brightness_percent(cur, max);
                brightness = Some((f32::from(pct) / 100.0).clamp(0.0, 1.0));
                break;
            }
        }
    }
    (battery, brightness)
}

#[cfg(not(target_os = "linux"))]
fn read_sysfs_battery_and_brightness() -> (Value, Option<f32>) {
    (default_battery_state(), None)
}

fn cached_sysfs_telemetry_async(rt: &tokio::runtime::Handle) -> (Value, Option<f32>) {
    let now = Instant::now();
    let Ok(mut guard) = sysfs_telemetry_cache().try_lock() else {
        return (default_battery_state(), None);
    };
    let (snapshot, should_spawn) = guard.poll_refresh(now, TELEMETRY_SYSFS_CACHE_TTL);
    drop(guard);
    if should_spawn {
        let mut reset_guard = SysfsRefreshGuard { completed: false };
        drop(rt.spawn_blocking(move || {
            let (battery, brightness) = read_sysfs_battery_and_brightness();
            if let Ok(mut cache) = sysfs_telemetry_cache().lock() {
                cache.store(Instant::now(), battery, brightness);
                reset_guard.complete();
            }
        }));
    }
    snapshot
}

pub(super) fn peek_cached_sysfs_telemetry() -> Option<(Value, Option<f32>)> {
    let guard = sysfs_telemetry_cache().try_lock().ok()?;
    guard
        .value
        .as_ref()
        .map(|cached| (cached.battery.clone(), cached.brightness))
}

/// Build the sanitized `context.plugins` list from passive cached plugin names
/// so `DeckyPluginLoader.plugins` and `hasPlugin(name)` return accurate loaded
/// plugins without extra filesystem or Loader probes.
pub(super) fn plugins_snapshot(names: &[String]) -> Value {
    let items: Vec<Value> = names
        .iter()
        .filter(|name| super::inventory::displayable(name))
        .take(super::inventory::MAX_PLUGINS)
        .map(|name| json!({ "name": name }))
        .collect();
    Value::Array(items)
}

pub(super) fn network_state_snapshot(link: &client::Link) -> Value {
    let connected = matches!(link, client::Link::Online);
    json!({
        "bHasInternetConnection": connected,
        "bHasNetworkConnection": connected,
        "bIsOnline": connected,
    })
}

pub(super) fn downloads_snapshot(state: &client::State) -> (Value, bool) {
    let mut items = Vec::with_capacity(state.downloads.len());
    let mut seen = BTreeSet::new();
    let mut push_item = |id: AppId, dl: &model::DownloadStatus| {
        if id == 0 || dl.app_id != id || !seen.insert(id) {
            return;
        }
        let active = !dl.paused
            && dl.error.is_none()
            && !matches!(dl.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed);
        items.push(json!({
            "appid": dl.app_id,
            "remote_client_id": dl.app_id,
            "downloaded": dl.downloaded,
            "total": dl.download_total,
            "speed": dl.speed,
            "paused": dl.paused,
            "active": active,
        }));
    };
    for &id in &state.download_queue {
        if let Some(dl) = state.downloads.get(&id) {
            push_item(id, dl);
        }
    }
    for (&id, dl) in &state.downloads {
        push_item(id, dl);
    }
    let paused = !items.is_empty() && items.iter().all(|row| row["paused"].as_bool() == Some(true));
    (Value::Array(items), paused)
}

pub(super) fn settings_snapshot(prefs: &crate::app::Prefs) -> Value {
    json!({
        "gamescope_game_resolution_global": "Default",
        "system_enable_low_power_downloads": prefs.gameplay_downloads,
        "system_allow_battery_low_power_downloads": prefs.gameplay_downloads,
        "language": i18n::language().steam_name(),
    })
}

// A requested frame cap, config default and last game override are not a measured
// display mode. Unknown/ambiguous rates must be absent, not zero or a guess.
fn insert_measured_refresh(out: &mut Value, mhz: Option<u32>) {
    if let Some(mhz) = mhz.filter(|&v| (1_000..=1_000_000).contains(&v)) {
        out["nRefreshRateHz"] = if mhz % 1000 == 0 {
            json!(mhz / 1000)
        } else {
            json!(f64::from(mhz) / 1000.0)
        };
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn measured_refresh(f: &Frame<'_>) -> Option<u32> {
    use crate::odin_sway::feedback::Request;
    // The existing read-only, bounded GET_OUTPUTS verifies the compositor peer.
    // Never block the UI, request a mode change, or report virtual/dual output.
    if client::store::preview_root().is_some() { return None; }
    let request = Request::detect(false)?;
    type Cache = (Option<Instant>, Option<(Instant, u32)>);
    static CACHE: Mutex<Cache> = Mutex::new((None, None));
    let now = Instant::now();
    let mut cache = CACHE.try_lock().ok()?;
    if cache.0.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(2)) {
        cache.0 = Some(now);
        drop(f.app._rt.spawn(async move {
            let rate = request.read_summary().await.and_then(|s| {
                if !s.virtual_active && s.internal_active != s.external_active { s.refresh_mhz } else { None }
            });
            if let Ok(mut state) = CACHE.lock() && state.0 == Some(now) {
                state.1 = rate.map(|mhz| (now, mhz));
            }
        }));
    }
    cache.1.filter(|(at, _)| now.saturating_duration_since(*at) < Duration::from_secs(4)).map(|(_, mhz)| mhz)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn measured_refresh(_: &Frame<'_>) -> Option<u32> { None }

pub(super) fn perf_state_snapshot(prefs: &crate::app::Prefs, refresh_mhz: Option<u32>, hud_level: Option<u8>) -> Value {
    let mut out = json!({
        "bFpsLimitEnabled": prefs.cap_fps,
        "bAllowTearing": false,
    });
    insert_measured_refresh(&mut out, refresh_mhz);
    perf_level_snapshot(Some(&out), hud_level)
}

// Keep the independent measured refresh, limit and tearing facts when the
// lightweight packet changes (or revokes) just the scoped HUD configuration.
pub(super) fn perf_level_snapshot(previous: Option<&Value>, hud_level: Option<u8>) -> Value {
    let mut out = previous.and_then(Value::as_object).cloned().unwrap_or_default();
    out.remove("nOverlayLevel");
    if let Some(level) = hud_level.filter(|level| *level <= 4) {
        out.insert("nOverlayLevel".to_owned(), json!(level));
    }
    Value::Object(out)
}

pub(super) fn audio_state_snapshot(prefs: &crate::app::Prefs, muted: Option<bool>) -> Value {
    let mut out = json!({ "bUiNavSounds": prefs.ui_nav_sounds });
    if let Some(muted) = muted { out["bMuted"] = json!(muted); }
    out
}

pub(super) fn display_state_snapshot(screen_val: &Value, brightness: Option<f32>, refresh_mhz: Option<u32>) -> Value {
    let mut out = json!({
        "uiScale": screen_val.get("uiScale").cloned().unwrap_or_else(|| json!(1.0)),
    });
    if let Some(w) = screen_val.get("width") {
        out["width"] = w.clone();
    }
    if let Some(h) = screen_val.get("height") {
        out["height"] = h.clone();
    }
    if let Some(fl) = brightness {
        out["flBrightness"] = json!(fl);
    }
    insert_measured_refresh(&mut out, refresh_mhz);
    out
}

pub(super) fn system_info_snapshot() -> Value {
    static INFO: OnceLock<Value> = OnceLock::new();
    INFO.get_or_init(|| {
        #[cfg(target_os = "linux")]
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "linux".to_owned());
        #[cfg(not(target_os = "linux"))]
        let kernel = std::env::consts::OS.to_owned();

        let cores = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        json!({
            "sOSName": std::env::consts::OS,
            "sArch": std::env::consts::ARCH,
            "sKernelVersion": kernel,
            "nNumCPUCores": cores,
            "bIsSteamDeck": crate::bigpicture::system::detect_steam_deck(),
            "sClient": "Aurora",
        })
    })
    .clone()
}

pub(super) fn app_lifetime_event(appid: AppId, running: bool) -> Value {
    json!({
        "unAppID": appid,
        "bRunning": running,
    })
}

pub(super) fn live_playback(f: &mut Frame<'_>) -> Playback {
    let steam_playing = f.app.state.playing.filter(|&id| id != 0);
    let shortcuts = screens::with_library(f.app, &mut Vec::new(), |lib, _| lib.running_shortcuts())
        .unwrap_or_default();
    match (steam_playing, shortcuts.as_slice()) {
        (Some(id), []) => Playback::Steam(id),
        (None, [only]) => Playback::Shortcut {
            serial: only.launch_id,
            profile: only.app_id,
        },
        (None, []) => Playback::Idle,
        _ => Playback::Multiple,
    }
}

fn attach_live_telemetry(data: &mut Value, f: &Frame<'_>, screen_val: &Value, live: super::LiveState) {
    let (battery, brightness) = cached_sysfs_telemetry_async(f.app._rt.handle());
    let refresh_mhz = measured_refresh(f);
    let (downloads, downloads_paused) = downloads_snapshot(&f.app.state);
    let plugins = plugins_snapshot(&super::cached_active_plugin_names());
    if let Some(obj) = data.as_object_mut() {
        obj.insert("plugins".to_owned(), plugins);
        obj.insert("batteryState".to_owned(), battery);
        obj.insert("networkState".to_owned(), network_state_snapshot(&f.app.state.link));
        obj.insert(
            "displayState".to_owned(),
            display_state_snapshot(screen_val, brightness, refresh_mhz),
        );
        obj.insert("audioState".to_owned(), audio_state_snapshot(&f.app.prefs, live.muted));
        obj.insert("perfState".to_owned(), perf_state_snapshot(&f.app.prefs, refresh_mhz, live.hud_level));
        obj.insert("systemInfo".to_owned(), system_info_snapshot());
        obj.insert("downloads".to_owned(), downloads);
        obj.insert("downloadsPaused".to_owned(), Value::Bool(downloads_paused));
        obj.insert("settings".to_owned(), settings_snapshot(&f.app.prefs));
    }
}

/// Build a lightweight live telemetry + running-game snapshot for incremental
/// `"update"` diffs inside `Host::drain_ui_actions`.
pub(super) fn live_telemetry_snapshot(f: &mut Frame<'_>, playback: Playback, live: super::LiveState) -> Value {
    let content = f.view.size();
    let scale = f.s;
    let mut data = screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        let scr = screen(content, scale, lib.monitor_pixels());
        let current = lookup_playback_app(lib, ctx.state, ctx.local, playback);
        let mut out = json!({
            "readOnly": true,
            "language": i18n::language().steam_name(),
            "game": current,
        });
        if current.is_some() || playback == Playback::Idle {
            out["runtime"] = json!({ "running": current.is_some() });
        }
        if scr.as_object().is_some_and(|m| !m.is_empty()) {
            out["screen"] = scr;
        }
        out
    })
    .unwrap_or_else(|| {
        json!({
            "readOnly": true,
            "language": i18n::language().steam_name(),
            "game": Value::Null,
            "runtime": { "running": false },
        })
    });
    let scr = data.get("screen").cloned().unwrap_or_else(|| json!({}));
    publish_standard_context(&mut data);
    attach_live_telemetry(&mut data, f, &scr, live);
    data
}

/// Compute the minimal `"update"` payload containing only changed live
/// telemetry or target-game fields between `prev` and `next`.
pub(super) fn telemetry_diff(prev: &Value, next: &Value) -> Option<serde_json::Map<String, Value>> {
    const KEYS: &[&str] = &[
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
    ];
    let mut diff = serde_json::Map::new();
    for &key in KEYS {
        let old_val = prev.get(key);
        let new_val = next.get(key);
        if old_val != new_val
            && let Some(val) = new_val
        {
            diff.insert(key.to_owned(), val.clone());
        }
    }
    // Patch consumers merge shallowly. Sending changed keys independently can
    // retain an old target on ambiguous/unknown playback when runtime is absent.
    let targets = ["game", "runtime", "MainRunningApp", "RunningApps"];
    let running_changed=targets.iter().any(|&k|prev.get(k)!=next.get(k));
    let explicit_selection=next.get("viewedAppId").is_some() && (prev.get("viewedAppId")!=next.get("viewedAppId")
        || game_identity_snapshot(prev)["selected"]!=game_identity_snapshot(next)["selected"]);
    if running_changed || explicit_selection {
        let identity=game_identity_snapshot(next);
        diff.insert("viewedAppId".into(),identity.pointer("/selected/appid").cloned().unwrap_or(Value::Null));
        diff.insert("pluginGameContext".into(),identity);
        let old_id = RunningGameContext::from_snapshot(prev).map(|g| g.app_id);
        let next_id = RunningGameContext::from_snapshot(next).map(|g| g.app_id);
        let main = main_running_app_from_snapshot(next);
        diff.insert("game".into(), if main.is_some() { next["game"].clone() } else { Value::Null });
        diff.insert("runtime".into(), next.get("runtime").cloned().unwrap_or(Value::Null));
        diff.insert("RunningApps".into(), main.as_ref().map_or_else(|| json!([]), |m| json!([m])));
        diff.insert("MainRunningApp".into(), main.unwrap_or(Value::Null));
        if old_id != next_id {
            let event = next_id.map(|id| app_lifetime_event(id, true))
                .or_else(|| old_id.map(|id| app_lifetime_event(id, false)));
            diff.insert("appLifetime".into(), event.unwrap_or(Value::Null));
        }
    }
    (!diff.is_empty()).then_some(diff)
}

pub(super) fn p08_local_surface() -> bool {
    super::dedicated_session() && super::loader::standard::HostSafetyPolicy::local_surface()
        && client::store::preview_root().is_none()
}

// Native suggestions must fit collection_preview's per-candidate member limit.
// Explicitly name a smaller scope rather than silently omitting or truncating it.
const P08_NATIVE_MEMBER_LIMIT: usize = 4096;

fn p08_catalog_rows(
    library: &Library,
    apps: &BTreeMap<AppId, model::OwnedApp>,
    local_games: &[model::InstalledGame],
) -> (BTreeMap<u32, String>, Vec<super::collection_preview::CandidateInput>) {
    let mut visible = BTreeMap::new();
    let mut tech: BTreeMap<(&str, &str), Vec<u32>> = BTreeMap::new();
    for (&id, app) in apps {
        if id == 0 || id != app.app_id || !matches!(app.kind.as_str(), "game" | "demo")
            || !library.visible_to_plugins(id)
        { continue; }
        let Some(name) = title(&app.name) else { continue };
        visible.insert(id, name.to_owned());
        let deck = match app.deck {
            3 => Some("Deck Verified"),
            2 => Some("Deck Playable"),
            _ => None,
        };
        if let Some(name) = deck { tech.entry(("Steam Deck", name)).or_default().push(id); }
        if windows_only(&app.launch) {
            tech.entry(("Compatibility", "Windows launch targets")).or_default().push(id);
        }
    }

    let mut installed = None;
    let inputs = tech.into_iter().map(|((category, name), mut appids)| {
        let name = if appids.len() > P08_NATIVE_MEMBER_LIMIT {
            let installed = installed.get_or_insert_with(|| {
                local_games.iter()
                    .filter(|game| install_state(game.state) == Some(true))
                    .map(|game| game.app_id)
                    .collect::<BTreeSet<_>>()
            });
            // This intersects actual installed IDs with the already qualified
            // current-owner catalog. A shared manifest never grants visibility.
            let local: Vec<_> = appids.iter().copied().filter(|id| installed.contains(id))
                .take(P08_NATIVE_MEMBER_LIMIT + 1).collect();
            if !local.is_empty() && local.len() <= P08_NATIVE_MEMBER_LIMIT {
                appids = local;
                format!("Installed {name}")
            } else {
                // BTreeMap order makes the explicitly partial set repeatable.
                appids.truncate(P08_NATIVE_MEMBER_LIMIT);
                format!("{name} (sample)")
            }
        } else {
            name.to_owned()
        };
        super::collection_preview::CandidateInput {
            name, category: Some(category.to_owned()), appids,
        }
    }).collect();
    (visible, inputs)
}

/// P08 uses only the signed-in owner's catalog, never shared manifests or
/// shortcuts as authority. An unavailable catalog is not an empty catalog.
pub(super) fn p08_catalog(
    f: &mut Frame<'_>,
    owner: u64,
) -> Option<(BTreeMap<u32, String>, Vec<super::collection_preview::CandidateInput>)> {
    if !p08_local_surface() || f.app.demo || owner == 0 || f.app.state.steam_id != owner
        || f.app.state.phase != client::state::Phase::LoggedIn
    {
        return None;
    }
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        if ctx.state.steam_id != owner || ctx.state.phase != client::state::Phase::LoggedIn {
            return None;
        }
        Some(p08_catalog_rows(lib, ctx.state.apps.as_ref()?, &ctx.local.games))
    }).flatten()
}

pub(super) fn snapshot(f: &mut Frame<'_>, playback: Playback, detail: Option<u32>, live: super::LiveState) -> Value {
    let content = f.view.size();
    let scale = f.s;
    let account = account_snapshot(&f.app.state);
    // with_library only provides mutable access. Pass immutable borrows on
    // and keep any extension action sink separate from the launcher's queue.
    let mut data = screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        let rows = visible_catalog(lib, ctx.state, ctx.local);
        build(
            rows.as_ref(),
            playback,
            detail,
            screen(content, scale, lib.monitor_pixels()),
            MAX_BYTES,
        )
    })
    .unwrap_or_else(|| build(None, playback, detail, screen(content, scale, None), MAX_BYTES));
    if let Some(account) = account {
        data["account"] = account;
    }
    let scr = data.get("screen").cloned().unwrap_or_else(|| json!({}));
    publish_standard_context(&mut data);
    attach_live_telemetry(&mut data, f, &scr, live);
    data
}

/// Strictly read-only lookup of sanitized Aurora-local launch options for
/// `app_id` (used by the P10.08/A5 cross-plugin conflict detector). Never
/// mutates library state or Steam VDF files.
pub(super) fn read_launch_options(f: &mut Frame<'_>, app_id: Option<AppId>) -> Option<String> {
    let id = app_id.filter(|&id| id != 0)?;
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        scoped_launch_options(lib, ctx.state, id).map(str::to_owned)
    })
    .flatten()
}

/// Read-only runtime classification of the currently running game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunningGameKind {
    SteamNative,
    SteamProton,
    NonSteamShortcut,
}

/// Sanitized read-only running-game summary derived strictly from the host's
/// allowlisted snapshot. Never carries account tokens, credentials, or paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RunningGameContext {
    pub app_id: AppId,
    pub display_name: String,
    pub kind: RunningGameKind,
}

impl RunningGameContext {
    pub(super) fn from_snapshot(snapshot: &Value) -> Option<Self> {
        if snapshot.get("readOnly") != Some(&Value::Bool(true)) {
            return None;
        }
        if snapshot.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let game = snapshot.get("game")?.as_object()?;
        let app_id = u32::try_from(game.get("appid")?.as_u64()?).ok().filter(|&id| id != 0)?;
        let display_name = title(game.get("display_name")?.as_str()?)?.to_owned();
        let app_type = game.get("app_type").and_then(Value::as_u64);
        let kind = if app_type == Some(u64::from(SHORTCUT)) {
            RunningGameKind::NonSteamShortcut
        } else {
            let has_compat_pin = game
                .get("compat_tool")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let windows_only_flag = game.get("global_compat_tools").and_then(Value::as_bool) == Some(true);
            if has_compat_pin || windows_only_flag {
                RunningGameKind::SteamProton
            } else {
                RunningGameKind::SteamNative
            }
        };
        Some(Self {
            app_id,
            display_name,
            kind,
        })
    }
}

/// Effective Decky plugin target scope: global/home state when idle,
/// per-app state while a single identified game is running, or ambiguous
/// when multiple/unidentified processes are active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum TargetState {
    Global,
    RunningApp(AppId),
    Ambiguous,
}

/// Epoch-bound in-game per-app override scope (e.g. Armada Control, LSFG,
/// Vela per-game profiles). Valid ONLY while the same running game stays
/// active in the same epoch; immediately invalidated on game exit, game
/// switch, account switch, or plugin close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) struct PerAppOverrideScope {
    pub app_id: AppId,
    pub epoch: u64,
}

/// Outcome of restoring global/home target state when a running game exits
/// (`running_app: Some(id) -> None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) struct GameExitRestore {
    pub previous_app_id: Option<AppId>,
    pub restored_epoch: u64,
    pub target: TargetState,
    pub invalidated_override: Option<PerAppOverrideScope>,
}

/// Verify that a serialized Decky context snapshot represents clean
/// global/home state with no active running game.
#[cfg(test)]
pub(super) fn is_global_home_snapshot(snapshot: &Value) -> bool {
    snapshot.get("readOnly") == Some(&Value::Bool(true))
        && snapshot.get("game").is_some_and(Value::is_null)
        && snapshot.get("MainRunningApp").is_none_or(Value::is_null)
        && snapshot
            .get("RunningApps")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        && snapshot
            .get("runtime")
            .and_then(|r| r.get("running"))
            .and_then(Value::as_bool)
            == Some(false)
        && RunningGameContext::from_snapshot(snapshot).is_none()
}

/// Immediately restore a clean global/home Decky context snapshot when a
/// running game exits (`running_app: Some(id) -> None`), clearing `game`,
/// `viewedAppId`, `MainRunningApp`, `RunningApps`, and any non-allowlisted
/// stale per-app override keys while preserving safe global fields
/// (`readOnly`, `language`, `locale`, `screen`, `apps`, `account`,
/// `loginStore`).
#[cfg(test)]
pub(super) fn restore_global_snapshot(previous: &Value) -> Value {
    let language = previous
        .get("language")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| i18n::language().steam_name());
    let mut data = json!({
        "readOnly": true,
        "language": language,
        "game": Value::Null,
        "viewedAppId": Value::Null,
        "runtime": {"running": false},
    });
    if previous.get("readOnly") == Some(&Value::Bool(true)) {
        if let Some(screen) = previous.get("screen").filter(|v| v.as_object().is_some_and(|m| !m.is_empty())) {
            data["screen"] = screen.clone();
        }
        if let Some(apps) = previous.get("apps").filter(|v| v.is_array()) {
            data["apps"] = apps.clone();
        }
        if let Some(account) = previous.get("account").filter(|v| v.is_object()) {
            data["account"] = account.clone();
        }
    }
    publish_standard_context(&mut data);
    data
}

/// Canonical identity for the active D03 game-switch boundary: running
/// playback target, selected detail-page game, and signed-in account state.
/// Any change invalidates active subscriptions and in-flight RPC generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) struct GameScope {
    pub playback: Playback,
    pub detail: Option<AppId>,
    pub steam_id: SteamId,
    pub logged_in: bool,
}

#[cfg(test)]
impl GameScope {
    pub(super) fn from_state(playback: Playback, detail: Option<AppId>, state: &client::State) -> Self {
        let logged_in = state.steam_id != 0 && matches!(state.phase, client::state::Phase::LoggedIn);
        Self {
            playback,
            detail: detail.filter(|&id| id != 0),
            steam_id: if logged_in { state.steam_id } else { 0 },
            logged_in,
        }
    }

    pub(super) fn running_app_id(&self) -> Option<AppId> {
        match self.playback {
            Playback::Steam(id) if id != 0 => Some(id),
            Playback::Shortcut { profile: Some(id), .. } if id != 0 => Some(id),
            _ => None,
        }
    }

    pub(super) fn target_state(&self) -> TargetState {
        match self.playback {
            Playback::Steam(id) if id != 0 => TargetState::RunningApp(id),
            Playback::Shortcut { profile: Some(id), .. } if id != 0 => TargetState::RunningApp(id),
            Playback::Idle => TargetState::Global,
            Playback::Steam(_) | Playback::Shortcut { .. } | Playback::Multiple => TargetState::Ambiguous,
        }
    }

    pub(super) fn exited_running_app(&self, next: &Self) -> Option<AppId> {
        if next.running_app_id().is_none() {
            self.running_app_id()
        } else {
            None
        }
    }

    pub(super) fn exited_to_global(&self, next: &Self) -> bool {
        self.playback != Playback::Idle && next.playback == Playback::Idle
    }

    pub(super) fn account_changed(&self, other: &Self) -> bool {
        self.logged_in != other.logged_in || self.steam_id != other.steam_id
    }

    pub(super) fn running_game_changed(&self, other: &Self) -> bool {
        self.playback != other.playback
    }

    /// Verify that a serialized snapshot belongs to this game-switch boundary
    /// and never leaks metadata from another running game, detail page, or
    /// signed-in account.
    pub(super) fn matches_snapshot(&self, snapshot: &Value) -> bool {
        if snapshot.get("readOnly") != Some(&Value::Bool(true)) {
            return false;
        }
        let expected_running = match self.playback {
            Playback::Steam(id) => Some(Some((id, false))),
            Playback::Shortcut { profile: Some(id), .. } => Some(Some((id, true))),
            Playback::Idle => Some(None),
            Playback::Shortcut { profile: None, .. } | Playback::Multiple => None,
        };
        let snap_game_obj = snapshot.get("game").and_then(Value::as_object);
        let snap_game = snap_game_obj.and_then(|g| g.get("appid")).and_then(Value::as_u64);
        let snap_app_type = snap_game_obj.and_then(|g| g.get("app_type")).and_then(Value::as_u64);
        let snap_viewed = snapshot.get("viewedAppId").and_then(Value::as_u64);
        let snap_running = snapshot.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool);

        if !self.logged_in {
            return snap_game.is_none()
                && snap_viewed.is_none()
                && snapshot.get("apps").is_none()
                && snapshot.get("account").is_none()
                && snapshot.get("loginStore").is_none_or(Value::is_null)
                && snapshot.get("MainRunningApp").is_none_or(Value::is_null)
                && snapshot
                    .get("RunningApps")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty);
        }
        if let Some(main_app) = snapshot.get("MainRunningApp") {
            match main_app {
                Value::Null => {
                    if snap_game.is_some() {
                        return false;
                    }
                }
                Value::Object(obj) => {
                    if obj.get("appid").and_then(Value::as_u64) != snap_game {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        if let Some(running_apps) = snapshot.get("RunningApps") {
            let Some(arr) = running_apps.as_array() else {
                return false;
            };
            match snap_game {
                Some(g) => {
                    if arr.len() != 1 || arr[0].get("appid").and_then(Value::as_u64) != Some(g) {
                        return false;
                    }
                }
                None => {
                    if !arr.is_empty() {
                        return false;
                    }
                }
            }
        }
        if let Some(game) = snap_game_obj
            && game.get("display_name").and_then(Value::as_str).and_then(title).is_none()
        {
            return false;
        }
        if let Some(viewed) = snap_viewed
            && self.detail.map(u64::from) != Some(viewed)
        {
            return false;
        }
        match expected_running {
            Some(Some((id, expect_shortcut))) => match snap_game {
                Some(g) => {
                    let type_ok = if expect_shortcut {
                        snap_app_type == Some(u64::from(SHORTCUT))
                    } else {
                        snap_app_type != Some(u64::from(SHORTCUT))
                    };
                    g == u64::from(id) && snap_running == Some(true) && type_ok
                }
                None => snap_running.is_none(),
            },
            Some(None) => snap_game.is_none() && snap_running == Some(false),
            None => snap_game.is_none() && snap_running.is_none(),
        }
    }
}

/// Epoch-bound handle for a plugin subscription tied to a single `GameScope`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) struct SubscriptionToken {
    pub id: u64,
    pub epoch: u64,
}

/// Enforces D03 game-switch isolation: any transition in running game,
/// selected detail-page game, signed-in account, or plugin close immediately
/// advances the epoch and drops all active subscriptions and pending one-shot
/// approvals so slow replies from game A can never write or display against
/// game B.
#[derive(Debug)]
#[cfg(test)]
pub(super) struct ContextTracker {
    epoch: u64,
    scope: Option<GameScope>,
    subscriptions: BTreeSet<u64>,
    pending_approvals: BTreeSet<u64>,
    per_app_override: Option<PerAppOverrideScope>,
    next_sub: u64,
}

#[cfg(test)]
impl ContextTracker {
    pub(super) fn new() -> Self {
        Self {
            epoch: 1,
            scope: None,
            subscriptions: BTreeSet::new(),
            pending_approvals: BTreeSet::new(),
            per_app_override: None,
            next_sub: 0,
        }
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn scope(&self) -> Option<GameScope> {
        self.scope
    }

    pub(super) fn target_state(&self) -> TargetState {
        self.scope.map_or(TargetState::Global, |s| s.target_state())
    }

    pub(super) fn active_subscriptions(&self) -> usize {
        self.subscriptions.len()
    }

    pub(super) fn pending_approvals(&self) -> usize {
        self.pending_approvals.len()
    }

    pub(super) fn active_per_app_override(&self) -> Option<PerAppOverrideScope> {
        self.per_app_override.filter(|o| self.is_per_app_override_valid(*o))
    }

    /// Bind an in-game per-app override scope (e.g. Armada Control / LSFG /
    /// Vela per-game profile) strictly to the currently running game and
    /// active epoch. Fails closed when idle, logged out, or targeting any
    /// app other than the currently running game.
    pub(super) fn bind_per_app_override(&mut self, app_id: AppId) -> Option<PerAppOverrideScope> {
        let scope = self.scope?;
        if !scope.logged_in || app_id == 0 || scope.running_app_id() != Some(app_id) {
            return None;
        }
        let ov = PerAppOverrideScope {
            app_id,
            epoch: self.epoch,
        };
        self.per_app_override = Some(ov);
        Some(ov)
    }

    pub(super) fn is_per_app_override_valid(&self, override_scope: PerAppOverrideScope) -> bool {
        self.is_current(override_scope.epoch)
            && self.per_app_override == Some(override_scope)
            && self
                .scope
                .is_some_and(|s| s.logged_in && s.running_app_id() == Some(override_scope.app_id))
    }

    /// Bind or transition the active game scope. Returns `true` when the scope
    /// changed and all prior subscriptions, pending one-shot approvals,
    /// in-game per-app override scopes, and in-flight RPC epochs were dropped.
    pub(super) fn sync(&mut self, next: GameScope) -> bool {
        if self.scope == Some(next) {
            return false;
        }
        self.epoch = self.epoch.saturating_add(1);
        self.subscriptions.clear();
        self.pending_approvals.clear();
        self.per_app_override = None;
        self.scope = Some(next);
        true
    }

    /// Transition immediately to global/home target state when the running
    /// game exits (`running_app: Some(id) -> None`), invalidating any stale
    /// in-game per-app override scope, subscriptions, and pending approvals.
    pub(super) fn on_game_exit(&mut self, state: &client::State) -> GameExitRestore {
        let previous_app_id = self.scope.and_then(|s| s.running_app_id());
        let invalidated_override = self.per_app_override;
        let global_scope = GameScope::from_state(Playback::Idle, None, state);
        self.sync(global_scope);
        self.per_app_override = None;
        GameExitRestore {
            previous_app_id,
            restored_epoch: self.epoch,
            target: self.target_state(),
            invalidated_override,
        }
    }

    /// Close the plugin view, immediately dropping all subscriptions, pending
    /// one-shot approvals, in-game per-app override scopes, and invalidating
    /// every pending RPC epoch.
    pub(super) fn close(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
        self.subscriptions.clear();
        self.pending_approvals.clear();
        self.per_app_override = None;
        self.scope = None;
    }

    pub(super) fn subscribe(&mut self) -> Option<SubscriptionToken> {
        self.scope?;
        self.next_sub = self.next_sub.saturating_add(1);
        let id = self.next_sub;
        self.subscriptions.insert(id);
        Some(SubscriptionToken { id, epoch: self.epoch })
    }

    pub(super) fn unsubscribe(&mut self, token: SubscriptionToken) -> bool {
        token.epoch == self.epoch && self.subscriptions.remove(&token.id)
    }

    /// Register a pending one-shot approval bound to the current game/account
    /// epoch. Any game switch, account switch, or plugin close drops it.
    pub(super) fn register_pending_approval(&mut self, request_id: u64) -> Option<u64> {
        self.scope?;
        if request_id == 0 || !self.pending_approvals.insert(request_id) {
            return None;
        }
        Some(self.epoch)
    }

    /// Consume a pending one-shot approval strictly once, only if the game
    /// and account epoch have not changed since it was created.
    pub(super) fn consume_pending_approval(&mut self, request_id: u64, issued_epoch: u64) -> bool {
        self.is_current(issued_epoch) && self.pending_approvals.remove(&request_id)
    }

    pub(super) fn is_current(&self, epoch: u64) -> bool {
        self.scope.is_some() && epoch == self.epoch
    }

    pub(super) fn is_subscription_active(&self, token: SubscriptionToken) -> bool {
        self.is_current(token.epoch) && self.subscriptions.contains(&token.id)
    }

    /// Accept an asynchronous RPC reply only when its issued epoch still
    /// matches the currently active game scope.
    pub(super) fn accept_reply<T>(&self, issued_epoch: u64, value: T) -> Option<T> {
        self.is_current(issued_epoch).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;
    use model::{InstalledGame, OwnedApp};

    fn owned(id: u32, kind: &str, name: &str) -> (AppId, OwnedApp) {
        (
            id,
            OwnedApp {
                app_id: id,
                kind: kind.into(),
                name: name.into(),
                install_dir: "/do/not/export".into(),
                icon: Some("private-icon".into()),
                launch: vec![model::LaunchOption {
                    arguments: "--auth=not-public".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
    }

    fn installed(app_id: u32, name: &str, state: InstallState) -> InstalledGame {
        InstalledGame {
            app_id,
            name: name.into(),
            state,
            install_dir: "/private/install".into(),
            library: "/private/library".into(),
            last_updated: None,
            last_update_bytes: None,
            size_on_disk: 12345,
            last_played: Some(11111111),
            playtime_minutes: Some(654321),
        }
    }

    fn sample() -> Catalog<'static> {
        let app = App {
            appid: 10,
            display_name: "Game",
            app_type: Some(GAME),
            installed: Some(true),
            launch_options: None,
            global_compat_tools: None,
            minutes_playtime_forever: None,
            rt_last_time_played: None,
            size_on_disk: None,
            steam_deck_compat_category: None,
        };
        let shortcut = App {
            appid: 0x9000_0123,
            display_name: "自选游戏",
            app_type: Some(SHORTCUT),
            installed: None,
            launch_options: None,
            global_compat_tools: None,
            minutes_playtime_forever: None,
            rt_last_time_played: None,
            size_on_disk: None,
            steam_deck_compat_category: None,
        };
        BTreeMap::from([(app.appid, app), (shortcut.appid, shortcut)])
    }

    fn fixture_account(steam_id: SteamId, most_recent: bool) -> model::LocalAccount {
        model::LocalAccount {
            steam_id,
            account_name: "fixture".into(),
            persona_name: "Fixture".into(),
            most_recent,
            last_login: None,
        }
    }

    // Bind the synthetic library through its actual login event; initialize an
    // empty scoped book via real comparison semantics, never the legacy args.
    fn fixture_bound_launch_options_library(state: &client::State, local: &local::LocalState, app: AppId) -> Library {
        use extensions::Extension as _;
        let mut library = Library::default();
        let (sink, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(sink);
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut context = extensions::Ctx::new(state, local, &theme, 1.0, &client, &mut registry, &mut actions);
        library.on_event(&client::Event::LoggedIn {
            steam_id: state.steam_id, account: state.account.clone(),
        }, &mut context);
        assert!(library.fixture_set_launch_options(state.steam_id, app, ""));
        library
    }

    #[test]
    fn catalog_merges_cached_manifests_and_keeps_only_public_game_fields() {
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.account = "private-login".into();
        state.persona_name = "private-persona".into();
        state.apps = Some(BTreeMap::from([
            owned(10, "game", "本体"),
            owned(20, "demo", "A demo"),
            owned(30, "dlc", "Expansion"),
            owned(50, "tool", "Runtime"),
            owned(0, "game", "Invalid"),
            owned(60, "game", "Not installed"),
            owned(70, "game", ""),
            owned(90, "game", "https://example.invalid/token"),
        ]));
        state.app_names.insert(99, "Unrelated public profile".into());
        let mut local = local::LocalState::default();
        local.accounts.push(fixture_account(state.steam_id, true));
        local.libraries.push("/private/library".into());
        local.steam_launch_options.insert(10, "--key=not-public".into());
        local.games = vec![
            installed(10, "Local title", InstallState::Installed),
            installed(10, "Old copy", InstallState::Downloading),
            installed(30, "Local DLC", InstallState::Installed),
            installed(40, "Only local", InstallState::Unknown),
            installed(50, "Local tool", InstallState::Installed),
            installed(70, "Fallback", InstallState::UpdateRequired),
        ];
        let lib = fixture_bound_launch_options_library(&state, &local, 10);
        let rows = visible_catalog(&lib, &state, &local).unwrap();
        let data = build(Some(&rows), Playback::Steam(10), Some(40), json!({}), MAX_BYTES);
        assert_eq!(
            data,
            json!({
                "readOnly":true,"language":i18n::language().steam_name(),"runtime":{"running":true},
                "viewedAppId":40,"game":{"appid":10,"display_name":"本体","app_type":GAME,"launch_options":"","installed":true,"minutes_playtime_forever":654321,"rt_last_time_played":11111111,"size_on_disk":12345},
                "apps":[
                    {"appid":10,"display_name":"本体","app_type":GAME,"launch_options":"","installed":true,"minutes_playtime_forever":654321,"rt_last_time_played":11111111,"size_on_disk":12345},
                    {"appid":20,"display_name":"A demo","app_type":DEMO,"launch_options":"","installed":false},
                    {"appid":40,"display_name":"Only local","app_type":GAME,"launch_options":"","minutes_playtime_forever":654321,"rt_last_time_played":11111111,"size_on_disk":12345},
                    {"appid":60,"display_name":"Not installed","app_type":GAME,"launch_options":"","installed":false},
                    {"appid":70,"display_name":"Fallback","app_type":GAME,"launch_options":"","installed":true,"minutes_playtime_forever":654321,"rt_last_time_played":11111111,"size_on_disk":12345},
                ]
            })
        );
    }

    #[test]
    fn catalog_omits_play_history_for_missing_or_different_local_owner() {
        let mut state = client::State::default();
        state.steam_id = 1;
        state.account = "fixture".into();
        state.phase = client::state::Phase::LoggedIn;
        state.apps = Some(BTreeMap::from([owned(10, "game", "Owned")]));
        let mut local = local::LocalState::default();
        local.games = vec![
            installed(10, "Owned", InstallState::Installed),
            installed(20, "Local only", InstallState::Installed),
        ];
        let lib = Library::default();
        for accounts in [
            vec![],
            vec![fixture_account(2, false)],
            vec![fixture_account(1, false), fixture_account(2, true)],
        ] {
            local.accounts = accounts;
            let rows = visible_catalog(&lib, &state, &local).unwrap();
            for id in [10, 20] {
                let data = build(Some(&rows), Playback::Steam(id), Some(id), json!({}), MAX_BYTES);
                let apps = data["apps"].as_array().unwrap();
                assert_eq!(apps.len(), 2);
                assert_eq!(data["game"]["appid"], id);
                for row in apps.iter().chain(std::iter::once(&data["game"])) {
                    assert_eq!(row["installed"], true);
                    assert_eq!(row["size_on_disk"], 12345);
                    assert!(row.get("minutes_playtime_forever").is_none());
                    assert!(row.get("rt_last_time_played").is_none());
                }
            }
        }
    }

    #[test]
    fn running_shortcut_and_detail_are_independent_and_never_include_serial_or_a_fake_install() {
        let rows = sample();
        let playback = Playback::Shortcut {
            serial: 81818181,
            profile: Some(0x9000_0123),
        };
        let data = build(Some(&rows), playback, Some(10), json!({}), MAX_BYTES);
        assert_eq!(
            data["game"],
            json!({"appid":0x9000_0123u32,"display_name":"自选游戏","app_type":SHORTCUT})
        );
        assert_eq!(data["viewedAppId"], 10);
        assert_eq!(data["apps"][1], data["game"]);
        assert!(!data.to_string().contains("81818181"));
        let idle = build(Some(&rows), Playback::Idle, Some(10), json!({}), MAX_BYTES);
        assert!(idle["game"].is_null());
        assert_eq!(idle["viewedAppId"], 10);
        assert_eq!(idle["runtime"]["running"], false);
    }

    #[test]
    fn hidden_unknown_conflicting_or_ambiguous_playback_cannot_create_metadata() {
        let rows = sample();
        for playback in [
            Playback::Steam(33),
            Playback::Steam(0x9000_0123),
            Playback::Shortcut {
                serial: 3,
                profile: Some(10),
            },
            Playback::Shortcut {
                serial: 4,
                profile: None,
            },
            Playback::Multiple,
        ] {
            let data = build(Some(&rows), playback, Some(33), json!({}), MAX_BYTES);
            assert!(data["game"].is_null() && data["viewedAppId"].is_null());
            assert!(data.get("runtime").is_none());
        }
        let no_access = build(None, Playback::Steam(10), Some(10), json!({}), MAX_BYTES);
        assert!(no_access.get("apps").is_none() && no_access["game"].is_null() && no_access["viewedAppId"].is_null());
        assert_eq!(no_access["readOnly"], true);
    }

    #[test]
    fn unscanned_drives_are_not_reported_as_uninstalled_and_no_name_is_derived_from_a_path() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 1, account: "fixture".into() });
        state.apps = Some(BTreeMap::from([
            owned(7, "game", "Known"),
            owned(8, "", "Unknown type"),
            owned(9, "game", " "),
        ]));
        let local = local::LocalState::default();
        let lib = fixture_bound_launch_options_library(&state, &local, 8);
        let rows = catalog(&lib, &state, &local);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            json!(rows[&8]),
            json!({"appid":8,"display_name":"Unknown type","launch_options":""})
        );
        assert_eq!(rows[&7].installed, None);
        assert!(rows.get(&9).is_none());
    }

    #[test]
    fn cold_start_logged_out_and_loaded_empty_libraries_are_distinct() {
        let mut state = client::State::default();
        let mut local = local::LocalState::default();
        let lib = Library::default();
        state.steam_id = 123;
        state.phase = client::state::Phase::LoggedIn;
        assert!(visible_catalog(&lib, &state, &local).is_none());
        state.apps = Some(BTreeMap::new());
        assert!(visible_catalog(&lib, &state, &local).unwrap().is_empty());
        state.apps = None;
        local.libraries.push("/local".into());
        assert!(visible_catalog(&lib, &state, &local).unwrap().is_empty());
        local.games.push(installed(10, "Cached", InstallState::Installed));
        assert_eq!(visible_catalog(&lib, &state, &local).unwrap().len(), 1);
        state.phase = client::state::Phase::LoggedOut;
        assert!(visible_catalog(&lib, &state, &local).is_none());
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 0;
        assert!(visible_catalog(&lib, &state, &local).is_none());
    }

    #[test]
    fn unsafe_titles_do_not_escape_as_display_names() {
        for raw in [
            "",
            "  ",
            "../bin/app",
            "C:\\apps\\game",
            "file:///tmp/x",
            "https://site.invalid",
            "WWW.site.invalid",
            "steam://open",
            "example@site.invalid",
            "Game --secret value",
            "Game -token private",
            "SteamID:123456789",
            "auth=secret",
            "%command%",
            "Nickname 76561198000000000",
            "<script>",
            "Name\nsecret",
            "Name\u{202e}secret",
            "tok\u{200b}en: hidden",
            "Name\u{2028}password private",
        ] {
            assert_eq!(title(raw), None, "{raw:?}");
        }
        assert_eq!(title(&"中".repeat(180)), None);
        assert_eq!(title("   游戏 2077: Deluxe™  "), Some("游戏 2077: Deluxe™"));
    }

    #[test]
    fn app_specific_tool_lists_require_known_windows_only_launch_metadata() {
        let option = |exe: &str, os: &str| model::LaunchOption {
            executable: exe.into(),
            os_list: os.into(),
            ..Default::default()
        };
        assert!(windows_only(&[option("Test.EXE", ""), option("Test", "windows")]));
        assert!(!windows_only(&[]));
        assert!(!windows_only(&[option("", "windows")]));
        assert!(!windows_only(&[option("Test", "")]));
        assert!(!windows_only(&[option("Test", "linux,windows")]));
        assert!(!windows_only(&[option("Test", "linux"), option("Test.exe", "windows")]));
    }

    fn p08_windows_catalog(count: u32) -> BTreeMap<AppId, OwnedApp> {
        (1..=count).map(|id| {
            let (id, mut app) = owned(id, "game", "Example");
            app.launch[0].executable = "example.exe".into();
            app.launch[0].os_list = "windows".into();
            app.deck = match id { 1..=60 => 3, 61..=100 => 2, _ => 0 };
            (id, app)
        }).collect()
    }

    #[test]
    fn p08_catalog_large_owner_has_two_real_categories_and_local_only_filter_plan() {
        use super::super::collection_preview::{
            ExistingCollection, ImportTarget, ManualPreview, PreviewError, PreviewFilter,
        };

        let mut apps = p08_windows_catalog(21_068);
        apps.get_mut(&20_000).unwrap().kind = "dlc".into();
        apps.get_mut(&20_001).unwrap().name = "../unsafe".into();
        apps.get_mut(&20_002).unwrap().app_id = 20_003;
        apps.get_mut(&20_003).unwrap().launch[0].os_list = "linux,windows".into();
        let mut local_games: Vec<_> = (17_000..=17_133)
            .map(|id| installed(id, "Example", InstallState::Installed))
            .collect();
        local_games.extend(
            (20_000..=20_003).chain([21_069])
                .map(|id| installed(id, "Excluded", InstallState::Installed)),
        );
        local_games.push(installed(1, "Pending", InstallState::Downloading));
        local_games.push(installed(2, "Unknown", InstallState::Unknown));
        local_games.push(installed(17_000, "Other drive", InstallState::UpdateRequired));

        let (visible, inputs) = p08_catalog_rows(&Library::default(), &apps, &local_games);
        assert_eq!(visible.len(), 21_065);
        let visible: BTreeSet<_> = visible.into_keys().collect();
        let existing = [ExistingCollection {
            name: "Deck Verified".into(),
            appids: (1..=60).collect(),
        }];
        let mut preview =
            ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs).unwrap();
        assert_eq!(preview.summary().skipped_invalid, 0);
        assert_eq!(preview.summary().visible_candidates, 3);
        assert_eq!(preview.categories(), ["Compatibility", "Steam Deck"]);
        assert_eq!(preview.selected_count(), 0);
        assert_eq!(preview.commit_plan(718, &[]), Err(PreviewError::NothingSelected));

        for (category, min_games, hide_duplicates, expected) in [
            (Some("Compatibility"), 0, false, 1),
            (Some("Steam Deck"), 0, false, 2),
            (Some("Steam Deck"), 0, true, 1),
            (Some("Steam Deck"), 41, true, 0),
            (None, 61, false, 1),
            (None, 135, false, 0),
            (None, 0, true, 2),
        ] {
            preview.set_filter(PreviewFilter {
                category: category.map(str::to_owned), min_games, hide_duplicates,
                ..PreviewFilter::default()
            });
            assert_eq!(preview.summary().visible_candidates, expected);
        }

        let windows = preview.filtered_candidates().into_iter()
            .find(|row| row.category.as_deref() == Some("Compatibility")).unwrap();
        let expected_ids: BTreeSet<_> = (17_000..=17_133).collect();
        assert_eq!(windows.name, "Installed Windows launch targets");
        assert_eq!(windows.appids, expected_ids);
        let id = windows.id.clone();
        assert!(preview.set_selected(&id, true));
        let plan = preview.commit_plan(718, &[]).unwrap();
        assert_eq!(plan.target, ImportTarget::AuroraLocalOnly);
        assert!(!plan.touches_steam_files);
        assert_eq!(plan.collections.len(), 1);
        assert_eq!(plan.collections[0].appids, expected_ids);
    }

    #[test]
    fn p08_catalog_caps_only_oversize_and_labels_a_repeatable_sample_without_installs() {
        let library = Library::default();
        let limit = P08_NATIVE_MEMBER_LIMIT as u32;
        for size in [limit, limit + 1] {
            let apps = p08_windows_catalog(size);
            let (_, inputs) = p08_catalog_rows(&library, &apps, &[]);
            let windows = inputs.iter().find(|row| row.category.as_deref() == Some("Compatibility")).unwrap();
            assert_eq!(windows.appids, (1..=limit).collect::<Vec<_>>());
            assert_eq!(windows.name, if size == limit {
                "Windows launch targets"
            } else {
                "Windows launch targets (sample)"
            });
        }
    }

    #[test]
    fn screen_preserves_page_units_and_never_guesses_monitor_resolution() {
        let page = screen(vec2(1280., 590.), 1.25, None);
        assert_eq!(
            page,
            json!({"contentWidthPoints":1280.0,"contentHeightPoints":590.0,"uiScale":1.25})
        );
        let full = screen(vec2(1280., 590.), 1.25, Some(vec2(1920., 1080.)));
        assert_eq!((full["width"].as_u64(), full["height"].as_u64()), (Some(1920), Some(1080)));
        assert_eq!(screen(vec2(f32::NAN, 0.), f32::INFINITY, Some(vec2(0., 1080.))), json!({}));
    }

    #[test]
    fn budget_counts_utf8_escaping_and_separators_and_never_exports_a_partial_library() {
        let mut rows = sample();
        rows.get_mut(&10).unwrap().display_name = "引号 \"测试\"";
        let context = |rows: &Catalog<'_>, limit| build(Some(rows), Playback::Steam(10), Some(10), json!({}), limit);
        let full = context(&rows, MAX_BYTES);
        let bytes = serde_json::to_vec(&full).unwrap().len();
        assert_eq!(context(&rows, bytes), full);
        let small = context(&rows, bytes - 1);
        assert!(small.get("apps").is_none());
        assert_eq!(small["game"], full["game"]);
        let name = "中\"".repeat(120);
        let huge: Catalog<'_> = (1..=4096)
            .map(|appid| {
                (
                    appid,
                    App {
                        appid,
                        display_name: &name,
                        app_type: Some(GAME),
                        installed: Some(true),
                        launch_options: None,
                        global_compat_tools: None,
                        minutes_playtime_forever: None,
                        rt_last_time_played: None,
                        size_on_disk: None,
                        steam_deck_compat_category: None,
                    },
                )
            })
            .collect();
        let capped = context(&huge, MAX_BYTES);
        assert!(capped.get("apps").is_none());
        assert!(serde_json::to_vec(&capped).unwrap().len() <= MAX_BYTES);
    }

    #[test]
    fn detail_page_and_running_game_switches_invalidate_subscriptions_and_stale_replies() {
        let mut state = client::State::default();
        state.steam_id = 76561198000000001;
        state.phase = client::state::Phase::LoggedIn;

        let mut tracker = ContextTracker::new();
        assert!(tracker.subscribe().is_none());

        let scope_a = GameScope::from_state(Playback::Steam(10), Some(10), &state);
        assert!(tracker.sync(scope_a));
        assert!(!tracker.sync(scope_a));
        let epoch_a = tracker.epoch();
        let sub_a = tracker.subscribe().unwrap();
        assert!(tracker.is_subscription_active(sub_a));
        assert_eq!(tracker.active_subscriptions(), 1);
        assert_eq!(tracker.accept_reply(epoch_a, "game-a-reply"), Some("game-a-reply"));

        // Switching selected detail-page game immediately drops Game A's subscriptions
        // and rejects any late reply issued under Game A.
        let detail_b = GameScope::from_state(Playback::Steam(10), Some(20), &state);
        assert!(tracker.sync(detail_b));
        let epoch_detail_b = tracker.epoch();
        assert!(epoch_detail_b > epoch_a);
        assert_eq!(tracker.active_subscriptions(), 0);
        assert!(!tracker.is_subscription_active(sub_a));
        assert_eq!(tracker.accept_reply(epoch_a, "slow-game-a"), None);
        assert_eq!(tracker.accept_reply(epoch_detail_b, "game-b"), Some("game-b"));

        let sub_b = tracker.subscribe().unwrap();
        assert!(tracker.is_subscription_active(sub_b));
        assert!(!tracker.unsubscribe(sub_a));
        assert!(tracker.is_subscription_active(sub_b));

        // Switching running game (or exiting to Idle / launching a new shortcut
        // serial) also drops subscriptions and invalidates previous epochs.
        let running_c = GameScope::from_state(Playback::Steam(30), Some(20), &state);
        assert!(tracker.sync(running_c));
        assert!(!tracker.is_subscription_active(sub_b));
        assert_eq!(tracker.accept_reply(epoch_detail_b, "stale-b"), None);

        let shortcut_1 = GameScope::from_state(
            Playback::Shortcut { serial: 1, profile: Some(0x9000_0123) },
            Some(20),
            &state,
        );
        let shortcut_2 = GameScope::from_state(
            Playback::Shortcut { serial: 2, profile: Some(0x9000_0123) },
            Some(20),
            &state,
        );
        assert!(tracker.sync(shortcut_1));
        let epoch_s1 = tracker.epoch();
        let sub_s1 = tracker.subscribe().unwrap();
        assert!(tracker.sync(shortcut_2));
        assert!(!tracker.is_subscription_active(sub_s1));
        assert_eq!(tracker.accept_reply(epoch_s1, "stale-shortcut-1"), None);

        // Plugin close immediately drops all subscriptions and rejects all replies.
        let sub_s2 = tracker.subscribe().unwrap();
        let epoch_s2 = tracker.epoch();
        tracker.close();
        assert!(tracker.scope().is_none());
        assert_eq!(tracker.active_subscriptions(), 0);
        assert!(!tracker.is_subscription_active(sub_s2));
        assert_eq!(tracker.accept_reply(epoch_s2, "late-after-close"), None);
        assert!(tracker.subscribe().is_none());
    }

    #[test]
    fn game_scope_rejects_mismatched_snapshots_across_game_switches() {
        let rows = sample();
        let mut state = client::State::default();
        state.steam_id = 76561198000000001;
        state.phase = client::state::Phase::LoggedIn;

        let scope_a = GameScope::from_state(Playback::Steam(10), Some(10), &state);
        let scope_detail_b = GameScope::from_state(Playback::Steam(10), Some(20), &state);
        let scope_running_b = GameScope::from_state(Playback::Steam(20), Some(10), &state);
        let scope_idle = GameScope::from_state(Playback::Idle, Some(10), &state);
        let scope_multi = GameScope::from_state(Playback::Multiple, Some(10), &state);
        let scope_shortcut = GameScope::from_state(
            Playback::Shortcut { serial: 7, profile: Some(0x9000_0123) },
            Some(10),
            &state,
        );

        let snap_a = build(Some(&rows), Playback::Steam(10), Some(10), json!({}), MAX_BYTES);
        let snap_idle = build(Some(&rows), Playback::Idle, Some(10), json!({}), MAX_BYTES);
        let snap_shortcut = build(
            Some(&rows),
            Playback::Shortcut { serial: 7, profile: Some(0x9000_0123) },
            Some(10),
            json!({}),
            MAX_BYTES,
        );
        let snap_multi = build(Some(&rows), Playback::Multiple, Some(10), json!({}), MAX_BYTES);

        assert!(scope_a.matches_snapshot(&snap_a));
        assert!(!scope_detail_b.matches_snapshot(&snap_a));
        assert!(!scope_running_b.matches_snapshot(&snap_a));
        assert!(!scope_idle.matches_snapshot(&snap_a));
        assert!(!scope_multi.matches_snapshot(&snap_a));
        assert!(!scope_shortcut.matches_snapshot(&snap_a));

        assert!(scope_idle.matches_snapshot(&snap_idle));
        assert!(!scope_a.matches_snapshot(&snap_idle));
        assert!(!scope_running_b.matches_snapshot(&snap_idle));
        assert!(scope_shortcut.matches_snapshot(&snap_shortcut));
        assert!(!scope_a.matches_snapshot(&snap_shortcut));
        assert!(scope_multi.matches_snapshot(&snap_multi));
        assert!(!scope_idle.matches_snapshot(&snap_multi));

        // Logged-out scope rejects any snapshot carrying game or detail metadata.
        state.phase = client::state::Phase::LoggedOut;
        let logged_out = GameScope::from_state(Playback::Idle, Some(10), &state);
        assert!(!logged_out.matches_snapshot(&snap_a));
        assert!(!logged_out.matches_snapshot(&snap_idle));
        let snap_out = build(None, Playback::Idle, Some(10), json!({}), MAX_BYTES);
        assert!(logged_out.matches_snapshot(&snap_out));
        // Even an idle snapshot with no viewedAppId is rejected if it still carries apps.
        let leaked_apps = json!({
            "readOnly": true,
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false},
            "apps": [{"appid": 10, "display_name": "Game"}]
        });
        assert!(!logged_out.matches_snapshot(&leaked_apps));
    }

    #[test]
    fn running_game_transition_sequence_553420_70300_none_updates_context_and_invalidates_approvals() {
        let mut state = client::State::default();
        state.steam_id = 76561198000000101;
        state.phase = client::state::Phase::LoggedIn;
        state.apps = Some(BTreeMap::from([
            (
                553420,
                OwnedApp {
                    app_id: 553420,
                    kind: "game".into(),
                    name: "TUNIC".into(),
                    install_dir: "/private/steam/tunic".into(),
                    launch: vec![model::LaunchOption {
                        executable: "TUNIC.exe".into(),
                        os_list: "windows".into(),
                        arguments: "--token=do-not-leak".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                70300,
                OwnedApp {
                    app_id: 70300,
                    kind: "game".into(),
                    name: "VVVVVV".into(),
                    install_dir: "/private/steam/vvvvvv".into(),
                    launch: vec![model::LaunchOption {
                        executable: "VVVVVV".into(),
                        os_list: "linux".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
        ]));
        let mut local = local::LocalState::default();
        local.libraries.push("/private/library".into());
        local.games = vec![
            installed(553420, "TUNIC", InstallState::Installed),
            installed(70300, "VVVVVV", InstallState::Installed),
        ];
        let lib = Library::default();
        let rows = catalog(&lib, &state, &local);

        let mut tracker = ContextTracker::new();

        // Phase 1: Idle (None)
        let scope_none = GameScope::from_state(Playback::Idle, None, &state);
        assert_eq!(scope_none.running_app_id(), None);
        assert!(tracker.sync(scope_none));
        let epoch_idle = tracker.epoch();
        let snap_none = build(Some(&rows), Playback::Idle, None, json!({}), MAX_BYTES);
        assert!(scope_none.matches_snapshot(&snap_none));
        assert_eq!(RunningGameContext::from_snapshot(&snap_none), None);
        let approval_idle = tracker.register_pending_approval(10).unwrap();
        assert_eq!(approval_idle, epoch_idle);
        assert_eq!(tracker.pending_approvals(), 1);

        // Phase 2: None -> 553420 (Proton / Windows-only)
        let scope_553420 = GameScope::from_state(Playback::Steam(553420), Some(553420), &state);
        assert!(scope_none.running_game_changed(&scope_553420));
        assert_eq!(scope_553420.running_app_id(), Some(553420));
        assert!(tracker.sync(scope_553420));
        assert_eq!(tracker.pending_approvals(), 0);
        assert!(!tracker.consume_pending_approval(10, approval_idle));
        let snap_553420 = build(Some(&rows), Playback::Steam(553420), Some(553420), json!({}), MAX_BYTES);
        assert!(scope_553420.matches_snapshot(&snap_553420));
        assert!(!scope_553420.matches_snapshot(&snap_none));
        assert_eq!(
            RunningGameContext::from_snapshot(&snap_553420),
            Some(RunningGameContext {
                app_id: 553420,
                display_name: "TUNIC".into(),
                kind: RunningGameKind::SteamProton,
            })
        );
        let serialized_553420 = snap_553420.to_string();
        assert!(!serialized_553420.contains("/private/"));
        assert!(!serialized_553420.contains("do-not-leak"));
        assert!(!serialized_553420.contains("76561198000000101"));

        let epoch_553420 = tracker.epoch();
        let sub_553420 = tracker.subscribe().unwrap();
        let approval_553420 = tracker.register_pending_approval(11).unwrap();
        assert_eq!(approval_553420, epoch_553420);

        // Phase 3: 553420 -> 70300 (Native Linux)
        let scope_70300 = GameScope::from_state(Playback::Steam(70300), Some(70300), &state);
        assert!(scope_553420.running_game_changed(&scope_70300));
        assert!(tracker.sync(scope_70300));
        assert!(!tracker.is_subscription_active(sub_553420));
        assert_eq!(tracker.pending_approvals(), 0);
        assert!(!tracker.consume_pending_approval(11, approval_553420));
        assert_eq!(tracker.accept_reply(epoch_553420, "stale-553420"), None);
        let snap_70300 = build(Some(&rows), Playback::Steam(70300), Some(70300), json!({}), MAX_BYTES);
        assert!(scope_70300.matches_snapshot(&snap_70300));
        assert!(!scope_70300.matches_snapshot(&snap_553420));
        assert_eq!(
            RunningGameContext::from_snapshot(&snap_70300),
            Some(RunningGameContext {
                app_id: 70300,
                display_name: "VVVVVV".into(),
                kind: RunningGameKind::SteamNative,
            })
        );
        let approval_70300 = tracker.register_pending_approval(12).unwrap();
        // Single-use consumption works once in current epoch and fails on replay.
        assert!(tracker.consume_pending_approval(12, approval_70300));
        assert!(!tracker.consume_pending_approval(12, approval_70300));
        let approval_70300_b = tracker.register_pending_approval(13).unwrap();

        // Phase 4: 70300 -> None
        let scope_back_idle = GameScope::from_state(Playback::Idle, None, &state);
        assert!(tracker.sync(scope_back_idle));
        assert_eq!(tracker.pending_approvals(), 0);
        assert!(!tracker.consume_pending_approval(13, approval_70300_b));
        assert!(scope_back_idle.matches_snapshot(&snap_none));
        assert!(!scope_back_idle.matches_snapshot(&snap_70300));
    }

    #[test]
    fn account_switch_invalidates_pending_approvals_and_running_game_projection_stays_sanitized() {
        let mut state_a = client::State::default();
        state_a.steam_id = 76561198000000111;
        state_a.phase = client::state::Phase::LoggedIn;
        let mut state_b = client::State::default();
        state_b.steam_id = 76561198000000222;
        state_b.phase = client::state::Phase::LoggedIn;

        let scope_a = GameScope::from_state(Playback::Steam(553420), Some(553420), &state_a);
        let scope_b = GameScope::from_state(Playback::Steam(553420), Some(553420), &state_b);
        assert!(scope_a.account_changed(&scope_b));
        assert!(!scope_a.running_game_changed(&scope_b));

        let mut tracker = ContextTracker::new();
        assert!(tracker.sync(scope_a));
        let epoch_a = tracker.epoch();
        let sub_a = tracker.subscribe().unwrap();
        let approval_a = tracker.register_pending_approval(100).unwrap();

        // Even with the same running app_id, switching accounts invalidates everything.
        assert!(tracker.sync(scope_b));
        assert!(!tracker.is_subscription_active(sub_a));
        assert_eq!(tracker.pending_approvals(), 0);
        assert!(!tracker.consume_pending_approval(100, approval_a));
        assert_eq!(tracker.accept_reply(epoch_a, "account-a-reply"), None);

        // Non-Steam shortcut classification and credential/path rejection in RunningGameContext.
        let rows = sample();
        let shortcut_snap = build(
            Some(&rows),
            Playback::Shortcut {
                serial: 99,
                profile: Some(0x9000_0123),
            },
            None,
            json!({}),
            MAX_BYTES,
        );
        assert_eq!(
            RunningGameContext::from_snapshot(&shortcut_snap),
            Some(RunningGameContext {
                app_id: 0x9000_0123,
                display_name: "自选游戏".into(),
                kind: RunningGameKind::NonSteamShortcut,
            })
        );
        for unsafe_name in [
            "refresh_token=abc",
            "access_token_xyz",
            "authorization: bearer 123",
            "api_key: secret",
            "/home/user/private/game",
        ] {
            assert_eq!(title(unsafe_name), None, "{unsafe_name}");
            let bad_snap = json!({
                "readOnly": true,
                "runtime": {"running": true},
                "game": {"appid": 553420, "display_name": unsafe_name, "app_type": GAME}
            });
            assert_eq!(RunningGameContext::from_snapshot(&bad_snap), None);
        }
        // Non-readOnly snapshot is rejected.
        let writable = json!({
            "readOnly": false,
            "runtime": {"running": true},
            "game": {"appid": 553420, "display_name": "TUNIC", "app_type": GAME}
        });
        assert_eq!(RunningGameContext::from_snapshot(&writable), None);
    }

    #[test]
    fn account_snapshot_populates_for_logged_in_and_clears_on_logout() {
        let mut state = client::State::default();
        assert_eq!(account_snapshot(&state), None);

        state.steam_id = 76561198000012345;
        state.account = "odin_player".into();
        state.persona_name = "Odin Player".into();
        // LoggedOut must never expose account identity even if steam_id/account are populated.
        state.phase = client::state::Phase::LoggedOut;
        assert_eq!(account_snapshot(&state), None);

        // LoggedIn exposes accountName and steamId.
        state.phase = client::state::Phase::LoggedIn;
        assert_eq!(
            account_snapshot(&state),
            Some(json!({
                "accountName": "odin_player",
                "steamId": "76561198000012345",
            }))
        );

        // Fallback to persona_name when account is empty, and to steam_<id> when both are empty or unsafe.
        state.account.clear();
        assert_eq!(
            account_snapshot(&state),
            Some(json!({
                "accountName": "Odin Player",
                "steamId": "76561198000012345",
            }))
        );
        state.persona_name = "bad\u{202e}name".into();
        assert_eq!(
            account_snapshot(&state),
            Some(json!({
                "accountName": "steam_76561198000012345",
                "steamId": "76561198000012345",
            }))
        );

        // Logged-out GameScope rejects any snapshot carrying an account object.
        state.phase = client::state::Phase::LoggedOut;
        let logged_out_scope = GameScope::from_state(Playback::Idle, None, &state);
        assert!(!logged_out_scope.matches_snapshot(&json!({
            "readOnly": true,
            "account": {"accountName": "odin_player", "steamId": "76561198000012345"},
        })));
    }

    #[test]
    fn game_exit_restores_global_target_and_invalidates_per_app_override_scope() {
        let rows = sample();
        let mut state = client::State::default();
        state.steam_id = 76561198000012345;
        state.account = "odin_player".into();
        state.phase = client::state::Phase::LoggedIn;

        let mut tracker = ContextTracker::new();
        assert_eq!(tracker.target_state(), TargetState::Global);
        assert_eq!(tracker.bind_per_app_override(10), None);

        // Enter running Steam game 10 (e.g. Armada Control / LSFG / Vela binds per-app override).
        let scope_in_game = GameScope::from_state(Playback::Steam(10), Some(10), &state);
        assert_eq!(scope_in_game.target_state(), TargetState::RunningApp(10));
        assert!(tracker.sync(scope_in_game));
        assert_eq!(tracker.target_state(), TargetState::RunningApp(10));

        // Cannot bind a per-app override for a different app than the running game.
        assert_eq!(tracker.bind_per_app_override(20), None);
        assert_eq!(tracker.bind_per_app_override(0), None);
        let ov = tracker.bind_per_app_override(10).unwrap();
        assert_eq!(ov.app_id, 10);
        assert_eq!(tracker.active_per_app_override(), Some(ov));
        assert!(tracker.is_per_app_override_valid(ov));

        let in_game_epoch = tracker.epoch();
        let in_game_sub = tracker.subscribe().unwrap();
        let in_game_approval = tracker.register_pending_approval(501).unwrap();

        let mut in_game_snap = build(
            Some(&rows),
            Playback::Steam(10),
            Some(10),
            screen(vec2(1280., 590.), 1.0, Some(vec2(1920., 1080.))),
            MAX_BYTES,
        );
        in_game_snap["account"] = account_snapshot(&state).unwrap();
        in_game_snap["perAppOverride"] = json!({"appid": 10, "tdpWatts": 18, "lsfg": true});
        assert!(!is_global_home_snapshot(&in_game_snap));
        assert!(scope_in_game.matches_snapshot(&in_game_snap));

        // Game exits: running_app Some(10) -> None.
        let scope_global = GameScope::from_state(Playback::Idle, None, &state);
        assert_eq!(scope_in_game.exited_running_app(&scope_global), Some(10));
        assert!(scope_in_game.exited_to_global(&scope_global));
        assert_eq!(scope_global.target_state(), TargetState::Global);

        let restore = tracker.on_game_exit(&state);
        assert_eq!(restore.previous_app_id, Some(10));
        assert_eq!(restore.invalidated_override, Some(ov));
        assert_eq!(restore.target, TargetState::Global);
        assert!(restore.restored_epoch > in_game_epoch);

        // Tracker immediately reflects clean global state and rejects all stale in-game handles.
        assert_eq!(tracker.target_state(), TargetState::Global);
        assert_eq!(tracker.active_per_app_override(), None);
        assert!(!tracker.is_per_app_override_valid(ov));
        assert!(!tracker.is_subscription_active(in_game_sub));
        assert_eq!(tracker.pending_approvals(), 0);
        assert!(!tracker.consume_pending_approval(501, in_game_approval));
        assert_eq!(tracker.accept_reply(in_game_epoch, "stale-tdp-reply"), None);
        assert_eq!(tracker.bind_per_app_override(10), None);

        // Restored global/home snapshot clears game/viewedAppId/stale overrides and preserves global fields.
        let global_snap = restore_global_snapshot(&in_game_snap);
        assert!(is_global_home_snapshot(&global_snap));
        assert!(global_snap["game"].is_null());
        assert!(global_snap["viewedAppId"].is_null());
        assert_eq!(global_snap["runtime"], json!({"running": false}));
        assert!(global_snap.get("perAppOverride").is_none());
        assert_eq!(global_snap["readOnly"], true);
        assert_eq!(global_snap["account"], account_snapshot(&state).unwrap());
        assert!(global_snap["screen"].is_object());
        assert!(global_snap["apps"].is_array());
        assert_eq!(RunningGameContext::from_snapshot(&global_snap), None);
        assert!(tracker.scope().unwrap().matches_snapshot(&global_snap));
        assert!(!tracker.scope().unwrap().matches_snapshot(&in_game_snap));
    }

    #[test]
    fn shortcut_exit_and_detail_stay_still_invalidate_per_app_override_and_tampered_snapshot_fails_closed() {
        let mut state = client::State::default();
        state.steam_id = 76561198000012346;
        state.phase = client::state::Phase::LoggedIn;

        let mut tracker = ContextTracker::new();
        let shortcut_id = 0x9000_0123u32;
        let running_shortcut = GameScope::from_state(
            Playback::Shortcut {
                serial: 42,
                profile: Some(shortcut_id),
            },
            Some(shortcut_id),
            &state,
        );
        assert!(tracker.sync(running_shortcut));
        let ov = tracker.bind_per_app_override(shortcut_id).unwrap();
        assert!(tracker.is_per_app_override_valid(ov));

        // Even when the user remains on the shortcut's detail page after exiting,
        // Playback::Idle restores TargetState::Global and drops the in-game override.
        let idle_on_detail = GameScope::from_state(Playback::Idle, Some(shortcut_id), &state);
        assert_eq!(running_shortcut.exited_running_app(&idle_on_detail), Some(shortcut_id));
        assert!(running_shortcut.exited_to_global(&idle_on_detail));
        assert!(tracker.sync(idle_on_detail));
        assert_eq!(tracker.target_state(), TargetState::Global);
        assert_eq!(tracker.active_per_app_override(), None);
        assert!(!tracker.is_per_app_override_valid(ov));
        assert_eq!(tracker.bind_per_app_override(shortcut_id), None);

        // Ambiguous/Multiple playback never permits binding a per-app override.
        let ambiguous = GameScope::from_state(Playback::Multiple, None, &state);
        assert_eq!(ambiguous.target_state(), TargetState::Ambiguous);
        assert!(tracker.sync(ambiguous));
        assert_eq!(tracker.bind_per_app_override(shortcut_id), None);

        // Tampered non-readOnly snapshot fails closed on restore_global_snapshot.
        let tampered = json!({
            "readOnly": false,
            "language": "english",
            "game": {"appid": 10, "display_name": "Game"},
            "apps": [{"appid": 10, "display_name": "Game"}],
            "account": {"accountName": "spoofed", "steamId": "1"},
            "screen": {"width": 1920, "height": 1080}
        });
        let restored = restore_global_snapshot(&tampered);
        assert!(is_global_home_snapshot(&restored));
        assert!(restored.get("apps").is_none());
        assert!(restored.get("account").is_none());
        assert!(restored.get("screen").is_none());
        assert!(restored.get("loginStore").is_none());
        assert!(restored["MainRunningApp"].is_null());
        assert_eq!(restored["RunningApps"], json!([]));
    }

    #[test]
    fn standard_runtime_context_publishes_main_running_app_running_apps_login_store_and_locale() {
        let rows = sample();
        let mut state = client::State::default();
        state.steam_id = 76561198000054321;
        state.account = "universal_player".into();
        state.phase = client::state::Phase::LoggedIn;

        // Running Steam game publishes MainRunningApp, RunningApps, loginStore, and BCP-47 locale.
        let mut running = build(Some(&rows), Playback::Steam(10), Some(10), json!({}), MAX_BYTES);
        running["language"] = json!("schinese");
        running["account"] = account_snapshot(&state).unwrap();
        publish_standard_context(&mut running);

        assert_eq!(running["locale"], "zh-CN");
        assert_eq!(
            running["MainRunningApp"],
            json!({"appid": 10, "display_name": "Game", "displayName": "Game", "app_type": GAME, "launcher":launcher_class(&running["game"]).unwrap()})
        );
        assert_eq!(running["RunningApps"], json!([running["MainRunningApp"]]));
        assert_eq!(
            running["loginStore"],
            json!({
                "m_strAccountName": "universal_player",
                "accountName": "universal_player",
                "strAccountName": "universal_player",
                "m_steamid": "76561198000054321",
            })
        );
        let scope_running = GameScope::from_state(Playback::Steam(10), Some(10), &state);
        assert!(scope_running.matches_snapshot(&running));

        // Restoring global state on game exit clears MainRunningApp and RunningApps while preserving locale and loginStore.
        let restored = restore_global_snapshot(&running);
        assert!(is_global_home_snapshot(&restored));
        assert_eq!(restored["locale"], "zh-CN");
        assert!(restored["MainRunningApp"].is_null());
        assert_eq!(restored["RunningApps"], json!([]));
        assert_eq!(restored["loginStore"], running["loginStore"]);

        // Logged-out snapshot omits loginStore and publishes empty RunningApps / null MainRunningApp.
        let mut logged_out = build(None, Playback::Idle, None, json!({}), MAX_BYTES);
        logged_out["language"] = json!("english");
        publish_standard_context(&mut logged_out);
        assert_eq!(logged_out["locale"], "en");
        assert!(logged_out["MainRunningApp"].is_null());
        assert_eq!(logged_out["RunningApps"], json!([]));
        assert!(logged_out.get("loginStore").is_none());

        state.phase = client::state::Phase::LoggedOut;
        let scope_out = GameScope::from_state(Playback::Idle, None, &state);
        assert!(scope_out.matches_snapshot(&logged_out));
    }

    #[test]
    fn npu_context_reports_actual_writer_separately_from_the_read_only_context() {
        assert!(is_strictly_read_only_plugin("Odin3 NPU Power"));
        for third_party in ["CSS Loader", "PowerTools", "Decky LSFG-VK", "Hueshift", "CustomThirdPartyPlugin"] {
            assert!(!is_strictly_read_only_plugin(third_party), "{third_party}");
            let mut snap = json!({"readOnly": false, "language": "english"});
            enforce_plugin_policy(&mut snap, third_party);
            assert_eq!(snap["readOnly"], false);
        }

        let mut npu = json!({"readOnly": false, "language": "schinese"});
        enforce_plugin_policy(&mut npu, "Odin3 NPU Power");
        assert_eq!(npu["readOnly"], true);
        assert_eq!(npu["npuPowerWriteAccess"], "unavailable");
        for current in [false, true] {
            let mut vela = json!({"readOnly": current, "npuPowerWriteAccess": "allowed"});
            enforce_plugin_policy(&mut vela, "Vela");
            assert_eq!(vela["readOnly"], current);
            assert_eq!(vela["npuPowerWriteAccess"], "unavailable");
        }
        publish_power_review(&mut npu, ODIN3_NPU_POWER_PLUGIN, true);
        assert_eq!(npu["npuPowerWriteAccess"], "requiresNativeReview");
        assert_eq!(npu["npuPowerConfirmation"], "perRequest");
        publish_power_review(&mut npu, ODIN3_NPU_POWER_PLUGIN, false);
        assert_eq!(npu["npuPowerWriteAccess"], "unavailable");
        let mut reserved = json!({"readOnly": false});
        enforce_plugin_policy(&mut reserved, "odin3-npu-power");
        assert_eq!(reserved["readOnly"], true);
    }

    #[test]
    fn game_scope_rejects_stale_main_running_app_and_running_apps_cross_game_bleed() {
        let mut state = client::State::default();
        state.steam_id = 76561198000054321;
        state.phase = client::state::Phase::LoggedIn;

        let scope_idle = GameScope::from_state(Playback::Idle, None, &state);
        let stale_main = json!({
            "readOnly": true,
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false},
            "MainRunningApp": {"appid": 10, "display_name": "Game"},
            "RunningApps": []
        });
        assert!(!is_global_home_snapshot(&stale_main));
        assert!(!scope_idle.matches_snapshot(&stale_main));

        let stale_list = json!({
            "readOnly": true,
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false},
            "MainRunningApp": null,
            "RunningApps": [{"appid": 10, "display_name": "Game"}]
        });
        assert!(!is_global_home_snapshot(&stale_list));
        assert!(!scope_idle.matches_snapshot(&stale_list));

        let scope_game_20 = GameScope::from_state(Playback::Steam(20), Some(20), &state);
        let cross_game_bleed = json!({
            "readOnly": true,
            "game": {"appid": 20, "display_name": "Game B", "app_type": GAME},
            "viewedAppId": 20,
            "runtime": {"running": true},
            "MainRunningApp": {"appid": 10, "display_name": "Game A"},
            "RunningApps": [{"appid": 20, "display_name": "Game B"}]
        });
        assert!(!scope_game_20.matches_snapshot(&cross_game_bleed));

        state.phase = client::state::Phase::LoggedOut;
        let scope_out = GameScope::from_state(Playback::Idle, None, &state);
        let leaked_login_store = json!({
            "readOnly": true,
            "game": null,
            "viewedAppId": null,
            "runtime": {"running": false},
            "loginStore": {"m_strAccountName": "leaked", "m_steamid": "76561198000054321"}
        });
        assert!(!scope_out.matches_snapshot(&leaked_login_store));
    }

    #[test]
    fn sanitize_launch_options_allows_safe_wrappers_and_blocks_secrets() {
        assert_eq!(sanitize_launch_options(""), Some(""));
        assert_eq!(sanitize_launch_options("lsfg %command%"), Some("lsfg %command%"));
        assert_eq!(
            sanitize_launch_options("MANGOHUD=1 PROTON_ENABLE_NVAPI=1 %command%"),
            Some("MANGOHUD=1 PROTON_ENABLE_NVAPI=1 %command%")
        );
        for blocked in [
            "--login=secret %command%",
            "PASSWORD=hunter2 %command%",
            "token=abc %command%",
            "Authorization: Bearer xyz",
            "echo 1 > /run/vela-npu/power/mode",
            "bad\nline",
            "bidi\u{202e}spoof",
        ] {
            assert_eq!(sanitize_launch_options(blocked), None, "should block {blocked}");
        }
        assert_eq!(sanitize_launch_options(&"a".repeat(MAX_LAUNCH_OPTIONS_BYTES + 1)), None);
    }

    #[test]
    fn wave12b_actual_output_rate_only_and_same_value_on_both_surfaces() {
        let prefs = crate::app::Prefs::default();
        for (mhz, expected) in [
            (None, None), (Some(0), None), (Some(u32::MAX), None),
            (Some(59_940), Some(json!(59.94))), (Some(120_000), Some(json!(120))),
        ] {
            for v in [display_state_snapshot(&json!({}), None, mhz), perf_state_snapshot(&prefs, mhz, None)] {
                assert_eq!(v.get("nRefreshRateHz"), expected.as_ref());
            }
        }
    }

    #[test]
    fn wave12b_target_patch_replaces_all_projections_and_reports_exit() {
        fn shot(game: Value, running: Option<bool>) -> Value {
            let mut v = json!({"readOnly": true, "game": game});
            if let Some(r) = running { v["runtime"] = json!({"running": r}); }
            publish_standard_context(&mut v);
            v
        }
        let steam = shot(json!({"appid": 21, "display_name": "Steam", "app_type": GAME}), Some(true));
        let shortcut = shot(json!({"appid": 41, "display_name": "Shortcut", "app_type": SHORTCUT}), Some(true));
        let idle = shot(Value::Null, Some(false));
        let ambiguous = shot(Value::Null, None);
        for (from, to, id, running) in [
            (&idle, &steam, 21, true), (&steam, &shortcut, 41, true),
            (&shortcut, &idle, 41, false), (&shortcut, &ambiguous, 41, false),
        ] {
            let patch = telemetry_diff(from, to).unwrap();
            for key in ["game", "runtime", "MainRunningApp", "RunningApps"] {
                assert_eq!(patch.get(key), Some(&to[key]));
            }
            assert_eq!(patch["appLifetime"], app_lifetime_event(id, running));
            assert!(telemetry_diff(to, to).is_none());
        }
        assert!(idle["appLifetime"].is_null());
        assert!(ambiguous["MainRunningApp"].is_null());
    }

    #[test]
    fn live_telemetry_helpers_populate_plugins_network_downloads_settings_and_diffs() {
        let plugins = plugins_snapshot(&[
            "Vela".into(),
            "Armada Control".into(),
            "bad\u{202e}name".into(),
        ]);
        assert_eq!(plugins, json!([{"name": "Vela"}, {"name": "Armada Control"}]));

        assert_eq!(
            network_state_snapshot(&client::Link::Online),
            json!({
                "bHasInternetConnection": true,
                "bHasNetworkConnection": true,
                "bIsOnline": true,
            })
        );
        assert_eq!(
            network_state_snapshot(&client::Link::Offline),
            json!({
                "bHasInternetConnection": false,
                "bHasNetworkConnection": false,
                "bIsOnline": false,
            })
        );

        let mut state = client::State::default();
        state.download_queue.push(70300);
        state.downloads.insert(
            70300,
            model::DownloadStatus {
                app_id: 70300,
                phase: model::DownloadPhase::Downloading,
                downloaded: 512,
                download_total: 1024,
                disk_done: 512,
                disk_total: 1024,
                speed: 128,
                paused: false,
                error: None,
                reused: 0,
                notes: Vec::new(),
                install_dir: None,
                disk_speed: 0,
            },
        );
        let (dls, paused) = downloads_snapshot(&state);
        assert!(!paused);
        assert_eq!(dls.as_array().unwrap().len(), 1);
        assert_eq!(dls[0]["appid"], 70300);
        assert_eq!(dls[0]["active"], true);

        let prefs = crate::app::Prefs::default();
        let settings = settings_snapshot(&prefs);
        assert_eq!(settings["gamescope_game_resolution_global"], "Default");
        assert_eq!(settings["system_enable_low_power_downloads"], false);
        assert_eq!(settings["system_allow_battery_low_power_downloads"], false);

        let sys = system_info_snapshot();
        assert_eq!(sys["sClient"], "Aurora");
        assert!(sys["nNumCPUCores"].as_u64().is_some_and(|n| n >= 1));

        let prev = json!({
            "game": null,
            "runtime": {"running": false},
            "batteryState": {"bHasBattery": true, "percent": 80},
            "plugins": [{"name": "Vela"}],
        });
        let next = json!({
            "readOnly": true,
            "game": {"appid": 70300, "display_name": "VVVVVV"},
            "runtime": {"running": true},
            "batteryState": {"bHasBattery": true, "percent": 79},
            "plugins": [{"name": "Vela"}],
        });
        let diff = telemetry_diff(&prev, &next).expect("expected diff");
        assert_eq!(diff.get("batteryState"), Some(&json!({"bHasBattery": true, "percent": 79})));
        assert_eq!(diff.get("appLifetime"), Some(&json!({"unAppID": 70300, "bRunning": true})));
        assert!(!diff.contains_key("plugins"));
        assert!(telemetry_diff(&next, &next).is_none());
    }

    #[test]
    fn m28w_downloads_snapshot_marks_done_failed_and_error_inactive_and_diffs_status() {
        let mk = |app_id: AppId, phase: model::DownloadPhase, paused: bool, error: Option<&str>| {
            model::DownloadStatus {
                app_id,
                phase,
                downloaded: 256,
                download_total: 1024,
                disk_done: 256,
                disk_total: 1024,
                speed: 64,
                paused,
                error: error.map(str::to_owned),
                reused: 0,
                notes: Vec::new(),
                install_dir: None,
                disk_speed: 0,
            }
        };

        let mut state = client::State::default();
        state.download_queue = vec![100, 101, 102, 103, 0, 104];
        state.downloads.insert(100, mk(100, model::DownloadPhase::Downloading, false, None));
        state.downloads.insert(101, mk(101, model::DownloadPhase::Failed, false, None));
        state.downloads.insert(102, mk(102, model::DownloadPhase::Downloading, false, Some("io_error")));
        state.downloads.insert(103, mk(103, model::DownloadPhase::Done, false, None));
        // Zero and mismatched app_id rows must be skipped.
        state.downloads.insert(0, mk(0, model::DownloadPhase::Downloading, false, None));
        state.downloads.insert(104, mk(999, model::DownloadPhase::Downloading, false, None));

        let (dls, paused) = downloads_snapshot(&state);
        assert!(!paused);
        let arr = dls.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[0]["appid"], 100);
        assert_eq!(arr[0]["active"], true);
        assert_eq!(arr[1]["appid"], 101);
        assert_eq!(arr[1]["active"], false);
        assert_eq!(arr[2]["appid"], 102);
        assert_eq!(arr[2]["active"], false);
        assert_eq!(arr[3]["appid"], 103);
        assert_eq!(arr[3]["active"], false);

        // Transitioning the active download to Failed emits a telemetry diff.
        let prev = json!({"downloads": dls, "downloadsPaused": paused});
        state.downloads.get_mut(&100).unwrap().phase = model::DownloadPhase::Failed;
        let (dls_after, paused_after) = downloads_snapshot(&state);
        assert_eq!(dls_after[0]["active"], false);
        let next = json!({"downloads": dls_after, "downloadsPaused": paused_after});
        let diff = telemetry_diff(&prev, &next).expect("status transition must emit diff");
        assert_eq!(diff["downloads"][0]["active"], false);
        assert!(telemetry_diff(&next, &next).is_none());
    }

    #[test]
    fn w91_lookup_playback_app_short_circuits_idle_multiple_and_logged_out() {
        let mut state = client::State::default();
        state.steam_id = 76561198000000001;
        state.phase = client::state::Phase::LoggedIn;
        state.apps = Some((1..=25_000).map(|id| owned(id, "game", "Bulk Game")).collect());
        let mut local = local::LocalState::default();
        local.libraries.push("/private/library".into());
        local.games.push(installed(12_345, "Bulk Game", InstallState::Installed));
        let lib = Library::default();

        assert!(lookup_playback_app(&lib, &state, &local, Playback::Idle).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Multiple).is_none());
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 7,
                    profile: None,
                },
            )
            .is_none()
        );
        let active = lookup_playback_app(&lib, &state, &local, Playback::Steam(12_345))
            .expect("logged-in Steam playback should resolve in O(log N)");
        assert_eq!(active.appid, 12_345);
        assert_eq!(active.display_name, "Bulk Game");
        assert_eq!(active.installed, Some(true));

        state.phase = client::state::Phase::LoggedOut;
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(12_345)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Idle).is_none());

        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 0;
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(12_345)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Multiple).is_none());
    }

    #[test]
    fn w91_lookup_playback_app_matches_visible_catalog_for_steam_local_dlc_and_shortcut() {
        use extensions::Extension as _;

        let owner: SteamId = 76561198000091001;
        let login = client::Event::LoggedIn {
            steam_id: owner,
            account: "w91_tester".into(),
        };
        let mut state = client::State::default();
        state.apply(&login);
        let mut win_game = owned(10, "game", "Main Title");
        win_game.1.deck = 3;
        win_game.1.launch = vec![model::LaunchOption {
            executable: "Main.exe".into(),
            os_list: "windows".into(),
            ..Default::default()
        }];
        let mut mismatched = owned(15, "game", "Mismatched Id");
        mismatched.1.app_id = 999;
        state.apps = Some(BTreeMap::from([
            win_game,
            owned(11, "game", "Hidden Owned"),
            owned(12, "game", "Private Owned"),
            mismatched,
            owned(20, "demo", "Demo Title"),
            owned(25, "", "Untyped Owned"),
            owned(30, "dlc", "Owned DLC"),
            owned(50, "tool", "Owned Tool"),
            owned(70, "game", "   "),
            owned(90, "game", "https://example.invalid/token"),
        ]));

        let mut local = local::LocalState::default();
        local.accounts.push(fixture_account(owner, true));
        local.libraries.push("/private/library".into());
        let mut copy_a = installed(10, "Old Downloading Copy", InstallState::Downloading);
        copy_a.size_on_disk = 100;
        let mut copy_b = installed(10, "First Installed Copy", InstallState::Installed);
        copy_b.size_on_disk = 200;
        let mut copy_c = installed(10, "Latest UpdateRequired Copy", InstallState::UpdateRequired);
        copy_c.size_on_disk = 300;
        let mut copy_d = installed(10, "Later Unknown Copy", InstallState::Unknown);
        copy_d.size_on_disk = 400;
        let mut local_first = installed(41, "First NonInstalled", InstallState::Downloading);
        local_first.size_on_disk = 111;
        let mut local_second = installed(41, "Second NonInstalled", InstallState::Unknown);
        local_second.size_on_disk = 222;
        local.games = vec![
            copy_a,
            copy_b,
            copy_c,
            copy_d,
            installed(11, "Hidden Owned Local", InstallState::Installed),
            installed(12, "Private Owned Local", InstallState::Installed),
            installed(15, "Mismatched Local Fallback Blocked", InstallState::Installed),
            installed(30, "DLC Local Fallback Blocked", InstallState::Installed),
            installed(40, "Local Only Valid", InstallState::Unknown),
            local_first,
            local_second,
            installed(42, "../unsafe/local", InstallState::Installed),
            installed(43, "Local Only Hidden", InstallState::Installed),
            installed(50, "Tool Local Fallback Blocked", InstallState::Installed),
            installed(70, "Fallback Title From Local", InstallState::Installed),
            installed(90, "Valid Local Under Unsafe Owned", InstallState::Installed),
        ];

        let mut lib = Library::default();
        let (sink, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(sink);
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        {
            let mut ctx = extensions::Ctx::new(
                &state,
                &local,
                &theme,
                1.0,
                &client,
                &mut registry,
                &mut actions,
            );
            lib.on_event(&login, &mut ctx);
            lib.toggle_hidden(&mut ctx, 11);
            lib.toggle_hidden(&mut ctx, 43);
            lib.toggle_hidden(&mut ctx, 0x9000_0102);
        }
        lib.toggle_game_private(12);
        assert!(lib.fixture_set_launch_options(owner, 10, "lsfg %command%"));

        let mk_shortcut = |app_id: u32, name: &str, exe: &str| local::shortcuts::Shortcut {
            name: name.into(),
            exe: exe.into(),
            start_dir: "/synthetic".into(),
            launch_options: String::new(),
            icon: String::new(),
            hidden: false,
            app_id,
        };
        let imported = lib.import_shortcuts(vec![
            mk_shortcut(0x9000_0101, "Custom Shortcut", "/bin/shortcut-1"),
            mk_shortcut(0x9000_0102, "Hidden Shortcut", "/bin/shortcut-hidden"),
            mk_shortcut(0x9000_0103, "https://bad.invalid", "/bin/shortcut-bad-title"),
            mk_shortcut(10, "Collides With Owned Game", "/bin/shortcut-col-10"),
            mk_shortcut(30, "Collides With Owned DLC", "/bin/shortcut-col-30"),
            mk_shortcut(40, "Collides With Local Game", "/bin/shortcut-col-40"),
            mk_shortcut(42, "Wins Over Invalid Local Title", "/bin/shortcut-col-42"),
        ]);
        assert_eq!(imported, 7);

        let rows = visible_catalog(&lib, &state, &local).expect("logged-in catalog");
        let check_ids = [
            0,
            10,
            11,
            12,
            15,
            20,
            25,
            30,
            40,
            41,
            42,
            43,
            50,
            70,
            90,
            999_999,
            0x9000_0101,
            0x9000_0102,
            0x9000_0103,
        ];
        for id in check_ids {
            for playback in [
                Playback::Steam(id),
                Playback::Shortcut {
                    serial: 77,
                    profile: Some(id),
                },
            ] {
                let expected = match playback {
                    Playback::Steam(id) => rows.get(&id).filter(|app| app.app_type != Some(SHORTCUT)),
                    Playback::Shortcut { profile: Some(id), .. } => {
                        rows.get(&id).filter(|app| app.app_type == Some(SHORTCUT))
                    }
                    _ => None,
                };
                let actual = lookup_playback_app(&lib, &state, &local, playback);
                assert_eq!(
                    serde_json::to_value(actual).unwrap(),
                    serde_json::to_value(expected).unwrap(),
                    "mismatch for id={id:#x}, playback={playback:?}"
                );
            }
        }

        // Spot-check key behavioral invariants directly.
        let main = lookup_playback_app(&lib, &state, &local, Playback::Steam(10)).unwrap();
        assert_eq!(main.size_on_disk, Some(300));
        assert_eq!(main.global_compat_tools, Some(true));
        assert_eq!(main.launch_options, Some("lsfg %command%"));
        assert_eq!(main.steam_deck_compat_category, Some(3));
        assert_eq!(
            lookup_playback_app(&lib, &state, &local, Playback::Steam(41))
                .unwrap()
                .display_name,
            "First NonInstalled"
        );
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(15)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(30)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(50)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(90)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(11)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(12)).is_none());
        assert!(lookup_playback_app(&lib, &state, &local, Playback::Steam(43)).is_none());
        assert_eq!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 1,
                    profile: Some(0x9000_0101),
                },
            )
            .unwrap()
            .app_type,
            Some(SHORTCUT)
        );
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 2,
                    profile: Some(0x9000_0102),
                },
            )
            .is_none()
        );
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 2,
                    profile: Some(0x9000_0103),
                },
            )
            .is_none()
        );
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 3,
                    profile: Some(10),
                },
            )
            .is_none()
        );
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 4,
                    profile: Some(30),
                },
            )
            .is_none()
        );
        assert!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 5,
                    profile: Some(40),
                },
            )
            .is_none()
        );
        assert_eq!(
            lookup_playback_app(
                &lib,
                &state,
                &local,
                Playback::Shortcut {
                    serial: 6,
                    profile: Some(42),
                },
            )
            .unwrap()
            .display_name,
            "Wins Over Invalid Local Title"
        );

        // Delayed extension account-switch event: do not export old owner's
        // actual LSFG value in either the full catalog or the live update.
        let other = owner + 1;
        let other_login = client::Event::LoggedIn { steam_id: other, account: "w91_other".into() };
        state.apply(&other_login);
        assert_eq!(scoped_launch_options(&lib, &state, 10), None);
        let switched = lookup_playback_app(&lib, &state, &local, Playback::Steam(10)).unwrap();
        assert_eq!(switched.launch_options, None);
        assert!(serde_json::to_value(switched).unwrap().get("launch_options").is_none());
        assert_eq!(visible_catalog(&lib, &state, &local).unwrap()[&10].launch_options, None);
        assert!(!lib.fixture_set_launch_options(other, 10, "must not set"));

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            {
                let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.on_event(&other_login, &mut ctx);
            }
            assert_eq!(scoped_launch_options(&lib, &state, 10), Some(""));
            assert!(lib.fixture_set_launch_options(other, 10, "MANGOHUD=1 %command%"));
            assert_eq!(scoped_launch_options(&lib, &state, 10), Some("MANGOHUD=1 %command%"));
            state.apply(&login);
            assert_eq!(scoped_launch_options(&lib, &state, 10), None);
            {
                let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
                lib.on_event(&login, &mut ctx);
            }
            assert_eq!(scoped_launch_options(&lib, &state, 10), Some("lsfg %command%"));
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            lib.on_event(&other_login, &mut ctx);
            // The old app-only compatibility store must not disclose its
            // nonempty previous-owner value even after owner sync.
            assert_eq!(scoped_launch_options(&lib, &state, 10), None);
        }
    }

    #[test]
    fn w91_sysfs_telemetry_cache_is_nonblocking_and_respects_ttl() {
        assert_eq!(TELEMETRY_SYSFS_CACHE_TTL, Duration::from_secs(5));
        let mut cache = SysfsTelemetryCache::default();
        let t0 = Instant::now();

        // Cold start immediately returns default state and triggers one background spawn.
        let ((bat, bri), should_spawn) = cache.poll_refresh(t0, TELEMETRY_SYSFS_CACHE_TTL);
        assert_eq!(bat, default_battery_state());
        assert_eq!(bri, None);
        assert!(should_spawn);

        // Concurrent/repeated polls while in flight never spawn duplicates, even past TTL.
        for offset in [Duration::from_millis(50), Duration::from_secs(10)] {
            let ((bat_wait, bri_wait), spawn_wait) =
                cache.poll_refresh(t0 + offset, TELEMETRY_SYSFS_CACHE_TTL);
            assert_eq!(bat_wait, default_battery_state());
            assert_eq!(bri_wait, None);
            assert!(!spawn_wait);
        }

        // Background task finishes and populates the cache.
        let t1 = t0 + Duration::from_millis(20);
        let bat1 = json!({
            "bHasBattery": true,
            "flLevel": 0.85,
            "percent": 85,
            "eACState": 1,
            "charging": false,
            "bShutdownRequested": false,
        });
        cache.store(t1, bat1.clone(), Some(0.6));

        // Within 5s TTL: cache hit, zero spawns.
        for offset in [Duration::from_secs(1), Duration::from_millis(4_999)] {
            let ((got_bat, got_bri), spawn) =
                cache.poll_refresh(t1 + offset, TELEMETRY_SYSFS_CACHE_TTL);
            assert_eq!(got_bat, bat1);
            assert_eq!(got_bri, Some(0.6));
            assert!(!spawn);
        }

        // Past 5s TTL: returns previous cached value non-blockingly and triggers exactly one refresh.
        let t2 = t1 + TELEMETRY_SYSFS_CACHE_TTL;
        let ((stale_bat, stale_bri), spawn_refresh) =
            cache.poll_refresh(t2, TELEMETRY_SYSFS_CACHE_TTL);
        assert_eq!(stale_bat, bat1);
        assert_eq!(stale_bri, Some(0.6));
        assert!(spawn_refresh);

        // Follow-up poll while second refresh is in flight suppresses duplicate spawn.
        let ((still_stale_bat, still_stale_bri), spawn_dup) =
            cache.poll_refresh(t2 + Duration::from_millis(16), TELEMETRY_SYSFS_CACHE_TTL);
        assert_eq!(still_stale_bat, bat1);
        assert_eq!(still_stale_bri, Some(0.6));
        assert!(!spawn_dup);

        // Store updated reading and confirm cache serves the fresh value.
        let t3 = t2 + Duration::from_millis(25);
        let bat2 = json!({
            "bHasBattery": true,
            "flLevel": 0.84,
            "percent": 84,
            "eACState": 2,
            "charging": true,
            "bShutdownRequested": false,
        });
        cache.store(t3, bat2.clone(), Some(0.75));
        let ((fresh_bat, fresh_bri), spawn_fresh) =
            cache.poll_refresh(t3 + Duration::from_secs(1), TELEMETRY_SYSFS_CACHE_TTL);
        assert_eq!(fresh_bat, bat2);
        assert_eq!(fresh_bri, Some(0.75));
        assert!(!spawn_fresh);
    }
}

#[cfg(test)]
mod wave25_game_identity {
    use super::*;
    fn row(id:u32,name:&str,kind:u32)->Value {json!({"appid":id,"display_name":name,"app_type":kind})}
    #[test]
    fn running_and_selection_never_mix_names_launchers_or_aliases(){
        let a=row(15,"Native",GAME);let b=row(72,"Shortcut",SHORTCUT);
        let mut snapshot=json!({"readOnly":true,"runtime":{"running":true},"game":a,"apps":[a,b],"viewedAppId":72});
        let x=game_identity_snapshot(&snapshot);
        assert_eq!(x["running"]["appid"],15);assert_eq!(x["target"]["display_name"],"Native");
        assert_eq!(x["target"]["launcher"],"steam");assert_eq!(x["selected"]["launcher"],"non_steam_shortcut");
        snapshot["game"]=b.clone();snapshot["viewedAppId"]=json!(15);
        let y=game_identity_snapshot(&snapshot);assert_eq!(y["target"]["appid"],72);assert_eq!(y["target"]["display_name"],"Shortcut");
        assert_eq!(y["selected"]["appid"],15);assert_eq!(y["source"],"running");
        snapshot["game"]=Value::Null;snapshot["runtime"]=json!({"running":false});
        let z=game_identity_snapshot(&snapshot);assert!(z["running"].is_null());assert_eq!(z["source"],"selected");
        snapshot["viewedAppId"]=Value::Null;assert!(game_identity_snapshot(&snapshot)["target"].is_null());
    }
    #[test]
    fn ambiguous_duplicate_hidden_or_absent_rows_cannot_fill_an_old_target(){
        let a=row(6,"Test",GAME);
        let mut s=json!({"readOnly":true,"game":null,"apps":[a,a],"viewedAppId":6,"runtime":{"running":false}});
        assert!(game_identity_snapshot(&s)["selected"].is_null());
        s["apps"]=json!([a]);s["runtime"]=Value::Null;
        assert!(game_identity_snapshot(&s)["target"].is_null());
        s["runtime"]=json!({"running":true});s["game"]=a.clone();s["game"]["private"]=json!(true);
        assert!(game_identity_snapshot(&s)["running"].is_null());
        s["readOnly"]=json!(false);assert!(game_identity_snapshot(&s)["selected"].is_null());
        s["readOnly"]=json!(true);s["apps"]=Value::Null;assert!(game_identity_snapshot(&s)["selected"].is_null());
    }
    #[test]
    fn proton_label_does_not_disclose_paths_or_commands(){
        let mut g=row(3,"Test",GAME);g["compat_tool"]=json!("Proton");g["launch_options"]=json!("example");
        let result=identity_row(&g,3).unwrap();assert_eq!(result["launcher"],"steam_proton");
        assert_eq!(result.as_object().unwrap().len(),3);assert!(identity_row(&g,4).is_none());
    }
}

#[cfg(test)]
mod wave25_atomic_patch {
    use super::*;
    #[test]
    fn exit_or_selection_change_replaces_the_complete_shallow_merge_scope(){
        let a=json!({"appid":10,"display_name":"Old","app_type":GAME});
        let b=json!({"appid":20,"display_name":"New","app_type":SHORTCUT});
        let old=json!({"readOnly":true,"runtime":{"running":true},"game":a,"apps":[a,b],"viewedAppId":10});
        let idle=json!({"readOnly":true,"runtime":{"running":false},"game":null,"apps":[a,b],"viewedAppId":20});
        let d=telemetry_diff(&old,&idle).unwrap();
        assert!(d["game"].is_null() && d["MainRunningApp"].is_null());assert_eq!(d["RunningApps"],json!([]));
        assert_eq!(d["viewedAppId"],20);assert_eq!(d["pluginGameContext"]["target"]["display_name"],"New");
        let unknown=json!({"readOnly":true,"game":null});let wipe=telemetry_diff(&idle,&unknown).unwrap();
        assert!(wipe["pluginGameContext"]["target"].is_null());assert!(wipe["viewedAppId"].is_null());
    }
}
