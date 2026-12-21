//! Sway applies its tiling fullscreen rule to the console too. Correct only
//! an unambiguous split inside one Aurora launch. Never rank a title, class,
//! arbitrary foreground process, or raw window count as the main game.
use serde_json::Value;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const MAX_WINDOWS: usize = 64;
const STARTUP: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct View {
    pub id: u64,
    pub pid: u32,
}
impl View {
    pub(super) fn from(v: &Value) -> Option<Self> {
        let id = v["id"].as_u64().filter(|&n| n > 0 && n <= i32::MAX as u64)?;
        let pid = v["pid"].as_u64().filter(|&n| (2..=i32::MAX as u64).contains(&n))? as u32;
        Some(Self { id, pid })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Process {
    scope: String,
    started: u64,
    console: bool,
}

#[cfg(test)]
impl Process {
    pub(super) fn test_game(scope: &str, started: u64) -> Self {
        Self {
            scope: scope.to_owned(),
            started,
            console: false,
        }
    }
}

fn launch_scope(cgroup: &str, launcher: u32) -> Option<&str> {
    if launcher < 2 || cgroup.len() > 4096 {
        return None;
    }
    let mut entries = cgroup.lines().filter_map(|s| s.strip_prefix("0::/"));
    let path = entries.next()?;
    if entries.next().is_some() || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    let (slice, leaf) = path.rsplit_once('/')?;
    if slice.split('/').any(|p| p.ends_with(".scope")) {
        return None;
    }
    // Match launch::odin_scoped_command exactly. A prefix, parent scope,
    // arbitrary numeric suffix or another running Aurora isn't sufficient.
    let (app, owner) = leaf
        .strip_prefix("app-aurora-game")?
        .strip_suffix(".scope")?
        .split_once('-')?;
    let id = app.parse::<u32>().ok()?;
    (id != 0 && id.to_string() == app && owner == launcher.to_string()).then_some(path)
}

// The exact-label fallback is for truly external processes, not a launch
// owned by another Aurora (including a nested or unrecognized Aurora scope).
fn focus_restore_scope(cgroup: &str, launcher: u32) -> Option<&str> {
    if let Some(path) = launch_scope(cgroup, launcher) {
        return Some(path);
    }
    if launcher < 2 || cgroup.len() > 4096 {
        return None;
    }
    let mut entries = cgroup.lines().filter_map(|s| s.strip_prefix("0::/"));
    let path = entries.next()?;
    if entries.next().is_some()
        || (!path.is_empty() && path.split('/').any(|part| {
            matches!(part, "" | "." | "..") || part.starts_with("app-aurora-game")
        }))
    {
        return None;
    }
    Some("")
}

#[cfg(target_os = "linux")]
pub(super) fn process(pid: u32, launcher: u32) -> Option<Process> {
    identify(pid, launcher, |group, _| launch_scope(group, launcher).map(str::to_owned))
}

#[cfg(target_os = "linux")]
pub(super) fn identify(pid: u32, launcher: u32, scope: impl FnOnce(&str, &str) -> Option<String>) -> Option<Process> {
    use std::{fs, os::unix::fs::MetadataExt};
    if pid <= 1 || pid == launcher {
        return None;
    }
    let path = format!("/proc/{pid}");
    // SAFETY: geteuid has no preconditions.
    if fs::metadata(&path).ok()?.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let stamp = || {
        let raw = fs::read_to_string(format!("{path}/stat")).ok()?;
        // comm may contain spaces and parentheses. starttime is field 22.
        let tail = raw.rsplit_once(") ")?.1;
        if tail.starts_with("Z ") || tail.starts_with("X ") {
            return None;
        }
        tail.split_ascii_whitespace().nth(19)?.parse::<u64>().ok()
    };
    let started = stamp()?;
    let group = fs::read_to_string(format!("{path}/cgroup")).ok()?;
    let comm = fs::read_to_string(format!("{path}/comm")).ok()?;
    let scope = scope(&group, &comm)?;
    let console = is_console(&comm);
    (started == stamp()?).then_some(Process { scope, started, console })
}

fn is_console(comm: &str) -> bool {
    ["conhost.exe", "wineconsole.exe"]
        .iter()
        .any(|n| comm.trim_end_matches('\n').eq_ignore_ascii_case(n))
}

#[derive(Debug)]
struct Mapped {
    view: View,
    process: Process,
    mapped: Instant,
    fullscreen: bool,
    ever_fullscreen: bool,
    // Only the companion which actually interrupted a fullscreen game may
    // restore it. A game may deliberately switch to a window between maps.
    covered: Option<View>,
    corrected: bool,
    split_spent: bool,
    xwayland_promoted: bool,
}

fn recent(game: &Mapped, console: &Mapped, now: Instant) -> bool {
    now.saturating_duration_since(game.mapped.max(console.mapped)) <= STARTUP
        && (now.saturating_duration_since(game.mapped) <= STARTUP || console.covered == Some(game.view))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Console { game: View, console: View },
    Return { game: View },
    RefocusGame { game: View },
    XwaylandGame { game: View },
    SteamHandoffGame { game: View },
}

impl Reason {
    fn game(self) -> View {
        match self {
            Self::Console { game, .. }
            | Self::Return { game }
            | Self::RefocusGame { game }
            | Self::XwaylandGame { game }
            | Self::SteamHandoffGame { game } => game,
        }
    }
}

pub(super) struct Watch<F> {
    launcher: u32,
    identify: F,
    mapped: HashMap<u64, Mapped>,
    returning: Option<View>,
    launcher_focused: bool,
    last_steam_handoff: Option<View>,
    // Test-only seam: parking needs a live cgroup on Linux. The IPC flow
    // tests inject a lease so the event loop and restore policy can run
    // without systemd or compositor access.
    #[cfg(test)]
    pub(crate) pin_override: Option<Box<dyn Fn(split::Pair) -> Option<split::Lease>>>,
    #[cfg(test)]
    pub fixture_launcher: bool,
}

impl<F: Fn(u32) -> Option<Process>> Watch<F> {
    pub(super) fn new(launcher: u32, identify: F) -> Self {
        Self {
            launcher,
            identify,
            mapped: HashMap::new(),
            returning: None,
            launcher_focused: false,
            last_steam_handoff: None,
            #[cfg(test)]
            pin_override: None,
            #[cfg(test)]
            fixture_launcher: false,
        }
    }

    // Reconcile observations after an event-socket gap. A tree is NOT a new
    // mapping: never synthesize startup corrections or infer historical
    // fullscreen from window geometry. Carry history only for the exact
    // container and still-identical cgroup/process generation.
    pub(super) fn seed_reconnect(&mut self, tree: &Value, now: Instant) {
        let old = std::mem::take(&mut self.mapped);
        self.returning = None;
        self.launcher_focused = false;
        self.last_steam_handoff = None;
        visit_scene(tree, None, &mut |_, node| {
            let Some(view) = View::from(node) else { return };
            if view.pid == self.launcher {
                self.launcher_focused |= node["app_id"] == self.launcher_app_id()
                    && node["shell"] == "xdg_shell" && node["focused"] == true;
                return;
            }
            if self.mapped.len() >= MAX_WINDOWS || !matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland")) {
                return;
            }
            let Some(process) = (self.identify)(view.pid) else { return };
            let fullscreen = node["fullscreen_mode"] == 1;
            let known = old.get(&view.id).filter(|w| w.view == view && w.process == process);
            self.mapped.insert(view.id, Mapped {
                view, process, mapped: known.map_or(now, |w| w.mapped),
                fullscreen, ever_fullscreen: fullscreen || known.is_some_and(|w| w.ever_fullscreen),
                covered: None, corrected: true, split_spent: true, xwayland_promoted: true,
            });
        });
    }

    pub(super) fn has_mapped_games(&self) -> bool {
        !self.mapped.is_empty()
    }

    /// Only a new mapping or a fullscreen transition during that mapping's
    /// bounded startup may initiate a console correction. Focus changes can
    /// revoke a pending repair but must never trigger one.
    pub(super) fn event(&mut self, event: &Value, now: Instant) -> Option<Reason> {
        let window = &event["container"];
        let view = View::from(window)?;
        let change = event["change"].as_str()?;
        if matches!(change, "new" | "close") {
            self.returning = None;
        }
        if view.pid == self.launcher {
            if change == "focus" {
                // The launcher took focus during IPC debounce. A later
                // game focus is not permission to replay an old correction.
                self.returning = None;
                self.launcher_focused = true;
                for w in self.mapped.values_mut() {
                    w.covered = None;
                    w.split_spent = true;
                    w.corrected |= w.process.console;
                    w.xwayland_promoted = true;
                }
            }
            return None;
        }
        match change {
            "new" => {
                self.mapped.remove(&view.id);
                if self.mapped.len() >= MAX_WINDOWS {
                    return None;
                }
                let Some(process) = (self.identify)(view.pid) else {
                    if window["shell"] == "xwayland"
                        && window["fullscreen_mode"] != 1
                        && self.last_steam_handoff != Some(view)
                        && is_steam_handoff_class(window)
                        && !is_placeholder_surface(window)
                    {
                        return Some(Reason::SteamHandoffGame { game: view });
                    }
                    return None;
                };
                let is_fullscreen = window["fullscreen_mode"] == 1;
                if is_fullscreen {
                    self.launcher_focused = false;
                }
                let covered = self
                    .mapped
                    .values()
                    .find(|w| w.fullscreen && !w.process.console && w.process.scope == process.scope)
                    .map(|w| w.view);
                self.mapped.insert(
                    view.id,
                    Mapped {
                        view,
                        process,
                        mapped: now,
                        fullscreen: is_fullscreen,
                        ever_fullscreen: is_fullscreen,
                        covered,
                        corrected: false,
                        split_spent: false,
                        xwayland_promoted: is_fullscreen,
                    },
                );
                if !is_fullscreen
                    && self.mapped.len() == 1
                    && window["shell"] == "xwayland"
                    && let Some(only) = self.mapped.get(&view.id)
                    && !only.process.console
                {
                    return Some(Reason::XwaylandGame { game: view });
                }
            }
            "floating" => {
                if self.mapped.len() == 1
                    && window["shell"] == "xwayland"
                    && let Some(only) = self.mapped.get(&view.id).filter(|w| w.view == view)
                    && !only.process.console
                    && !only.fullscreen
                    && !only.xwayland_promoted
                    && now.saturating_duration_since(only.mapped) <= STARTUP
                {
                    return Some(Reason::XwaylandGame { game: view });
                }
                if self.mapped.is_empty()
                    && self.last_steam_handoff != Some(view)
                    && window["shell"] == "xwayland"
                    && window["fullscreen_mode"] != 1
                    && is_steam_handoff_class(window)
                    && !is_placeholder_surface(window)
                {
                    return Some(Reason::SteamHandoffGame { game: view });
                }
                return None;
            }
            "title" => {
                if self.mapped.is_empty()
                    && self.last_steam_handoff != Some(view)
                    && window["shell"] == "xwayland"
                    && window["fullscreen_mode"] == 0
                    && is_steam_handoff_class(window)
                    && !is_placeholder_surface(window)
                {
                    return Some(Reason::SteamHandoffGame { game: view });
                }
                return None;
            }
            "focus" => {
                let is_console = self
                    .mapped
                    .get(&view.id)
                    .is_some_and(|w| w.view == view && w.process.console);
                if is_console || is_transient_or_placeholder_focus(window) {
                    // Preserve `launcher_focused` across transient/console/1x1
                    // focus bounces so the real game window still restores
                    // fullscreen when it receives focus right after.
                    return None;
                }
                let from_launcher = std::mem::take(&mut self.launcher_focused);
                if from_launcher && window["fullscreen_mode"] == 0 {
                    if let Some(w) = self.mapped.get_mut(&view.id).filter(|w| w.view == view)
                        && !w.process.console
                        && w.ever_fullscreen
                    {
                        w.fullscreen = false;
                        return Some(Reason::RefocusGame { game: view });
                    }
                    if self.mapped.is_empty()
                        && self.last_steam_handoff == Some(view)
                        && window["shell"] == "xwayland"
                        && is_steam_handoff_class(window)
                        && !is_placeholder_surface(window)
                    {
                        return Some(Reason::SteamHandoffGame { game: view });
                    }
                }
                return None;
            }
            "fullscreen_mode" => {
                let previous = self.mapped.get_mut(&view.id).filter(|w| w.view == view)?;
                if window["fullscreen_mode"] == 1 {
                    previous.fullscreen = true;
                    previous.ever_fullscreen = true;
                    previous.xwayland_promoted = true;
                    self.launcher_focused = false;
                    self.returning = None;
                    // Once the interrupted game has recovered, closing its
                    // old companion must not undo a later user resize.
                    for other in self.mapped.values_mut().filter(|w| w.covered == Some(view)) {
                        other.covered = None;
                        other.corrected = true;
                    }
                    return None;
                }
                previous.fullscreen = false;
                if window["fullscreen_mode"] != 0 {
                    return None;
                }
            }
            "close" => {
                if self.last_steam_handoff == Some(view) {
                    self.last_steam_handoff = None;
                }
                let old = self.mapped.remove(&view.id).filter(|w| w.view == view)?;
                let mut rest = self.mapped.values();
                let game = rest.next()?;
                if rest.next().is_some()
                    || game.process.console
                    || old.covered != Some(game.view)
                    || game.process.scope != old.process.scope
                {
                    return None;
                }
                self.returning = Some(game.view);
                return Some(Reason::Return { game: game.view });
            }
            _ => return None,
        }
        let mut it = self.mapped.values();
        let (a, b) = (it.next()?, it.next()?);
        if it.next().is_some() {
            return None;
        }
        let (game, console) = if a.process.console { (b, a) } else { (a, b) };
        if game.process.console
            || !console.process.console
            || console.corrected
            || game.view.pid == console.view.pid
            || game.process.scope != console.process.scope
            || !recent(game, console, now)
        {
            return None;
        }
        Some(Reason::Console {
            game: game.view,
            console: console.view,
        })
    }

    fn still_owned(&self, view: View) -> Option<&Mapped> {
        let w = self.mapped.get(&view.id)?;
        (w.view == view && (self.identify)(view.pid)? == w.process).then_some(w)
    }

    /// Validate the scene after the compositor has committed initial
    /// window sizing. Never promote a floating surface, transient, secondary
    /// workspace or unknown window. The stock policy remains in those cases.
    pub(super) fn select(&self, root: &Value, reason: Reason, now: Instant) -> Option<View> {
        if let Reason::RefocusGame { game } = reason {
            return self.select_refocus_game(root, game);
        }
        if let Reason::XwaylandGame { game } = reason {
            return self.select_xwayland_game(root, game);
        }
        if let Reason::SteamHandoffGame { game } = reason {
            return self.select_steam_handoff_game(root, game);
        }
        let game = reason.game();
        let main = self.still_owned(game)?;
        let console = match reason {
            Reason::Console { console, .. } => {
                let helper = self.still_owned(console)?;
                if helper.corrected || !recent(main, helper, now) {
                    return None;
                }
                Some(console)
            }
            Reason::Return { .. } if self.returning == Some(game) => None,
            Reason::Return { .. }
            | Reason::RefocusGame { .. }
            | Reason::XwaylandGame { .. }
            | Reason::SteamHandoffGame { .. } => return None,
        };
        let mut views = Vec::new();
        scene(root, None, &mut views)?;
        if views.len() != 2 + usize::from(console.is_some()) {
            return None;
        }
        let (workspace, _) = *views.first()?;
        let output = workspace["output"].as_str()?;
        if !matches!(output, "DSI-1" | "HEADLESS-1") || size(&workspace["rect"])? != (1920, 1080) {
            return None;
        }
        let mut launcher = false;
        let mut target = None;
        let mut helper = None;
        let mut focused = None;
        for (ws, view) in views {
            if !std::ptr::eq(ws, workspace) || !eligible(view) {
                return None;
            }
            let key = View::from(view)?;
            if view["focused"].as_bool()? && (view["visible"] != true || focused.replace(key).is_some()) {
                return None;
            }
            if key.pid == self.launcher && !launcher && view["shell"] == "xdg_shell" && view["app_id"] == self.launcher_app_id() {
                if view["fullscreen_mode"] != 0 {
                    return None;
                }
                launcher = true;
            } else if key == game && target.is_none() {
                target = Some(view);
            } else if Some(key) == console && helper.is_none() {
                helper = Some(view);
            } else {
                return None;
            }
        }
        let target = target?;
        if !launcher || target["fullscreen_mode"] != 0 || size(&target["geometry"])? != (1920, 1080) {
            return None;
        }
        if let Some(aux) = helper {
            let (w, h) = size(&aux["geometry"])?;
            if w >= 1920 || h >= 1080 || (focused? != game && focused != console) {
                return None;
            }
        } else if focused? != game || console.is_some() {
            return None;
        }
        Some(game)
    }

    /// Restore fullscreen when switching focus back from Aurora to a running
    /// game window that was tiled half-screen alongside the launcher.
    fn select_refocus_game(&self, root: &Value, game: View) -> Option<View> {
        let main = self.still_owned(game)?;
        if main.process.console || !main.ever_fullscreen {
            return None;
        }
        let mut workspace = None;
        visit_scene(root, None, &mut |ws, node| {
            if View::from(node) == Some(game) { workspace = ws; }
        });
        let workspace = workspace?;
        let output = workspace["output"].as_str()?;
        if !matches!(output, "DSI-1" | "HEADLESS-1") || size(&workspace["rect"])? != (1920, 1080) {
            return None;
        }
        // Only the game workspace participates in the correction. Foreign
        // views on another workspace do not turn a verified Home->game visit
        // into a different action; unknown co-resident windows still veto it.
        let mut views = Vec::new();
        scene_all(workspace, None, &mut views)?;
        let mut launcher = false;
        let mut target = None;
        let mut focused = None;
        for (_, view) in views {
            let key = View::from(view)?;
            if view["focused"].as_bool()? && (view["visible"] != true || focused.replace(key).is_some()) {
                return None;
            }
            if key.pid == self.launcher && !launcher && eligible_known_launcher(view)
                && view["shell"] == "xdg_shell" && view["app_id"] == self.launcher_app_id()
            {
                // Sway can still report workspace fullscreen on unfocused Home
                // for one tree after focus moved. The game itself must be focused.
                launcher = true;
            } else if key == game && target.is_none()
                && (eligible_known_game(view) || eligible_known_xwayland_game(view))
            {
                target = Some(view);
            } else if !is_harmless_refocus_companion(self, view, key, &main.process.scope) {
                return None;
            }
        }
        let target = target?;
        if focused != Some(game) || target["fullscreen_mode"] != 0 || is_placeholder_surface(target) {
            return None;
        }
        Some(game)
    }

    pub(super) fn refocus_confirmed(&self, tree: &Value, game: View) -> bool {
        if self.still_owned(game).is_none() { return false; }
        let mut confirmed = false;
        visit_scene(tree, None, &mut |_, node| {
            if View::from(node) == Some(game) && node["focused"] == true
                && node["visible"] == true && node["fullscreen_mode"] == 1
            {
                confirmed = true;
            }
        });
        confirmed
    }

    /// Promote an unambiguous sole full-output XWayland Proton/Wine game window
    /// (including fixed-size floating_con or post-D04 tiled windows) to
    /// borderless fullscreen. Never promotes 1x1 placeholders (D04), dialogs,
    /// console helpers, or multi-window launchers.
    fn select_xwayland_game(&self, root: &Value, game: View) -> Option<View> {
        let main = self.still_owned(game)?;
        if main.process.console || main.xwayland_promoted || self.mapped.len() != 1 {
            return None;
        }
        let mut views = Vec::new();
        scene_all(root, None, &mut views)?;
        if views.len() != 2 {
            return None;
        }
        let (workspace, _) = *views.first()?;
        let output = workspace["output"].as_str()?;
        if !matches!(output, "DSI-1" | "HEADLESS-1") || size(&workspace["rect"])? != (1920, 1080) {
            return None;
        }
        let mut launcher = false;
        let mut target = None;
        let mut focused = None;
        for (ws, view) in views {
            if !std::ptr::eq(ws, workspace) {
                return None;
            }
            let key = View::from(view)?;
            if view["focused"].as_bool()? && (view["visible"] != true || focused.replace(key).is_some()) {
                return None;
            }
            if key.pid == self.launcher
                && !launcher
                && eligible(view)
                && view["shell"] == "xdg_shell"
                && view["app_id"] == self.launcher_app_id()
            {
                if view["fullscreen_mode"] != 0 {
                    return None;
                }
                launcher = true;
            } else if key == game && target.is_none() && eligible_xwayland_game(view) {
                target = Some(view);
            } else {
                return None;
            }
        }
        let target = target?;
        if !launcher
            || focused != Some(game)
            || target["fullscreen_mode"] != 0
            || is_placeholder_surface(target)
            || !is_promotable_game_surface(target)
        {
            return None;
        }
        Some(game)
    }

    /// Promote a real (non-placeholder) XWayland game window launched via
    /// approved official Steam handoff (`steam_app_<appid>`) to borderless
    /// fullscreen even when Aurora itself is currently fullscreen.
    fn select_steam_handoff_game(&self, root: &Value, game: View) -> Option<View> {
        if !self.mapped.is_empty() {
            return None;
        }
        let mut views = Vec::new();
        scene_all(root, None, &mut views)?;
        if views.len() != 2 {
            return None;
        }
        let (workspace, _) = *views.first()?;
        let output = workspace["output"].as_str()?;
        if !matches!(output, "DSI-1" | "HEADLESS-1") || size(&workspace["rect"])? != (1920, 1080) {
            return None;
        }
        let mut launcher = false;
        let mut target = None;
        for (ws, view) in views {
            if !std::ptr::eq(ws, workspace) {
                return None;
            }
            let key = View::from(view)?;
            if key.pid == self.launcher
                && !launcher
                && eligible(view)
                && view["shell"] == "xdg_shell"
                && view["app_id"] == self.launcher_app_id()
            {
                launcher = true;
            } else if key == game
                && target.is_none()
                && eligible_xwayland_game(view)
                && is_steam_handoff_class(view)
                && !is_placeholder_surface(view)
            {
                target = Some(view);
            } else {
                return None;
            }
        }
        let target = target?;
        if !launcher || target["fullscreen_mode"] != 0 {
            return None;
        }
        Some(game)
    }

    pub(super) fn launcher_app_id(&self) -> &'static str {
        #[cfg(test)]
        if self.fixture_launcher {
            return "org.aurora.Odin3Present";
        }
        "SteamInRust"
    }

    pub(super) fn consume(&mut self, reason: Reason) {
        self.returning = None;
        match reason {
            Reason::Console { console, .. } => {
                if let Some(w) = self.mapped.get_mut(&console.id) {
                    w.corrected = true;
                }
            }
            Reason::XwaylandGame { game } => {
                if let Some(w) = self.mapped.get_mut(&game.id) {
                    w.xwayland_promoted = true;
                }
            }
            Reason::SteamHandoffGame { game } => {
                self.last_steam_handoff = Some(game);
            }
            Reason::Return { .. } | Reason::RefocusGame { .. } => {}
        }
    }
}

fn size(value: &Value) -> Option<(u64, u64)> {
    Some((
        value["width"].as_u64().filter(|&n| n > 0)?,
        value["height"].as_u64().filter(|&n| n > 0)?,
    ))
}

fn eligible_inner(v: &Value, allow_urgent: bool) -> bool {
    if v["type"] != "con"
        || v["sticky"] == true
        || (!allow_urgent && v["urgent"] == true)
        || !matches!(v["fullscreen_mode"].as_u64(), Some(0 | 1))
    {
        return false;
    }
    match v["shell"].as_str() {
        Some("xdg_shell") => true,
        Some("xwayland") => {
            let p = &v["window_properties"];
            p.is_object()
                && p.get("transient_for").is_some_and(Value::is_null)
                && p["window_role"].is_null()
                && (p["window_type"].is_null() || p["window_type"] == "normal")
        }
        _ => false,
    }
}

fn eligible(v: &Value) -> bool {
    eligible_inner(v, false)
}

/// Restoring an already-identified launcher window must not be blocked if Sway
/// or an attention hint marked it `urgent=true` while hidden.
fn eligible_known_launcher(v: &Value) -> bool {
    eligible_inner(v, true)
}

/// Refocusing an already-tracked game window must not be blocked if XWayland or
/// Proton set `_NET_WM_STATE_DEMANDS_ATTENTION` (`urgent=true`) while backgrounded.
fn eligible_known_game(v: &Value) -> bool {
    eligible_inner(v, true)
}

fn is_transient_or_placeholder_focus(v: &Value) -> bool {
    if is_placeholder_surface(v) {
        return true;
    }
    let p = &v["window_properties"];
    p.is_object()
        && (p["transient_for"].as_u64().is_some()
            || matches!(p["window_type"].as_str(), Some("dialog" | "splash" | "utility" | "notification")))
}

fn is_harmless_refocus_companion<F: Fn(u32) -> Option<Process>>(
    watch: &Watch<F>,
    view: &Value,
    key: View,
    game_scope: &str,
) -> bool {
    if view["fullscreen_mode"] != 0 {
        return false;
    }
    if is_placeholder_surface(view) {
        return true;
    }
    watch
        .still_owned(key)
        .is_some_and(|w| w.process.console && w.process.scope == game_scope)
}

fn raw_size(value: &Value) -> Option<(u64, u64)> {
    Some((value["width"].as_u64()?, value["height"].as_u64()?))
}

fn is_placeholder_surface(v: &Value) -> bool {
    if let Some((w, h)) = raw_size(&v["rect"])
        && (w <= 1 || h <= 1)
    {
        return true;
    }
    if let Some((w, h)) = raw_size(&v["geometry"])
        && (w > 0 || h > 0)
        && (w <= 1 || h <= 1)
    {
        return true;
    }
    false
}

fn is_full_output_surface(v: &Value) -> bool {
    ["geometry", "rect"]
        .iter()
        .any(|field| size(&v[field]).is_some_and(|(w, h)| w == 1920 && (1000..=1080).contains(&h)))
}

fn is_promotable_game_surface(v: &Value) -> bool {
    if is_full_output_surface(v) {
        return true;
    }
    // Accept standard landscape game window sizes (e.g. 1280x720, 1280x800,
    // 1600x900) while continuing to reject small launchers, dialogs, and splashes.
    let candidate = size(&v["geometry"]).or_else(|| size(&v["rect"]));
    candidate.is_some_and(|(w, h)| w >= 960 && h >= 540 && w >= h)
}

fn is_steam_handoff_class(v: &Value) -> bool {
    let Some(class) = v["window_properties"]["class"].as_str() else {
        return false;
    };
    let Some(id) = class.strip_prefix("steam_app_") else {
        return false;
    };
    !id.is_empty() && id != "0" && id.bytes().all(|b| b.is_ascii_digit())
}

fn eligible_xwayland_game_inner(v: &Value, allow_urgent: bool) -> bool {
    if !matches!(v["type"].as_str(), Some("con" | "floating_con"))
        || v["sticky"] == true
        || (!allow_urgent && v["urgent"] == true)
        || v["fullscreen_mode"] != 0
        || v["shell"] != "xwayland"
    {
        return false;
    }
    let p = &v["window_properties"];
    p.is_object()
        && p["transient_for"].is_null()
        && (p["window_role"].is_null() || p["window_role"] == ""
            || (allow_urgent && p["window_role"].as_str().is_some_and(|role| {
                let role = role.to_ascii_lowercase();
                let normal = p["window_type"] == "normal" || (p["window_type"].is_null() && matches!(
                    role.as_str(), "main" | "mainwindow" | "main-window" | "toplevel" | "game" | "game-window"
                ));
                normal && !matches!(role.as_str(),
                    "dialog" | "popup" | "pop-up" | "splash" | "utility" | "notification" | "tooltip" | "menu")
            })))
        && (p["window_type"].is_null() || p["window_type"] == "normal")
}

fn eligible_xwayland_game(v: &Value) -> bool {
    eligible_xwayland_game_inner(v, false)
}

fn eligible_known_xwayland_game(v: &Value) -> bool {
    eligible_xwayland_game_inner(v, true)
}

// Unlike scene_all's intentionally small local ambiguity cap, discovery may
// traverse unrelated workspaces. Never count their clients as co-residents.
fn visit_scene<'a>(
    node: &'a Value, ws: Option<&'a Value>, visit: &mut impl FnMut(Option<&'a Value>, &'a Value),
) {
    let ws = if node["type"] == "workspace" { Some(node) } else { ws };
    if node["pid"].is_u64() || node["shell"].is_string() || node["window"].is_number() {
        visit(ws, node);
    }
    for list in ["nodes", "floating_nodes"] {
        for child in node[list].as_array().into_iter().flatten() {
            visit_scene(child, ws, visit);
        }
    }
}

fn scene_all<'a>(v: &'a Value, mut workspace: Option<&'a Value>, found: &mut Vec<(&'a Value, &'a Value)>) -> Option<()> {
    if v["type"] == "workspace" {
        workspace = Some(v);
    }
    if !v["pid"].is_null() || v["shell"].is_string() || v["window"].is_number() {
        if found.len() >= 4 {
            return None;
        }
        found.push((workspace?, v));
    }
    for list in ["nodes", "floating_nodes"] {
        for child in v[list].as_array().into_iter().flatten() {
            scene_all(child, workspace, found)?;
        }
    }
    Some(())
}

fn scene<'a>(v: &'a Value, mut workspace: Option<&'a Value>, found: &mut Vec<(&'a Value, &'a Value)>) -> Option<()> {
    if v["type"] == "workspace" {
        workspace = Some(v)
    }
    if !v["floating_nodes"].as_array().is_none_or(Vec::is_empty) {
        return None;
    }
    if !v["pid"].is_null() || v["shell"].is_string() || v["window"].is_number() {
        if found.len() >= 3 {
            return None;
        }
        found.push((workspace?, v));
    }
    for child in v["nodes"].as_array().into_iter().flatten() {
        scene(child, workspace, found)?
    }
    Some(())
}

#[cfg(any(test, target_os = "linux"))]
#[path = "focus/split.rs"]
pub(super) mod split;

/// Match a unique live game view independently of tree order, visibility,
/// and fullscreen state. Native Wayland apps need not advertise a Steam ID:
/// their surface PID can identify the exact Aurora launch scope instead.
fn find_game_focus_view(
    tree: &Value,
    launcher_pid: u32,
    app_id: Option<u32>,
    mut identify: impl FnMut(u32) -> Option<Process>,
) -> Option<View> {
    if tree["type"] != "root" || !tree["nodes"].is_array() {
        return None;
    }
    let app_id = app_id.filter(|&id| id != 0);
    let wanted_scope = app_id.map(|id| format!("app-aurora-game{id}-{launcher_pid}.scope"));
    let wanted_label = app_id.map(|id| format!("steam_app_{id}"));
    let mut nodes = vec![tree];
    let mut processes = HashMap::new();
    let mut candidates = 0;
    let mut found = None;
    while let Some(node) = nodes.pop() {
        for key in ["nodes", "floating_nodes"] {
            nodes.extend(node[key].as_array().into_iter().flatten());
        }
        if !matches!(node["type"].as_str(), Some("con" | "floating_con"))
            || node["app_id"] == "SteamInRust"
            || node["sticky"] == true
            || is_transient_or_placeholder_focus(node)
        {
            continue;
        }
        let label = match node["shell"].as_str() {
            Some("xdg_shell") => node["app_id"].as_str(),
            Some("xwayland") => node["window_properties"]["class"].as_str(),
            _ => continue,
        };
        let Some(view) = View::from(node).filter(|view| view.pid != launcher_pid) else {
            continue;
        };
        candidates += 1;
        if candidates > MAX_WINDOWS {
            return None;
        }
        let Some(process) = processes.entry(view.pid).or_insert_with(|| identify(view.pid)).as_ref() else {
            continue;
        };
        if process.console {
            continue;
        }
        let matches_game = if process.scope.is_empty() {
            // Official Steam handoff can be outside Aurora's launch scope.
            wanted_label.as_deref().is_some_and(|wanted| label == Some(wanted))
        } else {
            // A different known launch is not a match even if it claims the same label.
            wanted_scope.as_deref().is_none_or(|wanted| process.scope.rsplit('/').next() == Some(wanted))
        };
        if matches_game && found.replace(view).is_some() {
            return None;
        }
    }
    found
}

const FOCUS_RUN_COMMAND: u32 = 0;
const FOCUS_GET_TREE: u32 = 4;

fn restore_game_focus(
    launcher_pid: u32,
    app_id: Option<u32>,
    identify: impl FnMut(u32) -> Option<Process>,
    mut request: impl FnMut(u32, &[u8]) -> Option<Value>,
) -> bool {
    let Some(tree) = request(FOCUS_GET_TREE, &[]) else {
        return false;
    };
    let Some(view) = find_game_focus_view(&tree, launcher_pid, app_id, identify) else {
        return false;
    };
    let command = format!("[con_id={} pid={}] focus", view.id, view.pid);
    request(FOCUS_RUN_COMMAND, command.as_bytes()).is_some_and(|reply| reply[0]["success"] == true)
}

/// Restore the unique Sway game view using its numeric container and PID.
/// An unverified or ambiguous scene must not issue a focus command.
#[cfg(target_os = "linux")]
pub(crate) fn restore_game_focus_via_sway(app_id: Option<u32>) -> bool {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    const MAGIC: &[u8; 6] = b"i3-ipc";

    let Ok(sock_path) = std::env::var("SWAYSOCK") else {
        return false;
    };
    if sock_path.is_empty() {
        return false;
    }
    let Ok(mut stream) = UnixStream::connect(&sock_path) else {
        return false;
    };
    let timeout = Some(Duration::from_millis(250));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let request = |kind: u32, payload: &[u8]| -> Option<Value> {
        let mut hdr = [0u8; 14];
        hdr[..6].copy_from_slice(MAGIC);
        hdr[6..10].copy_from_slice(&(payload.len() as u32).to_ne_bytes());
        hdr[10..14].copy_from_slice(&kind.to_ne_bytes());
        stream.write_all(&hdr).ok()?;
        if !payload.is_empty() {
            stream.write_all(payload).ok()?;
        }
        stream.flush().ok()?;
        let mut rhdr = [0u8; 14];
        stream.read_exact(&mut rhdr).ok()?;
        if &rhdr[..6] != MAGIC || u32::from_ne_bytes(rhdr[10..14].try_into().ok()?) != kind {
            return None;
        }
        let len = u32::from_ne_bytes(rhdr[6..10].try_into().ok()?) as usize;
        if len > 2 * 1024 * 1024 {
            return None;
        }
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    };

    let launcher = std::process::id();
    restore_game_focus(launcher, app_id, |pid| {
        // Reuse the live same-UID PID/start-time checks. Empty scope means
        // only an exact application label can prove the window identity.
        identify(pid, launcher, |group, _| focus_restore_scope(group, launcher).map(str::to_owned))
    }, request)
}

#[cfg(test)]
#[path = "focus/tests.rs"]
mod tests;

#[cfg(test)]
mod robustness_tests {
    use super::*;
    use serde_json::json;

    const APP: u32 = 57;
    const LAUNCHER: View = View { id: 7, pid: APP };
    const GAME: View = View { id: 216, pid: 201 };

    fn game_process(pid: u32) -> Option<Process> {
        (pid == GAME.pid).then(|| Process {
            scope: "app.slice/app-aurora-game42-57.scope".to_string(),
            started: pid as u64,
            console: false,
        })
    }

    #[test]
    fn rapid_launch_overlay_resume_and_sigkill_tracks_foreground_state() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, game_process);

        // Rapid launch where Sway already applied fullscreen_mode=1 on "new".
        let new_fs = json!({
            "change": "new",
            "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 1}
        });
        assert_eq!(watch.event(&new_fs, now), None);
        assert!(watch.has_mapped_games());

        // Overlay opens -> launcher gains focus.
        let focus_launcher = json!({
            "change": "focus",
            "container": {"id": LAUNCHER.id, "pid": LAUNCHER.pid, "fullscreen_mode": 0}
        });
        assert_eq!(watch.event(&focus_launcher, now), None);

        // Resume game -> RefocusGame triggers once; duplicate focus is ignored.
        let focus_game = json!({
            "change": "focus",
            "container": {"id": GAME.id, "pid": GAME.pid, "fullscreen_mode": 0}
        });
        assert_eq!(watch.event(&focus_game, now), Some(Reason::RefocusGame { game: GAME }));
        assert_eq!(watch.event(&focus_game, now), None);

        // Game exits abruptly (SIGKILL): mapped table drains cleanly.
        let close_game = json!({
            "change": "close",
            "container": {"id": GAME.id, "pid": GAME.pid, "fullscreen_mode": 0}
        });
        assert_eq!(watch.event(&close_game, now), None);
        assert!(!watch.has_mapped_games());
    }

    #[test]
    fn steam_handoff_deduplicates_title_and_floating_bursts_and_recovers_on_refocus() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, |_| None);
        let handoff_event = |change: &str, mode: u8| {
            json!({
                "change": change,
                "container": {
                    "id": GAME.id,
                    "pid": GAME.pid,
                    "shell": "xwayland",
                    "fullscreen_mode": mode,
                    "window_properties": {"class": "steam_app_553420"},
                    "rect": {"width": 1920, "height": 1080},
                    "geometry": {"width": 1920, "height": 1080}
                }
            })
        };

        // Initial promotion triggers once.
        let reason = Reason::SteamHandoffGame { game: GAME };
        assert_eq!(watch.event(&handoff_event("new", 0), now), Some(reason));
        watch.consume(reason);

        // Subsequent title/floating bursts must not flood IPC.
        assert_eq!(watch.event(&handoff_event("title", 0), now), None);
        assert_eq!(watch.event(&handoff_event("floating", 0), now), None);

        // Switching to Aurora and back to the handoff game re-triggers promotion once.
        let focus_launcher = json!({
            "change": "focus",
            "container": {"id": LAUNCHER.id, "pid": LAUNCHER.pid, "fullscreen_mode": 0}
        });
        assert_eq!(watch.event(&focus_launcher, now), None);
        assert_eq!(watch.event(&handoff_event("focus", 0), now), Some(reason));
        assert_eq!(watch.event(&handoff_event("focus", 0), now), None);

        // Closing clears handoff state so a fresh launch can promote again.
        assert_eq!(watch.event(&handoff_event("close", 0), now), None);
        assert_eq!(watch.event(&handoff_event("new", 0), now), Some(reason));
    }

    #[test]
    fn xwayland_720p_and_800p_floating_games_promote_while_placeholders_dialogs_and_splashes_reject() {
        let now = Instant::now();
        let launcher_node = json!({
            "pid": APP, "id": LAUNCHER.id, "type": "con", "app_id": "SteamInRust",
            "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0
        });
        let make_tree = |rect: (u32, u32), geom: (u32, u32), window_type: &str| {
            json!({
                "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
                "nodes": [launcher_node.clone()],
                "floating_nodes": [{
                    "pid": GAME.pid, "id": GAME.id, "type": "floating_con",
                    "shell": "xwayland", "focused": true, "visible": true, "fullscreen_mode": 0,
                    "window_properties": {
                        "class": "steam_app_553420",
                        "instance": "steam_app_553420",
                        "transient_for": null,
                        "window_role": "",
                        "window_type": window_type
                    },
                    "rect": {"width": rect.0, "height": rect.1},
                    "geometry": {"width": geom.0, "height": geom.1}
                }]
            })
        };

        let mut watch = Watch::new(APP, game_process);
        let new_xw = json!({
            "change": "new",
            "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 0}
        });
        let why = watch.event(&new_xw, now).unwrap();
        assert_eq!(why, Reason::XwaylandGame { game: GAME });

        // Standard landscape Proton game resolutions promote cleanly.
        for (w, h) in [(1280, 720), (1280, 800), (1600, 900), (1920, 1080)] {
            let t = make_tree((w, h), (w, h), "normal");
            assert_eq!(watch.select(&t, why, now), Some(GAME), "expected {w}x{h} to promote");
        }

        // 1x1 placeholder, 400x300 dialog, and 640x400 splash remain rejected.
        assert_eq!(watch.select(&make_tree((1, 1), (1, 1), "normal"), why, now), None);
        assert_eq!(watch.select(&make_tree((400, 300), (400, 300), "dialog"), why, now), None);
        assert_eq!(watch.select(&make_tree((400, 300), (400, 300), "normal"), why, now), None);
        assert_eq!(watch.select(&make_tree((640, 400), (640, 400), "normal"), why, now), None);
        assert_eq!(watch.select(&make_tree((1280, 720), (1280, 720), "splash"), why, now), None);
    }

    #[test]
    fn select_refocus_game_succeeds_for_floating_xwayland_game() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, game_process);

        let new_fs = json!({
            "change": "new",
            "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 1}
        });
        assert_eq!(watch.event(&new_fs, now), None);

        // User opens Aurora -> launcher gets focus, game drops out of fullscreen.
        let focus_launcher = json!({
            "change": "focus",
            "container": {"id": LAUNCHER.id, "pid": LAUNCHER.pid, "fullscreen_mode": 0}
        });
        assert_eq!(watch.event(&focus_launcher, now), None);

        // User returns focus to the floating XWayland game.
        let focus_game = json!({
            "change": "focus",
            "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 0}
        });
        let why = watch.event(&focus_game, now).unwrap();
        assert_eq!(why, Reason::RefocusGame { game: GAME });

        let floating_tree = json!({
            "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
            "nodes": [{
                "pid": APP, "id": LAUNCHER.id, "type": "con", "app_id": "SteamInRust",
                "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0
            }],
            "floating_nodes": [{
                "pid": GAME.pid, "id": GAME.id, "type": "floating_con",
                "shell": "xwayland", "focused": true, "visible": true, "fullscreen_mode": 0,
                "window_properties": {
                    "class": "steam_app_553420",
                    "instance": "steam_app_553420",
                    "transient_for": null,
                    "window_role": "",
                    "window_type": "normal"
                },
                "rect": {"width": 1280, "height": 720},
                "geometry": {"width": 1280, "height": 720}
            }]
        });
        assert_eq!(watch.select(&floating_tree, why, now), Some(GAME));
    }

    #[test]
    fn select_refocus_game_allows_urgent_preserves_launcher_focus_and_tolerates_companions() {
        const CONSOLE: View = View { id: 217, pid: 202 };
        const PLACEHOLDER: View = View { id: 218, pid: 203 };
        let now = Instant::now();
        let mut watch = Watch::new(APP, |pid| {
            if pid == GAME.pid {
                Some(Process {
                    scope: "app.slice/app-aurora-game42-57.scope".to_string(),
                    started: pid as u64,
                    console: false,
                })
            } else if pid == CONSOLE.pid {
                Some(Process {
                    scope: "app.slice/app-aurora-game42-57.scope".to_string(),
                    started: pid as u64,
                    console: true,
                })
            } else {
                None
            }
        });

        // Map game fullscreen + conhost.exe companion.
        assert_eq!(
            watch.event(
                &json!({
                    "change": "new",
                    "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 1}
                }),
                now,
            ),
            None
        );
        let _ = watch.event(
            &json!({
                "change": "new",
                "container": {"id": CONSOLE.id, "pid": CONSOLE.pid, "shell": "xwayland", "fullscreen_mode": 0}
            }),
            now,
        );

        // User opens Aurora -> launcher gains focus.
        assert_eq!(
            watch.event(
                &json!({
                    "change": "focus",
                    "container": {"id": LAUNCHER.id, "pid": LAUNCHER.pid, "fullscreen_mode": 0}
                }),
                now,
            ),
            None
        );

        // Transient 1x1 placeholder and conhost.exe focus bounces must NOT clear launcher_focused.
        assert_eq!(
            watch.event(
                &json!({
                    "change": "focus",
                    "container": {
                        "id": PLACEHOLDER.id, "pid": PLACEHOLDER.pid, "shell": "xwayland",
                        "fullscreen_mode": 0, "rect": {"width": 1, "height": 1}, "geometry": {"width": 1, "height": 1}
                    }
                }),
                now,
            ),
            None
        );
        assert_eq!(
            watch.event(
                &json!({
                    "change": "focus",
                    "container": {"id": CONSOLE.id, "pid": CONSOLE.pid, "shell": "xwayland", "fullscreen_mode": 0}
                }),
                now,
            ),
            None
        );

        // Real game receives focus -> RefocusGame still triggers.
        let why = watch
            .event(
                &json!({
                    "change": "focus",
                    "container": {"id": GAME.id, "pid": GAME.pid, "shell": "xwayland", "fullscreen_mode": 0}
                }),
                now,
            )
            .expect("expected RefocusGame after transient/console bounces");
        assert_eq!(why, Reason::RefocusGame { game: GAME });

        // Scene has urgent=true on the game + 1x1 placeholder + conhost.exe companion.
        let tree_with_companions = json!({
            "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
            "nodes": [
                {
                    "pid": APP, "id": LAUNCHER.id, "type": "con", "app_id": "SteamInRust",
                    "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0
                },
                {
                    "pid": CONSOLE.pid, "id": CONSOLE.id, "type": "con",
                    "shell": "xwayland", "focused": false, "visible": true, "fullscreen_mode": 0,
                    "rect": {"width": 640, "height": 400}, "geometry": {"width": 640, "height": 400}
                }
            ],
            "floating_nodes": [
                {
                    "pid": GAME.pid, "id": GAME.id, "type": "floating_con",
                    "shell": "xwayland", "focused": true, "visible": true, "urgent": true,
                    "fullscreen_mode": 0,
                    "window_properties": {
                        "class": "steam_app_553420",
                        "instance": "steam_app_553420",
                        "transient_for": null,
                        "window_role": "",
                        "window_type": "normal"
                    },
                    "rect": {"width": 1280, "height": 720},
                    "geometry": {"width": 1280, "height": 720}
                },
                {
                    "pid": PLACEHOLDER.pid, "id": PLACEHOLDER.id, "type": "floating_con",
                    "shell": "xwayland", "focused": false, "visible": true, "fullscreen_mode": 0,
                    "rect": {"width": 1, "height": 1}, "geometry": {"width": 1, "height": 1}
                }
            ]
        });
        assert_eq!(watch.select(&tree_with_companions, why, now), Some(GAME));

        // An unrelated third window still rejects refocus.
        let mut with_stranger = tree_with_companions.clone();
        with_stranger["floating_nodes"][1] = json!({
            "pid": 999, "id": 999, "type": "floating_con",
            "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0,
            "rect": {"width": 800, "height": 600}, "geometry": {"width": 800, "height": 600}
        });
        assert_eq!(watch.select(&with_stranger, why, now), None);
    }

    fn restore_trace(
        tree: &Value,
        app_id: Option<u32>,
        identify: impl FnMut(u32) -> Option<Process>,
    ) -> (bool, Vec<(u32, String)>) {
        let mut trace = Vec::new();
        let ok = restore_game_focus(APP, app_id, identify, |kind, payload| {
            trace.push((kind, String::from_utf8(payload.to_vec()).unwrap()));
            match kind {
                FOCUS_GET_TREE => Some(tree.clone()),
                FOCUS_RUN_COMMAND => Some(json!([{"success": true}])),
                _ => panic!("unexpected Sway packet {kind}"),
            }
        });
        (ok, trace)
    }

    #[test]
    fn restore_focus_trace_targets_windowed_native_game_not_unrelated_fullscreen_window() {
        const APP_ID: u32 = 70300;
        let native = json!({
            "id": 201, "pid": 8123, "type": "con", "shell": "xdg_shell",
            "app_id": "VVVVVV", "fullscreen_mode": 0, "focused": false,
            "rect": {"width": 960, "height": 1080}
        });
        let unrelated = json!({
            "id": 900, "pid": 9001, "type": "con", "shell": "xwayland",
            "window_properties": {"class": "steam_app_42"}, "fullscreen_mode": 1, "focused": true,
            "rect": {"width": 1920, "height": 1080}
        });
        let live_process = |pid| match pid {
            8123 => Some(Process::test_game("app.slice/app-aurora-game70300-57.scope", 1)),
            9001 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", 2)),
            _ => None,
        };
        for nodes in [[native.clone(), unrelated.clone()], [unrelated.clone(), native.clone()]] {
            let tree = json!({"type":"root","nodes":[{"type":"workspace","nodes":nodes}]});
            let (ok, trace) = restore_trace(&tree, Some(APP_ID), live_process);
            assert!(ok);
            assert_eq!(trace, [
                (FOCUS_GET_TREE, String::new()),
                (FOCUS_RUN_COMMAND, "[con_id=201 pid=8123] focus".to_owned())
            ]);
        }
        // A second eligible surface from the same process is ambiguous even
        // when one of them is fullscreen or focused.
        let mut twin = native.clone();
        twin["id"] = json!(202);
        twin["fullscreen_mode"] = json!(1);
        twin["focused"] = json!(true);
        let tree = json!({"type":"root","nodes":[native, twin]});
        let (ok, trace) = restore_trace(&tree, Some(APP_ID), live_process);
        assert!(!ok);
        assert_eq!(trace, [(FOCUS_GET_TREE, String::new())]);

        // An exact-looking label is not game ownership if the live PID
        // identifies a different Aurora launch; never focus it on its own.
        let mut mislabeled = unrelated;
        mislabeled["window_properties"]["class"] = json!("steam_app_70300");
        let tree = json!({"type":"root","nodes":[mislabeled]});
        let (ok, trace) = restore_trace(&tree, Some(APP_ID), live_process);
        assert!(!ok);
        assert_eq!(trace, [(FOCUS_GET_TREE, String::new())]);
    }

    #[test]
    fn restore_focus_retains_exact_live_labels_and_rejects_duplicate_labels() {
        let mut game = json!({
            "id": 512, "pid": 201, "type": "con", "shell": "xwayland",
            "window_properties": {"class": "steam_app_553420"}, "fullscreen_mode": 0
        });
        let external_live = |pid| matches!(pid, 201 | 202).then(|| Process::test_game("", 1));
        let mut another = game.clone();
        another["id"] = json!(513);
        another["pid"] = json!(202);
        let tree = json!({"type":"root","nodes":[game.clone(), another]});
        let (ok, trace) = restore_trace(&tree, Some(553420), external_live);
        assert!(!ok);
        assert_eq!(trace, [(FOCUS_GET_TREE, String::new())]);

        game["shell"] = json!("xdg_shell");
        game["app_id"] = json!("steam_app_553420");
        game["window_properties"] = Value::Null;
        let tree = json!({"type":"root","nodes":[game]});
        assert_eq!(
            find_game_focus_view(&tree, APP, Some(553420), external_live),
            Some(View { id: 512, pid: 201 })
        );
        assert_eq!(find_game_focus_view(&tree, APP, Some(553420), |_| None), None);
    }

    #[test]
    fn restore_focus_refuses_same_app_from_another_aurora_but_keeps_exact_external_match() {
        let own = json!({"type":"con","shell":"xdg_shell","id":31,"pid":301,"app_id":"native-fixture"});
        let foreign = json!({"type":"con","shell":"xwayland","id":32,"pid":302,
                             "window_properties":{"class":"steam_app_42"},"fullscreen_mode":1});
        let external = json!({"type":"con","shell":"xwayland","id":33,"pid":303,
                              "window_properties":{"class":"steam_app_42"}});
        for foreign_group in [
            "0::/user.slice/app.slice/app-aurora-game42-75.scope\n",
            "0::/user.slice/app.slice/app-aurora-game42-75.scope/runtime\n",
        ] {
            let identify_fixture = |pid| {
                let raw = match pid {
                    301 => "0::/user.slice/app.slice/app-aurora-game42-57.scope\n",
                    302 => foreign_group,
                    303 => "0::/user.slice/app.slice/app-steam-client.scope\n",
                    _ => return None,
                };
                focus_restore_scope(raw, APP).map(|scope| Process::test_game(scope, u64::from(pid)))
            };
            for (nodes, expected) in [
                (vec![foreign.clone(), own.clone()], Some("[con_id=31 pid=301] focus")),
                (vec![foreign.clone()], None),
                (vec![external.clone(), foreign.clone()], Some("[con_id=33 pid=303] focus")),
                (vec![own.clone(), external.clone()], None),
            ] {
                let tree = json!({"type":"root","nodes":nodes});
                let (ok, trace) = restore_trace(&tree, Some(42), identify_fixture);
                let mut wanted = vec![(FOCUS_GET_TREE, String::new())];
                if let Some(expected) = expected {
                    wanted.push((FOCUS_RUN_COMMAND, expected.to_owned()));
                }
                assert_eq!(ok, expected.is_some());
                assert_eq!(trace, wanted, "{foreign_group}");
            }
        }
    }

    #[test]
    fn restore_focus_does_not_retarget_after_sway_rejects_or_loses_the_command() {
        let tree = json!({
            "type": "root",
            "nodes": [
                {"id": 41, "pid": 401, "type": "con", "shell": "xdg_shell",
                 "app_id": "VVVVVV", "fullscreen_mode": 0},
                {"id": 99, "pid": 999, "type": "con", "shell": "xdg_shell",
                 "app_id": "OtherWindow", "fullscreen_mode": 1}
            ]
        });
        let live_process = |pid| match pid {
            401 => Some(Process::test_game("app.slice/app-aurora-game70300-57.scope", 1)),
            999 => Some(Process::test_game("", 2)),
            _ => None,
        };
        for reply in [Some(json!([{"success": false}])), None, Some(json!({"success": true}))] {
            let mut trace = Vec::new();
            let ok = restore_game_focus(APP, Some(70300), live_process, |kind, payload| {
                trace.push((kind, String::from_utf8(payload.to_vec()).unwrap()));
                match kind {
                    FOCUS_GET_TREE => Some(tree.clone()),
                    FOCUS_RUN_COMMAND => reply.clone(),
                    _ => panic!("unexpected Sway packet {kind}"),
                }
            });
            assert!(!ok);
            assert_eq!(trace, [
                (FOCUS_GET_TREE, String::new()),
                (FOCUS_RUN_COMMAND, "[con_id=41 pid=401] focus".to_owned())
            ]);
        }
    }

    #[test]
    fn find_game_focus_view_selects_running_game_and_skips_launcher_and_placeholders() {
        let tree = json!({
            "type": "root",
            "nodes": [{
                "type": "workspace",
                "nodes": [
                    {
                        "id": 7, "pid": APP, "type": "con", "shell": "xdg_shell",
                        "app_id": "SteamInRust", "fullscreen_mode": 0,
                        "rect": {"width": 1920, "height": 1080}
                    },
                    {
                        "id": 218, "pid": 203, "type": "con", "shell": "xwayland",
                        "window_properties": {"class": "steam_app_553420"},
                        "fullscreen_mode": 0, "rect": {"width": 1, "height": 1}
                    },
                    {
                        "id": 512, "pid": 201, "type": "con", "shell": "xwayland",
                        "fullscreen_mode": 1,
                        "window_properties": {"class": "steam_app_553420"},
                        "rect": {"width": 1920, "height": 1080}
                    }
                ]
            }]
        });
        let scoped = |_| Some(Process::test_game("app.slice/app-aurora-game553420-57.scope", 2));
        let game = Some(View { id: 512, pid: 201 });
        assert_eq!(find_game_focus_view(&tree, APP, Some(553420), scoped), game);
        assert_eq!(find_game_focus_view(&tree, APP, None, scoped), game);
        let external = |_| Some(Process::test_game("", 2));
        assert_eq!(find_game_focus_view(&tree, APP, Some(553420), external), game);
        assert_eq!(find_game_focus_view(&tree, APP, None, external), None);
    }
}
