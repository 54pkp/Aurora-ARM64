//! One-shot metadata for the Decky frontend. No service calls, filesystem
//! probes, subscriptions, or user configuration writes are made here.
use crate::bigpicture::{Frame, Playback, screens};
use crate::builtin::library::Library;
use model::{AppId, InstallState, SteamId};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;
// EProtoAppType in crates/proto/protos/enums.proto.
pub(super) const GAME: u32 = 1;
pub(super) const DEMO: u32 = 8;
pub(super) const SHORTCUT: u32 = 0x4000_0000;

/// An explicit allowlist. Never serialize a client model or shortcut directly.
#[derive(Clone, Copy, Serialize)]
struct App<'a> {
    appid: AppId,
    display_name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_type: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    installed: Option<bool>,
    // Only the known empty value is representable, never a user's arguments.
    #[serde(skip_serializing_if = "Option::is_none")]
    launch_options: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    global_compat_tools: Option<bool>,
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

fn catalog<'a>(library: &'a Library, state: &'a client::State, local: &'a local::LocalState) -> Catalog<'a> {
    let mut rows = Catalog::new();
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
            let installed = match installed {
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
                    launch_options: library.empty_user_launch_options(id).then_some(""),
                    global_compat_tools: (installed == Some(true) && windows_only(&app.launch)).then_some(true),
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
                    launch_options: library.empty_user_launch_options(id).then_some(""),
                    global_compat_tools: None,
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
            });
        }
    }
    rows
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

pub(super) fn snapshot(f: &mut Frame<'_>, playback: Playback, detail: Option<u32>) -> Value {
    let content = f.view.size();
    let scale = f.s;
    // with_library only provides mutable access. Pass immutable borrows on
    // and keep any extension action sink separate from the launcher's queue.
    screens::with_library(f.app, &mut Vec::new(), |lib, ctx| {
        let rows = visible_catalog(lib, ctx.state, ctx.local);
        build(
            rows.as_ref(),
            playback,
            detail,
            screen(content, scale, lib.monitor_pixels()),
            MAX_BYTES,
        )
    })
    .unwrap_or_else(|| build(None, playback, detail, screen(content, scale, None), MAX_BYTES))
}

/// Canonical identity for the active D03 game-switch boundary: running
/// playback target, selected detail-page game, and signed-in account state.
/// Any change invalidates active subscriptions and in-flight RPC generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Consumed by D03 game-switch isolation guards and unit tests.
pub(super) struct GameScope {
    pub playback: Playback,
    pub detail: Option<AppId>,
    pub steam_id: SteamId,
    pub logged_in: bool,
}

#[allow(dead_code)]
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

    /// Verify that a serialized snapshot belongs to this game-switch boundary
    /// and never leaks metadata from another running game, detail page, or
    /// signed-in account.
    pub(super) fn matches_snapshot(&self, snapshot: &Value) -> bool {
        let expected_running = match self.playback {
            Playback::Steam(id) => Some(Some(id)),
            Playback::Shortcut { profile: Some(id), .. } => Some(Some(id)),
            Playback::Idle => Some(None),
            Playback::Shortcut { profile: None, .. } | Playback::Multiple => None,
        };
        let snap_game = snapshot.get("game").and_then(|g| g.get("appid")).and_then(Value::as_u64);
        let snap_viewed = snapshot.get("viewedAppId").and_then(Value::as_u64);
        let snap_running = snapshot.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool);

        if !self.logged_in {
            return snap_game.is_none() && snap_viewed.is_none();
        }
        if let Some(viewed) = snap_viewed
            && self.detail.map(u64::from) != Some(viewed)
        {
            return false;
        }
        match expected_running {
            Some(Some(id)) => match snap_game {
                Some(g) => g == u64::from(id) && snap_running == Some(true),
                None => snap_running.is_none(),
            },
            Some(None) => snap_game.is_none() && snap_running == Some(false),
            None => snap_game.is_none() && snap_running.is_none(),
        }
    }
}

/// Epoch-bound handle for a plugin subscription tied to a single `GameScope`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) struct SubscriptionToken {
    pub id: u64,
    pub epoch: u64,
}

/// Enforces D03 game-switch isolation: any transition in running game,
/// selected detail-page game, signed-in account, or plugin close immediately
/// advances the epoch and drops all active subscriptions so slow replies from
/// game A can never write or display against game B.
#[derive(Debug)]
#[allow(dead_code)]
pub(super) struct ContextTracker {
    epoch: u64,
    scope: Option<GameScope>,
    subscriptions: BTreeSet<u64>,
    next_sub: u64,
}

#[allow(dead_code)]
impl ContextTracker {
    pub(super) fn new() -> Self {
        Self {
            epoch: 1,
            scope: None,
            subscriptions: BTreeSet::new(),
            next_sub: 0,
        }
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn scope(&self) -> Option<GameScope> {
        self.scope
    }

    pub(super) fn active_subscriptions(&self) -> usize {
        self.subscriptions.len()
    }

    /// Bind or transition the active game scope. Returns `true` when the scope
    /// changed and all prior subscriptions and pending RPC epochs were dropped.
    pub(super) fn sync(&mut self, next: GameScope) -> bool {
        if self.scope == Some(next) {
            return false;
        }
        self.epoch = self.epoch.saturating_add(1);
        self.subscriptions.clear();
        self.scope = Some(next);
        true
    }

    /// Close the plugin view, immediately dropping all subscriptions and
    /// invalidating every pending RPC epoch.
    pub(super) fn close(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
        self.subscriptions.clear();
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
        };
        let shortcut = App {
            appid: 0x9000_0123,
            display_name: "自选游戏",
            app_type: Some(SHORTCUT),
            installed: None,
            launch_options: None,
            global_compat_tools: None,
        };
        BTreeMap::from([(app.appid, app), (shortcut.appid, shortcut)])
    }

    #[test]
    fn catalog_merges_cached_manifests_and_keeps_only_public_game_fields() {
        let mut state = client::State::default();
        state.steam_id = 76561198000000000;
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
        let lib = Library::default();
        let rows = catalog(&lib, &state, &local);
        let data = build(Some(&rows), Playback::Steam(10), Some(40), json!({}), MAX_BYTES);
        assert_eq!(
            data,
            json!({
                "readOnly":true,"language":i18n::language().steam_name(),"runtime":{"running":true},
                "viewedAppId":40,"game":{"appid":10,"display_name":"本体","app_type":GAME,"launch_options":"","installed":true},
                "apps":[
                    {"appid":10,"display_name":"本体","app_type":GAME,"launch_options":"","installed":true},
                    {"appid":20,"display_name":"A demo","app_type":DEMO,"launch_options":"","installed":false},
                    {"appid":40,"display_name":"Only local","app_type":GAME,"launch_options":""},
                    {"appid":60,"display_name":"Not installed","app_type":GAME,"launch_options":"","installed":false},
                    {"appid":70,"display_name":"Fallback","app_type":GAME,"launch_options":"","installed":true},
                ]
            })
        );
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
        state.apps = Some(BTreeMap::from([
            owned(7, "game", "Known"),
            owned(8, "", "Unknown type"),
            owned(9, "game", " "),
        ]));
        let local = local::LocalState::default();
        let lib = Library::default();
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
    }
}
