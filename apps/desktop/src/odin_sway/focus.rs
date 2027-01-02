//! Window presentation inside one verified Aurora launch. Client labels and
//! geometry classify a proven surface; they cannot establish process ownership.
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

const MAX_WINDOWS: usize = 64;
const MAX_SELF_UNSET_REPROMOTES: u8 = 2;
const MAX_FOCUS_PROMOTE_ATTEMPTS: u8 = 2;
const FOCUS_PROMOTE_COOLDOWN: Duration = Duration::from_millis(250);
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

/// One observed 1 -> 0 edge of a known game. The fresh tree must still
/// prove this exact container and process generation before layout may change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StackingDrop {
    pub(super) view: View,
    started: u64,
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
    // Descendant cgroups (e.g. pressure-vessel/bwrap) retain the exact
    // canonical Aurora launch scope. Reject ambiguous or foreign units.
    let mut end = 0;
    let mut root = None;
    for part in path.split('/') {
        end += part.len();
        if part.starts_with("app-aurora-game") {
            if root.is_some() || launch_unit_id(part, launcher).is_none() {
                return None;
            }
            root = Some(&path[..end]);
        } else if root.is_none() && part.ends_with(".scope") {
            return None;
        }
        end += 1;
    }
    root
}

fn launch_unit_id(unit: &str, launcher: u32) -> Option<u32> {
    let (app, owner) = unit.strip_prefix("app-aurora-game")?.strip_suffix(".scope")?.split_once('-')?;
    let id = app.parse::<u32>().ok()?;
    (id != 0 && id.to_string() == app && owner == launcher.to_string()).then_some(id)
}

pub(super) fn in_game_scope(group: &str, app: u32, launcher: u32) -> bool {
    launch_scope(group, launcher).and_then(|root| launch_unit_id(root.rsplit('/').next()?, launcher)) == Some(app)
}

// Keep the full unified path, including any descendant cgroup. The canonical
// launcher scope only establishes ownership; it is not the process's path.
pub(super) fn recording_cgroup(raw: &str, app: u32, launcher: u32) -> Option<&str> {
    if !in_game_scope(raw, app, launcher) { return None; }
    let path = raw.lines().find_map(|line| line.strip_prefix("0::"))?;
    (!path.chars().any(char::is_control)).then_some(path)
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
    // Per container/process generation, not per event socket or successful retry.
    repromote_count: u8,
    self_unset_pending: bool,
    // Bounded focus-driven promotion state for multi-window handoffs.
    focus_promote_attempts: u8,
    last_focus_promote: Option<Instant>,
    focus_promote_pending: bool,
    // Only the companion which actually interrupted a fullscreen game may
    // restore it. A game may deliberately switch to a window between maps.
    covered: Option<View>,
    corrected: bool,
    split_spent: bool,
    // Date of the one actual exit edge reserved for a structural repair. A stale tree,
    // repeated zero, or reconnect cannot create a new reservation.
    split_requested: Option<Instant>,
    placeholder: bool,
    // Newly mapped xdg_shell/xwayland surface waiting for its first measured rect.
    pending_size: bool,
    native_probe_budget: u8,
    native_probe_pending: bool,
    xwayland: bool,
    role: Option<SurfaceRole>,
    applied: Option<SurfaceRole>,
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
    PromoteGameFullscreen { game: View },
    RevealGameWindow { game: View },
}

impl Reason {
    fn role(self) -> Option<SurfaceRole> {
        match self {
            Self::RevealGameWindow { .. } => Some(SurfaceRole::Launcher),
            Self::PromoteGameFullscreen { .. } => Some(SurfaceRole::Main),
            _ => None,
        }
    }

    fn game(self) -> View {
        match self {
            Self::Console { game, .. }
            | Self::Return { game }
            | Self::RefocusGame { game }
            | Self::PromoteGameFullscreen { game }
            | Self::RevealGameWindow { game } => game,
        }
    }
}

pub(super) struct Watch<F> {
    launcher: u32,
    identify: F,
    mapped: HashMap<u64, Mapped>,
    /// Per verified cgroup launch scope recency stack (most recently active at back).
    scope_stack: HashMap<String, Vec<View>>,
    /// Most recently launched or foregrounded real non-console launch scope.
    active_scope: Option<String>,
    /// Recently closed containers so delayed focus/size packets from a withdrawn
    /// surface cannot wipe Home focus, revoke a new birth, or resurrect it.
    withdrawn: VecDeque<View>,
    last_focused: Option<View>,
    returning: Option<View>,
    launcher_focused: bool,
    late_native: late::Pending,
    original_home: Option<OriginalHome>,
    original_home_enabled: bool,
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
            scope_stack: HashMap::new(),
            active_scope: None,
            withdrawn: VecDeque::new(),
            last_focused: None,
            returning: None,
            launcher_focused: false,
            late_native: late::Pending::default(),
            original_home: None,
            original_home_enabled: false,
            #[cfg(test)]
            pin_override: None,
            #[cfg(test)]
            fixture_launcher: false,
        }
    }

    fn push_scope_stack(&mut self, scope: &str, view: View) {
        if scope.is_empty() {
            return;
        }
        let stack = self.scope_stack.entry(scope.to_owned()).or_default();
        stack.retain(|v| v.id != view.id);
        stack.push(view);
    }

    fn touch_scope_stack(&mut self, scope: &str, view: View) {
        self.push_scope_stack(scope, view);
    }

    fn remove_scope_stack(&mut self, scope: &str, view_id: u64) {
        if let Some(stack) = self.scope_stack.get_mut(scope) {
            stack.retain(|v| v.id != view_id);
            if stack.is_empty() {
                self.scope_stack.remove(scope);
            }
        }
    }

    fn record_withdrawn(&mut self, view: View) {
        self.withdrawn.retain(|v| v.id != view.id);
        if self.withdrawn.len() >= MAX_WINDOWS {
            self.withdrawn.pop_front();
        }
        self.withdrawn.push_back(view);
    }

    fn clear_withdrawn(&mut self, id: u64) {
        self.withdrawn.retain(|v| v.id != id);
    }

    pub(super) fn is_withdrawn(&self, view: View) -> bool {
        !self.mapped.contains_key(&view.id) && self.withdrawn.contains(&view)
    }

    fn is_superseded_scope(&self, scope: &str) -> bool {
        self.active_scope
            .as_deref()
            .is_some_and(|active| active != scope && self.scope_has_real_windows(active))
    }

    fn revoke_other_scopes(&mut self, keep_scope: &str) {
        if self.original_home.as_ref().is_some_and(|r| r.process.scope != keep_scope) {
            self.original_home = None;
        }
        self.returning = None;
        for w in self.mapped.values_mut().filter(|w| w.process.scope != keep_scope) {
            w.native_probe_budget = 0;
            w.native_probe_pending = false;
            if w.self_unset_pending || w.focus_promote_pending {
                w.self_unset_pending = false;
                w.focus_promote_pending = false;
                w.applied = Some(SurfaceRole::Main);
            }
            w.covered = None;
            w.split_spent = true;
            w.split_requested = None;
        }
    }

    fn effective_role(w: &Mapped) -> Option<SurfaceRole> {
        if w.process.console || w.placeholder {
            return None;
        }
        w.role
            .or_else(|| (w.ever_fullscreen || w.pending_size).then_some(SurfaceRole::Main))
    }

    pub(super) fn view_in_scope(&self, view: View, scope: &str) -> bool {
        self.still_owned(view)
            .is_some_and(|w| w.process.scope == scope && !w.process.console && !w.placeholder)
    }

    pub(super) fn scope_has_real_windows(&self, scope: &str) -> bool {
        self.next_real_window_in_scope(scope).is_some()
    }

    pub(super) fn scope_real_window_count(&self, scope: &str) -> usize {
        self.mapped
            .values()
            .filter(|w| {
                w.process.scope == scope
                    && self.still_owned(w.view).is_some()
                    && Self::effective_role(w).is_some()
            })
            .count()
    }

    pub(super) fn real_window_info(&self, view: View) -> Option<(View, u64, bool)> {
        let w = self.still_owned(view)?;
        Self::effective_role(w)?;
        Some((w.view, w.process.started, w.xwayland))
    }

    pub(super) fn next_real_window_in_scope(&self, scope: &str) -> Option<(SurfaceRole, View, u64, bool)> {
        let stack = self.scope_stack.get(scope);
        let rank_pos = |id: u64| -> usize {
            stack
                .and_then(|s| s.iter().rposition(|v| v.id == id))
                .map_or(0, |idx| idx + 1)
        };
        self.mapped
            .values()
            .filter(|w| w.process.scope == scope && self.still_owned(w.view).is_some())
            .filter_map(|w| {
                let role = Self::effective_role(w)?;
                Some((role, w.view, w.process.started, w.xwayland, rank_pos(w.view.id), w.mapped))
            })
            .max_by_key(|&(role, view, _, _, pos, mapped)| {
                (role == SurfaceRole::Main, pos, mapped, view.id)
            })
            .map(|(role, view, started, xwayland, _, _)| (role, view, started, xwayland))
    }

    pub(super) fn note_sibling_lowered(&mut self, sibling: View) {
        if let Some(w) = self.mapped.get_mut(&sibling.id).filter(|w| w.view == sibling) {
            w.fullscreen = false;
            w.self_unset_pending = false;
            w.focus_promote_pending = false;
            w.split_requested = None;
            if w.applied.is_none() {
                w.applied = Self::effective_role(w);
            }
        }
    }

    pub(super) fn clear_applied(&mut self, view: View) {
        if let Some(w) = self.mapped.get_mut(&view.id).filter(|w| w.view == view) {
            w.applied = None;
            w.self_unset_pending = false;
            w.focus_promote_pending = false;
        }
    }

    // Reconcile observations after an event-socket gap. A tree is NOT a new
    // mapping: never synthesize startup corrections or infer historical
    // fullscreen from window geometry. Carry history only for the exact
    // container and still-identical cgroup/process generation.
    pub(super) fn seed_reconnect(&mut self, tree: &Value, now: Instant) {
        self.cancel_late_native();
        self.original_home = None;
        let old = std::mem::take(&mut self.mapped);
        self.scope_stack.clear();
        self.active_scope = None;
        self.withdrawn.clear();
        self.last_focused = None;
        self.returning = None;
        self.launcher_focused = false;
        visit_scene(tree, None, &mut |_, node| {
            let Some(view) = View::from(node) else { return };
            if node["focused"] == true {
                self.last_focused = Some(view);
            }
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
            let role = owned_role(node, &process, self.launcher);
            let scope = process.scope.clone();
            let is_console = process.console;
            let xwayland = node["shell"] == "xwayland";
            self.mapped.insert(view.id, Mapped {
                view, process, mapped: known.map_or(now, |w| w.mapped),
                fullscreen, ever_fullscreen: fullscreen || known.is_some_and(|w| w.ever_fullscreen),
                repromote_count: known.map_or(0, |w| w.repromote_count), self_unset_pending: false,
                focus_promote_attempts: known.map_or(0, |w| w.focus_promote_attempts),
                last_focus_promote: known.and_then(|w| w.last_focus_promote),
                focus_promote_pending: false,
                covered: None, corrected: true, split_spent: true, split_requested: None,
                placeholder: is_placeholder_surface(node), pending_size: false,
                native_probe_budget: 0, native_probe_pending: false, xwayland,
                role, applied: role,
            });
            if !is_console {
                self.push_scope_stack(&scope, view);
            }
        });
        let fullscreen_views: Vec<(String, View)> = self
            .mapped
            .values()
            .filter(|w| w.fullscreen && !w.process.console)
            .map(|w| (w.process.scope.clone(), w.view))
            .collect();
        for (scope, view) in fullscreen_views {
            self.touch_scope_stack(&scope, view);
        }
        if let Some(focused) = self.last_focused
            && let Some(scope) = self
                .mapped
                .get(&focused.id)
                .filter(|w| w.view == focused && !w.process.console)
                .map(|w| w.process.scope.clone())
        {
            self.touch_scope_stack(&scope, focused);
            if self.mapped.get(&focused.id).is_some_and(|w| !w.placeholder) {
                self.active_scope = Some(scope);
            }
        }
        if self.active_scope.is_none() {
            let mut fs_scopes = self
                .mapped
                .values()
                .filter(|w| w.fullscreen && !w.process.console && !w.placeholder)
                .map(|w| w.process.scope.as_str());
            if let Some(first) = fs_scopes.next()
                && fs_scopes.all(|s| s == first)
            {
                self.active_scope = Some(first.to_owned());
            }
        }
    }

    pub(super) fn has_mapped_games(&self) -> bool {
        !self.mapped.is_empty()
    }

    pub(super) fn has_real_game_windows(&self) -> bool {
        self.mapped.values().any(|w| !w.placeholder && !w.process.console)
    }

    /// Called before event_inner consumes the previous fullscreen state.
    /// A duplicate zero, unknown view, global fullscreen, ordinary focus,
    /// transient or recycled PID cannot claim a new layout repair.
    pub(super) fn stacking_drop(&self,event:&Value)->Option<StackingDrop> {
        let node=&event["container"];
        if event["change"]!="fullscreen_mode" || node["fullscreen_mode"]!=0
            || node["type"].as_str().is_some_and(|t|t!="con")
            || node["shell"].as_str().is_some_and(|s|!matches!(s,"xdg_shell"|"xwayland"))
            || floating_surface(node) || is_transient_or_placeholder_focus(node)
        {return None;}
        let view=View::from(node)?;
        let w=self.owned_parked_game(view)?;
        let app=launch_unit_id(w.process.scope.rsplit('/').next()?,self.launcher)?;
        if !w.fullscreen || Self::effective_role(w)!=Some(SurfaceRole::Main)
            || self.is_superseded_scope(&w.process.scope)
            || steam_app_id(node).is_some_and(|id|id!=app)
        {return None;}
        Some(StackingDrop{view,started:w.process.started})
    }

    /// Layout-only SW05 authorization: no requirement that the game owns
    /// keyboard focus (a layer-shell drawer can own it). The mapped game must
    /// be visible in the exact Odin game workspace, with only our launcher or
    /// same-launch companions there. Foreign desktop workspaces are untouched.
    pub(super) fn stacking_drop_workspace<'a>(&self,tree:&'a Value,drop:StackingDrop)
        ->Option<(&'a Value,&'a Value)> {
        let game=drop.view;
        let w=self.owned_parked_game(game)?;
        if w.process.started!=drop.started {return None;}
        let ws=unique_game_workspace(tree,game)?;
        if !std::ptr::eq(ws, super::ipc::active_workspace_one(tree)?) { return None; }
        // Only the tiled subtree may be changed; a moved/floating view isn't
        // a justification to alter the destination or the previously seen ws.
        fn tiled(node:&Value,game:View)->Option<&Value>{
            if View::from(node)==Some(game){return Some(node);}
            node["nodes"].as_array()?.iter().find_map(|child|tiled(child,game))
        }
        let node=tiled(ws,game)?;
        if node["visible"]!=true || node["fullscreen_mode"]!=0 || node["type"]!="con"
            || floating_surface(node) || node["sticky"]==true
            || owned_role(node,&w.process,self.launcher)!=Some(SurfaceRole::Main)
        {return None;}
        let app=launch_unit_id(w.process.scope.rsplit('/').next()?,self.launcher)?;
        let mut valid=true;
        let mut seen=std::collections::HashSet::new();
        visit_scene(ws,None,&mut |_,other| {
            let Some(view)=View::from(other) else {valid=false;return;};
            if !seen.insert(view.id) || other["fullscreen_mode"]==2 || other["sticky"]==true {
                valid=false;return;
            }
            if view==game {return;}
            if view.pid==self.launcher {
                valid &= other["shell"]=="xdg_shell" && other["app_id"]==self.launcher_app_id();
                return;
            }
            let process=if self.mapped.contains_key(&view.id) {
                self.still_owned(view).map(|known| known.process.clone())
            }else{(self.identify)(view.pid)};
            valid &= process.is_some_and(|p|p.scope==w.process.scope)
                && steam_app_id(other).is_none_or(|id|id==app)
                && matches!(other["shell"].as_str(),Some("xdg_shell"|"xwayland"));
        });
        valid.then_some((ws,node))
    }

    /// Only a new mapping or a fullscreen transition during that mapping's
    /// bounded startup may initiate a console correction. Focus changes can
    /// revoke a pending repair but must never trigger one.
    pub(super) fn event(&mut self, event: &Value, now: Instant) -> Option<Reason> {
        self.event_inner(event, now, true)
    }

    pub(super) fn event_inner(
        &mut self,
        event: &Value,
        now: Instant,
        allow_self_unset: bool,
    ) -> Option<Reason> {
        let window = &event["container"];
        let view = View::from(window)?;
        let change = event["change"].as_str()?;
        if matches!(change, "new" | "close") {
            self.returning = None;
        }
        if view.pid == self.launcher {
            if change == "focus" {
                if is_transient_or_placeholder_focus(window)
                    || window["app_id"].as_str().is_some_and(|id| id != self.launcher_app_id())
                    || window["shell"].as_str().is_some_and(|s| s != "xdg_shell")
                {
                    return None;
                }
                // A deliberate return to Home before the original game closes
                // invalidates that deferred window-mode restoration.
                if self.original_home.as_ref().is_some_and(|r| self.mapped.contains_key(&r.game.id)) {
                    self.original_home = None;
                }
                // The launcher took focus during IPC debounce. A later
                // game focus is not permission to replay an old correction.
                self.returning = None;
                self.launcher_focused = true;
                self.last_focused = Some(view);
                for w in self.mapped.values_mut() {
                    w.native_probe_budget = 0;
                    w.native_probe_pending = false;
                    if w.self_unset_pending || w.focus_promote_pending {
                        w.self_unset_pending = false;
                        w.focus_promote_pending = false;
                        w.applied = Some(SurfaceRole::Main);
                    }
                    w.covered = None;
                    w.split_spent = true;
                    w.split_requested = None;
                    w.corrected |= w.process.console;
                }
            }
            return None;
        }
        // Native admission starts with window::new (or a reconnect snapshot).
        // If ownership is late, late_native can complete that observed birth.
        // A title, size or focus packet alone could belong to a withdrawn
        // toplevel, even while its replacement shares the same live process.
        let late_map = window["shell"] == "xwayland"
            && !self.mapped.contains_key(&view.id)
            && !self.is_withdrawn(view)
            && matches!(change, "floating" | "title" | "fullscreen_mode" | "focus")
            && surface_role(window).is_some();
        // Sparse IPC events do not overwrite the last measured geometry. But a
        // positive placeholder observation invalidates even an existing lease.
        if matches!(change, "focus" | "fullscreen_mode")
            && let Some(w) = self.mapped.get_mut(&view.id).filter(|w| w.view == view)
        {
            if window["shell"].is_string() {
                w.xwayland = window["shell"] == "xwayland";
            }
            if is_placeholder_surface(window) {
                w.placeholder = true;
            } else if size(&window["rect"]).is_some() {
                w.placeholder = false;
            }
        }
        match if late_map { "new" } else { change } {
            "new" => {
                self.clear_withdrawn(view.id);
                if let Some(prev) = self.mapped.remove(&view.id) {
                    self.remove_scope_stack(&prev.process.scope, prev.view.id);
                }
                if self.mapped.len() >= MAX_WINDOWS {
                    return None;
                }
                let process = (self.identify)(view.pid)?;
                let role = owned_role(window, &process, self.launcher);
                let is_fullscreen = window["fullscreen_mode"] == 1;
                if is_fullscreen || change == "focus" {
                    self.launcher_focused = false;
                }
                if change == "focus" {
                    self.last_focused = Some(view);
                }
                let covered = self
                    .mapped
                    .values()
                    .find(|w| w.fullscreen && !w.process.console && w.process.scope == process.scope)
                    .map(|w| w.view);
                let placeholder = is_placeholder_surface(window);
                let xwayland = window["shell"] == "xwayland";
                let valid_app_label = launch_unit_id(
                    process.scope.rsplit('/').next().unwrap_or(""),
                    self.launcher,
                )
                .is_some_and(|id| steam_app_id(window).is_none_or(|label| label == id));
                let pending_size = !is_fullscreen
                    && !process.console
                    && !placeholder
                    && !is_transient_or_placeholder_focus(window)
                    && valid_app_label
                    && window["window_properties"]["window_type"]
                        .as_str()
                        .is_none_or(|t| t == "normal")
                    && window["window_properties"]["window_role"]
                        .as_str()
                        .is_none_or(|r| !matches!(r, "tooltip" | "menu" | "popup" | "splash"))
                    && ![
                        window["window_properties"]["class"].as_str(),
                        window["app_id"].as_str(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(is_console)
                    && role.is_none()
                    && size(&window["rect"]).is_none()
                    && matches!(window["shell"].as_str(), Some("xdg_shell" | "xwayland"));
                // Native compact clients can change from reveal-only or
                // unmeasured to Main after the window::new event without
                // another focus/title event. Budget only an exact Steam
                // identity in the verified scope; never probe placeholders.
                let native_probe_budget = if !is_fullscreen && !placeholder
                    && window["shell"] == "xdg_shell" && steam_app_id(window).is_some()
                    && valid_app_label && (role.is_some() || pending_size)
                { 4 } else { 0 };
                let scope = process.scope.clone();
                let is_console = process.console;
                self.mapped.insert(
                    view.id,
                    Mapped {
                        view,
                        process,
                        mapped: now,
                        fullscreen: is_fullscreen,
                        ever_fullscreen: is_fullscreen,
                        repromote_count: 0,
                        self_unset_pending: false,
                        focus_promote_attempts: 0,
                        last_focus_promote: None,
                        focus_promote_pending: false,
                        covered,
                        corrected: false,
                        split_spent: false,
                        split_requested: None,
                        placeholder,
                        pending_size,
                        native_probe_budget, native_probe_pending: false,
                        xwayland,
                        role,
                        applied: if is_fullscreen { role } else { None },
                    },
                );
                if !is_console {
                    self.push_scope_stack(&scope, view);
                    if !placeholder && (role.is_some() || pending_size || is_fullscreen) {
                        if self.active_scope.as_deref() != Some(scope.as_str()) {
                            self.revoke_other_scopes(&scope);
                            self.active_scope = Some(scope.clone());
                        }
                    }
                }
                if !is_fullscreen {
                    if let Some(role) = role {
                        return Some(role.reason(view));
                    }
                    // A new xdg_shell or XWayland event may precede its first
                    // measured geometry. Only a fully identified, correctly
                    // sized fresh tree can promote.
                    if pending_size {
                        return Some(Reason::PromoteGameFullscreen { game: view });
                    }
                }
            }
            "floating" | "title" => return self.sized_event(view, window),
            "focus" => {
                let is_console_or_placeholder = self
                    .mapped
                    .get(&view.id)
                    .is_some_and(|w| w.view == view && (w.process.console || w.placeholder));
                if is_console_or_placeholder
                    || is_transient_or_placeholder_focus(window)
                    || self.is_withdrawn(view)
                {
                    // Preserve `launcher_focused` across transient/console/1x1/IME
                    // bounces and withdrawn surfaces so the real foreground window
                    // keeps its focus handoff state.
                    return None;
                }
                if let Some(w) = self.mapped.get(&view.id) {
                    if w.view != view
                        || self.still_owned(view).is_none()
                        || self.is_superseded_scope(&w.process.scope)
                        || self.late_native_supersedes(view, &w.process.scope, now)
                    {
                        return None;
                    }
                }
                let prev_focused = self.last_focused.replace(view);
                let from_launcher = std::mem::take(&mut self.launcher_focused);
                let mut promote_pending_size = false;
                let mut should_promote_focus = false;
                if let Some((scope, pending, can_focus_promote)) =
                    self.mapped.get(&view.id).filter(|w| w.view == view && !w.process.console).map(|w| {
                        let scope = w.process.scope.clone();
                        let pending = w.pending_size && size(&window["rect"]).is_some();
                        let fresh_unapplied_main = w.applied.is_none()
                            && w.role == Some(SurfaceRole::Main)
                            && now.saturating_duration_since(w.mapped) < FOCUS_PROMOTE_COOLDOWN;
                        let is_main = owned_role(window, &w.process, self.launcher)
                            == Some(SurfaceRole::Main);
                        let has_other_real_sibling = self.mapped.values().any(|other| {
                            other.view.id != view.id
                                && other.process.scope == scope
                                && Self::effective_role(other).is_some()
                        });
                        let self_unset_exhausted_solo = w.ever_fullscreen
                            && w.repromote_count >= MAX_SELF_UNSET_REPROMOTES
                            && !has_other_real_sibling;
                        let cooldown_ok = w.last_focus_promote.is_none_or(|last| {
                            now.saturating_duration_since(last) >= FOCUS_PROMOTE_COOLDOWN
                        });
                        let can_focus_promote = !from_launcher
                            && !pending
                            && !fresh_unapplied_main
                            && prev_focused != Some(view)
                            && window["fullscreen_mode"] == 0
                            && !w.placeholder
                            && !w.self_unset_pending
                            && !self_unset_exhausted_solo
                            && is_main
                            && w.focus_promote_attempts < MAX_FOCUS_PROMOTE_ATTEMPTS
                            && cooldown_ok;
                        (scope, pending, can_focus_promote)
                    })
                {
                    if self.active_scope.is_none() {
                        self.active_scope = Some(scope.clone());
                    }
                    self.touch_scope_stack(&scope, view);
                    promote_pending_size = pending;
                    should_promote_focus = can_focus_promote;
                }
                if from_launcher && window["fullscreen_mode"] == 0
                    && self.owned_parked_game(view).is_some()
                {
                    self.mapped.get_mut(&view.id)?.fullscreen = false;
                    return Some(Reason::RefocusGame { game: view });
                }
                if promote_pending_size && self.still_owned(view).is_some() {
                    if let Some(reason) = self.sized_event(view, window) {
                        return Some(reason);
                    }
                }
                if should_promote_focus && self.still_owned(view).is_some() {
                    let w = self.mapped.get_mut(&view.id)?;
                    w.fullscreen = false;
                    w.role = Some(SurfaceRole::Main);
                    w.applied = None;
                    w.focus_promote_attempts += 1;
                    w.last_focus_promote = Some(now);
                    w.focus_promote_pending = true;
                    return Some(Reason::PromoteGameFullscreen { game: view });
                }
                return None;
            }
            "fullscreen_mode" => {
                let superseded = self
                    .mapped
                    .get(&view.id)
                    .filter(|w| w.view == view)
                    .is_some_and(|w| self.is_superseded_scope(&w.process.scope));
                let scope_if_fs = {
                    let previous = self.mapped.get_mut(&view.id).filter(|w| w.view == view)?;
                    if window["fullscreen_mode"] == 1 {
                        previous.split_requested = None;
                        previous.self_unset_pending = false;
                        previous.focus_promote_pending = false;
                        previous.pending_size = false;
                        previous.native_probe_budget = 0;
                        previous.native_probe_pending = false;
                        previous.fullscreen = true;
                        previous.ever_fullscreen = true;
                        previous.role = owned_role(window, &previous.process, self.launcher).or(previous.role);
                        previous.applied = previous.role;
                        if superseded {
                            return None;
                        }
                        self.launcher_focused = false;
                        self.returning = None;
                        (!previous.process.console).then(|| previous.process.scope.clone())
                    } else {
                        // Global fullscreen is a different real mode; it breaks the
                        // 1 -> 0 sequence. An incomplete event carries no mode change.
                        if window["fullscreen_mode"] == 2 {
                            previous.fullscreen = false;
                            previous.self_unset_pending = false;
                            previous.focus_promote_pending = false;
                            return None;
                        }
                        if window["fullscreen_mode"] != 0 { return None; }
                        let was_fullscreen = std::mem::replace(&mut previous.fullscreen, false);
                        if superseded {
                            previous.self_unset_pending = false;
                            previous.focus_promote_pending = false;
                            return None;
                        }
                        // A focused tiled client may drop its own fullscreen request well
                        // after startup. Spend a bounded attempt only on a real 1 -> 0 edge.
                        if allow_self_unset && was_fullscreen && previous.ever_fullscreen && !previous.process.console
                            && !previous.placeholder && !self.launcher_focused && focused_tile(window)
                            && owned_role(window, &previous.process, self.launcher) == Some(SurfaceRole::Main)
                            && previous.repromote_count < MAX_SELF_UNSET_REPROMOTES
                        {
                            previous.repromote_count += 1;
                            previous.self_unset_pending = true;
                            previous.focus_promote_pending = false;
                            previous.applied = None;
                            return Some(Reason::PromoteGameFullscreen { game: view });
                        }
                        if let Some(reason) = self.sized_event(view, window) { return Some(reason); }
                        None
                    }
                };
                if let Some(scope) = scope_if_fs {
                    if self.active_scope.is_none()
                        && self.mapped.get(&view.id).is_some_and(|w| !w.placeholder)
                    {
                        self.active_scope = Some(scope.clone());
                    }
                    self.touch_scope_stack(&scope, view);
                    // Once the interrupted game has recovered, closing its
                    // old companion must not undo a later user resize.
                    for other in self.mapped.values_mut().filter(|w| w.covered == Some(view)) {
                        other.covered = None;
                        other.corrected = true;
                    }
                    return None;
                }
                if window["fullscreen_mode"] == 1 {
                    for other in self.mapped.values_mut().filter(|w| w.covered == Some(view)) {
                        other.covered = None;
                        other.corrected = true;
                    }
                    return None;
                }
            }
            "close" => {
                if self.mapped.get(&view.id).is_none_or(|w| w.view != view) {
                    if window["shell"] == "xdg_shell" && !is_transient_or_placeholder_focus(window) {
                        self.record_withdrawn(view);
                    }
                    return None;
                }
                let old = self.mapped.remove(&view.id)?;
                self.record_withdrawn(old.view);
                self.remove_scope_stack(&old.process.scope, old.view.id);
                if self.last_focused == Some(view) {
                    self.last_focused = None;
                }
                if self.active_scope.as_deref() == Some(old.process.scope.as_str())
                    && !self.scope_has_real_windows(&old.process.scope)
                {
                    self.active_scope = None;
                }
                if self.is_superseded_scope(&old.process.scope) {
                    return None;
                }
                if Self::effective_role(&old).is_some() {
                    if let Some((role, next, _, _)) = self.next_real_window_in_scope(&old.process.scope) {
                        let remaining = self.mapped.get_mut(&next.id)?;
                        remaining.self_unset_pending = false;
                        remaining.focus_promote_pending = false;
                        remaining.applied = None;
                        return Some(role.reason(next));
                    }
                }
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
        if game.process.console || game.placeholder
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

    fn sized_event(&mut self, view: View, node: &Value) -> Option<Reason> {
        let superseded = self
            .mapped
            .get(&view.id)
            .filter(|w| w.view == view)
            .is_some_and(|w| self.is_superseded_scope(&w.process.scope));
        let w = self.mapped.get_mut(&view.id).filter(|w| w.view == view)?;
        if node["shell"].is_string() {
            w.xwayland = node["shell"] == "xwayland";
        }
        if node["rect"].is_object() {
            w.placeholder = is_placeholder_surface(node);
            if size(&node["rect"]).is_some() {
                w.pending_size = false;
            }
            w.role = owned_role(node, &w.process, self.launcher);
        }
        if superseded {
            return None;
        }
        let role = w.role?;
        if w.self_unset_pending && role == SurfaceRole::Main { return None; }
        (node["fullscreen_mode"] == 0 && w.applied != Some(role)
            && w.applied != Some(SurfaceRole::Main)).then(|| role.reason(view))
    }

    pub(super) fn ignorable_companion(&self, node: &Value) -> bool {
        (node["focused"] != true && node["fullscreen_mode"] == 0 && is_placeholder_surface(node))
            || View::from(node).and_then(|view| self.still_owned(view))
                .is_some_and(|w| w.process.console || is_placeholder_surface(node))
    }

    /// Recheck the first native mapping's actual role against GET_TREE,
    /// rather than letting an early reveal-only event strand a later Main.
    pub(super) fn initial_native_reason(&self, reason: Reason, tree: &Value) -> Reason {
        let Reason::RevealGameWindow { game } = reason else { return reason };
        let Some(w) = self.still_owned(game) else { return reason };
        if w.native_probe_budget == 0 || w.applied.is_some() || w.ever_fullscreen {
            return reason;
        }
        let mut matches = 0;
        let mut main = false;
        visit_scene(tree, None, &mut |_, node| {
            if node["id"].as_u64() == Some(game.id) {
                matches += 1;
                main = View::from(node) == Some(game) && node["shell"] == "xdg_shell"
                    && steam_app_id(node).is_some()
                    && owned_role(node, &w.process, self.launcher) == Some(SurfaceRole::Main);
            }
        });
        if matches == 1 && main { Reason::PromoteGameFullscreen { game } } else { reason }
    }

    /// A not-yet-committed initial native presentation can wait for a fresh
    /// tree a few times. Never repeat a command which was already attempted.
    pub(super) fn retry_initial_native(&mut self, reason: Reason, now: Instant) -> bool {
        if reason.role().is_none() { return false; }
        let game = reason.game();
        let Some(w) = self.still_owned(game) else { return false };
        if w.native_probe_budget == 0 || w.applied.is_some() || w.ever_fullscreen
            || now.saturating_duration_since(w.mapped) >= STARTUP
        { return false; }
        let w = self.mapped.get_mut(&game.id).unwrap();
        w.native_probe_budget -= 1;
        w.native_probe_pending = true;
        true
    }

    pub(super) fn is_initial_native_retry(&self, reason: Reason) -> bool {
        self.still_owned(reason.game()).is_some_and(|w| w.native_probe_pending)
    }

    fn still_owned(&self, view: View) -> Option<&Mapped> {
        let w = self.mapped.get(&view.id)?;
        (w.view == view && (self.identify)(view.pid)? == w.process).then_some(w)
    }

    /// A remembered fullscreen is not an identity. Re-read the owner (including
    /// process start time and launch scope) before using a parked or returning game.
    fn owned_parked_game(&self, view: View) -> Option<&Mapped> {
        let w = self.still_owned(view)?;
        (view.pid != self.launcher && w.ever_fullscreen && !w.placeholder
            && !w.process.console && !w.process.scope.is_empty()).then_some(w)
    }

    /// Validate against the committed tree. Floating game presentation is
    /// separate from restoring an interrupted, previously fullscreen tile.
    pub(super) fn select(&self, root: &Value, reason: Reason, now: Instant) -> Option<View> {
        if let Reason::RefocusGame { game } = reason {
            return self.select_refocus_game(root, game);
        }
        if reason.role().is_some() {
            return Some(self.presentation(root, reason)?.target);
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
            | Reason::PromoteGameFullscreen { .. }
            | Reason::RevealGameWindow { .. } => return None,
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
        let main = self.owned_parked_game(game)?;
        if self.is_superseded_scope(&main.process.scope) {
            return None;
        }
        let workspace = unique_game_workspace(root, game)?;
        if !std::ptr::eq(focus_search_root(root)?, workspace) { return None; }
        let output = workspace["output"].as_str()?;
        if !is_managed_focus_output(output) || size(&workspace["rect"]).is_none() {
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
                && refocus_surface_is_real(view)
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
        if self.owned_parked_game(game).is_none() { return false; }
        let Some(active) = focus_search_root(tree) else { return false; };
        if !unique_game_workspace(tree, game).is_some_and(|ws| std::ptr::eq(ws, active)) { return false; }
        let mut confirmed = false;
        visit_scene(active, None, &mut |_, node| {
            if View::from(node) == Some(game) && node["focused"] == true
                && node["visible"] == true && node["fullscreen_mode"] == 1
                && refocus_surface_is_real(node)
            {
                confirmed = true;
            }
        });
        confirmed
    }

    pub(super) fn launcher_app_id(&self) -> &'static str {
        #[cfg(test)]
        if self.fixture_launcher {
            return "org.aurora.Odin3Present";
        }
        "SteamInRust"
    }

    pub(super) fn consume(&mut self, reason: Reason) {
        if self.late_native_target() == Some(reason.game()) {
            self.cancel_late_native();
        }
        self.returning = None;
        match reason {
            Reason::Console { console, .. } => {
                if let Some(w) = self.mapped.get_mut(&console.id) {
                    w.corrected = true;
                }
            }
            Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game } => {
                let scope = self.mapped.get_mut(&game.id).and_then(|w| {
                    w.self_unset_pending = false;
                    w.focus_promote_pending = false;
                    w.pending_size = false;
                    w.native_probe_budget = 0;
                    w.native_probe_pending = false;
                    w.role = reason.role();
                    w.applied = w.role;
                    (!w.process.console).then(|| w.process.scope.clone())
                });
                if let Some(scope) = scope {
                    self.touch_scope_stack(&scope, game);
                }
            }
            Reason::Return { .. } | Reason::RefocusGame { .. } => {}
        }
    }
}

fn focused_tile(node: &Value) -> bool {
    node["focused"] == true && node["type"] == "con"
        && !matches!(node["floating"].as_str(), Some("user_on" | "auto_on"))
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
        || (v["shell"] == "xdg_shell"
            && surface_role(v) == Some(SurfaceRole::Main))
}

/// Geometry or labels alone never identify a game. Once ownership is checked,
/// a console class, transient/dialog type, tiny surface (<44px), or small
/// floating launcher still veto a fullscreen focus target.
fn refocus_surface_is_real(v: &Value) -> bool {
    if is_transient_or_placeholder_focus(v)
        || [v["window_properties"]["class"].as_str(), v["app_id"].as_str()]
            .into_iter().flatten().any(is_console)
    {
        return false;
    }
    let rect = size(&v["rect"]);
    let geom = size(&v["geometry"]);
    let Some((w, h)) = rect.or(geom) else { return false };
    if w < 44 || h < 44 {
        return false;
    }
    !floating_surface(v) || floating_main_geometry(v)
}

pub(super) fn is_transient_or_placeholder_focus(v: &Value) -> bool {
    is_placeholder_surface(v) || is_secondary_surface(v)
}

fn is_secondary_surface(v: &Value) -> bool {
    let p = &v["window_properties"];
    let secondary = |value: &Value| value.as_str().is_some_and(|s| matches!(
        s.to_ascii_lowercase().as_str(),
        "dialog" | "splash" | "utility" | "notification" | "popup" | "pop-up" | "popup_menu"
            | "tooltip" | "menu" | "xdg_popup" | "input_panel" | "input_method" | "ime"
            | "candidate" | "dropdown_menu" | "combo"
    ));
    v["dialog"] == true || v["popup"] == true || v["input_method"] == true || v["ime"] == true
        || [v, p].into_iter().any(|props| {
            // A compositor may explicitly expose an X11 override-redirect
            // companion. It is outside the normal toplevel focus policy.
            props["override_redirect"] == true || props["override_redirect"].as_u64() == Some(1)
                || props.get("transient_for").is_some_and(|id| !id.is_null() && id.as_u64() != Some(0))
                || ["window_role", "window_type", "shell_role", "xdg_role"]
                    .into_iter().any(|field| secondary(&props[field]))
        })
}

fn is_harmless_refocus_companion<F: Fn(u32) -> Option<Process>>(
    watch: &Watch<F>,
    view: &Value,
    key: View,
    game_scope: &str,
) -> bool {
    if view["fullscreen_mode"] != 0
        || view["focused"] == true
        || view["sticky"] == true
        || view["scratchpad_state"].as_str().is_some_and(|s| s != "none")
    {
        return false;
    }
    if is_placeholder_surface(view) {
        return true;
    }
    // Any tracked, still-owned same-scope companion (console, launcher, dialog,
    // or tiled Main sibling) may remain open behind the focused game window as
    // long as it does not advertise a mismatched Steam AppID.
    watch.still_owned(key).is_some_and(|w| {
        if w.process.scope != game_scope {
            return false;
        }
        if w.process.console {
            return true;
        }
        let Some(id) = w.process.scope.rsplit('/').next().and_then(|u| launch_unit_id(u, watch.launcher)) else {
            return false;
        };
        if steam_app_id(view).is_some_and(|label| label != id) {
            return false;
        }
        matches!(view["shell"].as_str(), Some("xdg_shell" | "xwayland"))
    })
}

fn raw_size(value: &Value) -> Option<(u64, u64)> {
    Some((value["width"].as_u64()?, value["height"].as_u64()?))
}

fn is_placeholder_surface(v: &Value) -> bool {
    if let Some((w, h)) = raw_size(&v["rect"])
        && (w > 0 || h > 0)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SurfaceRole { Launcher, Main }

impl SurfaceRole {
    pub(super) fn reason(self, game: View) -> Reason {
        match self {
            Self::Launcher => Reason::RevealGameWindow { game },
            Self::Main => Reason::PromoteGameFullscreen { game },
        }
    }
}

/// A client-advertised Steam ID is a cross-check, never proof of ownership.
pub(super) fn steam_app_id(node: &Value) -> Option<u32> {
    let label = match node["shell"].as_str()? {
        "xdg_shell" => node["app_id"].as_str()?,
        "xwayland" => node["window_properties"]["class"].as_str()?,
        _ => return None,
    };
    let digits = label.strip_prefix("steam_app_")?;
    let id = digits.parse::<u32>().ok()?;
    (id != 0 && id.to_string() == digits).then_some(id)
}

fn floating_surface(node: &Value) -> bool {
    node["type"] == "floating_con" || matches!(node["floating"].as_str(), Some("user_on" | "auto_on"))
}

/// Large windows retain the established sizing heuristic. A compact,
/// landscape game surface is also Main when the native Steam AppID is
/// explicit (or XWayland advertises the same ID and compositor game tag).
/// This is a classification only: every target is subsequently checked
/// against its canonical live Aurora scope and process generation.
fn floating_main_geometry(node: &Value) -> bool {
    let sizes = [size(&node["rect"]), size(&node["geometry"])];
    if sizes.into_iter().flatten().any(|(w, h)| w >= 960 && h >= 540 && w >= h) {
        return true;
    }
    let tagged_game = node["tag"] == "proton-game"
        || node["marks"].as_array().is_some_and(|marks| marks.iter().any(|m| m == "proton-game"));
    // Match the observer's minimum game-client geometry, not any particular
    // game's resolution. Portrait/setup and explicitly transient windows
    // continue through the existing reveal-only policy.
    steam_app_id(node).is_some()
        && (node["shell"] == "xdg_shell" || tagged_game)
        && sizes.into_iter().flatten().any(|(w, h)| w >= 320 && h >= 200 && w > h)
}

pub(super) fn surface_role(node: &Value) -> Option<SurfaceRole> {
    if !matches!(node["type"].as_str(), Some("con" | "floating_con"))
        || !matches!(node["shell"].as_str(), Some("xwayland" | "xdg_shell"))
        || !matches!(node["fullscreen_mode"].as_u64(), Some(0 | 1))
        || node["sticky"] == true
        || node["scratchpad_state"].as_str().is_some_and(|s| s != "none")
        || is_transient_or_placeholder_focus(node)
    {
        return None;
    }
    let p = &node["window_properties"];
    if p["window_type"].as_str().is_some_and(|t| t != "normal")
        || p["window_role"].as_str().is_some_and(|r| matches!(r, "tooltip" | "menu" | "popup" | "splash"))
        || [p["class"].as_str(), node["app_id"].as_str()].into_iter().flatten().any(is_console)
    {
        return None;
    }
    let (rw, rh) = size(&node["rect"])?;
    let (w, h) = size(&node["geometry"]).unwrap_or((rw, rh));
    if w.min(rw) < 44 || h.min(rh) < 44 { return None; }
    // A tiled rect reflects Sway's layout, not whether the game is a launcher.
    if !floating_surface(node) { return Some(SurfaceRole::Main); }
    // A floating client may grow its live rect before Sway updates geometry.
    if floating_main_geometry(node) {
        Some(SurfaceRole::Main)
    } else {
        Some(SurfaceRole::Launcher)
    }
}

/// Physical DRM connector names managed by the Odin 3 Sway session.
/// Rejects nested (`WL-`), X11 (`X11-`), virtual, unknown, malformed, and empty names.
fn is_managed_physical_output(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && ["DSI-", "eDP-", "DP-", "HDMI-", "DVI-", "VGA-"]
            .into_iter()
            .any(|prefix| {
                name.strip_prefix(prefix)
                    .is_some_and(|rest| rest.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric()))
            })
}

/// Managed physical outputs plus the private `HEADLESS-1` harness output.
/// Shared by presentation, late native admission, and refocus recovery.
fn is_managed_focus_output(name: &str) -> bool {
    name == "HEADLESS-1" || is_managed_physical_output(name)
}

/// A foreground native, fully covering, owned top-level *candidate* for
/// recording. GET_TREE plus GET_OUTPUTS/GET_SEATS cannot account for layers,
/// popups outside the tree or the content of a presented framebuffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordingCandidate {
    pub(super) view: View,
    pub(super) started: u64,
    pub(super) output: String,
    pub(super) mode: (u32, u32, Option<u32>),
    pub(super) workspace: u64,
}
pub(super) fn recording_candidate(
    tree: &Value, outputs: &Value, seats: &Value, launcher: u32, app: u32,
    identify: impl Fn(u32) -> Option<Process>,
) -> Option<RecordingCandidate> {
    if launcher < 2 || app == 0 { return None; }
    let seats = seats.as_array()?;
    let [seat] = seats.as_slice() else { return None };
    let seat_focus = seat["focus"].as_u64().filter(|&id| id > 0)?;
    let outputs = outputs.as_array()?;
    let mut live = outputs.iter().filter(|o| o["active"] != false);
    let output = live.next()?;
    // Unknown/additional active outputs are not an exclusive candidate.
    if live.next().is_some() || output["active"] != true || output["power"] != true
        || !output["aurora_before_menu"].is_null() { return None; }
    let name = output["name"].as_str()?;
    if !is_managed_physical_output(name)
        || outputs.iter().filter(|o| o["name"].as_str() == Some(name)).count() != 1
    { return None; }
    let mode = super::feedback::current_mode_fields(output)?;
    let out_rect = &output["rect"];
    fn walk<'a>(node: &'a Value, on_output: bool, ws: Option<u64>, name: &str,
        dst: &mut Vec<(&'a Value, bool, Option<u64>)>) {
        let on_output = if node["type"] == "output" { node["name"] == name } else { on_output };
        let ws = if node["type"] == "workspace" { node["id"].as_u64() } else { ws };
        if node["focused"] == true && node["pid"].is_number() {
            dst.push((node, on_output, ws));
        }
        for key in ["nodes", "floating_nodes"] {
            for child in node[key].as_array().into_iter().flatten() { walk(child, on_output, ws, name, dst); }
        }
    }
    let mut focused = Vec::new();
    walk(tree, false, None, name, &mut focused);
    let [(node, true, Some(workspace))] = focused.as_slice() else { return None; };
    let view = View::from(node)?;
    // A second window on this workspace, or a sticky/global window from
    // another workspace, precludes exclusivity unless explicitly hidden.
    // Layers remain invisible to this API; this still cannot grant capture.
    fn competing(node: &Value, ws: Option<u64>, wanted: u64, target: &Value) -> bool {
        let ws = if node["type"] == "workspace" { node["id"].as_u64() } else { ws };
        let can_cover = ws == Some(wanted) || node["sticky"] == true || node["fullscreen_mode"] == 2;
        let window = !node["pid"].is_null() || !node["shell"].is_null() || !node["window"].is_null();
        if can_cover && window && !std::ptr::eq(node, target) && node["visible"] != false {
            return true;
        }
        ["nodes","floating_nodes"].into_iter().flat_map(|key| node[key].as_array().into_iter().flatten())
            .any(|child| competing(child, ws, wanted, target))
    }
    if unique_game_workspace(tree, view)?["id"].as_u64() != Some(*workspace)
        || competing(tree, None, *workspace, node)
    { return None; }
    if view.id != seat_focus || node["shell"] != "xdg_shell" || node["visible"] != true
        || node["fullscreen_mode"] != 1 || node["rect"] != *out_rect
        || steam_app_id(node).is_some_and(|label| label != app)
        || !node["floating_nodes"].as_array().is_some_and(|a| a.is_empty())
        || !node["nodes"].as_array().is_some_and(|a| a.is_empty())
    { return None; }
    let process = identify(view.pid)?;
    if !in_game_scope(&format!("0::/{}", process.scope), app, launcher)
        || process.started == 0 || owned_role(node, &process, launcher) != Some(SurfaceRole::Main)
    { return None; }
    Some(RecordingCandidate { view, started: process.started, output: name.to_owned(), mode, workspace: *workspace })
}

fn owned_role(node: &Value, process: &Process, launcher: u32) -> Option<SurfaceRole> {
    let id = launch_unit_id(process.scope.rsplit('/').next()?, launcher)?;
    if process.console || steam_app_id(node).is_some_and(|label| label != id) {
        return None;
    }
    surface_role(node)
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

fn eligible_known_xwayland_game(v: &Value) -> bool {
    eligible_xwayland_game_inner(v, true)
}

/// The compositor addresses a container ID, so an ID appearing twice is
/// ambiguous even when only one copy has the expected PID.
fn unique_game_workspace(root: &Value, game: View) -> Option<&Value> {
    let mut workspace = None;
    let mut matches = 0;
    visit_scene(root, None, &mut |ws, node| {
        if node["id"].as_u64() == Some(game.id) {
            matches += 1;
            if View::from(node) == Some(game) { workspace = ws; }
        }
    });
    if matches == 1 { workspace } else { None }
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
        if found.len() >= MAX_WINDOWS {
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

#[path = "focus/late.rs"]
pub(super) mod late;

#[cfg(any(test, target_os = "linux"))]
#[path = "focus/split.rs"]
pub(super) mod split;

/// A seat may focus another workspace on the same output. Do not issue a
/// focus/fullscreen command there based on a stale game-window event. A
/// snapshot without a focused leaf is only unambiguous in a single workspace.
fn focus_search_root(root: &Value) -> Option<&Value> {
    let mut nodes = vec![(root, None)];
    let mut active: Option<&Value> = None;
    let mut focused_leaf = false;
    let mut sole = None;
    let mut count = 0;
    while let Some((node, parent)) = nodes.pop() {
        if node["type"] == "output" && node["active"] == false {
            continue;
        }
        let workspace = if node["type"] == "workspace" {
            // The i3 scratchpad is not a user workspace or a focus target.
            if node["name"] == "__i3_scratch" { continue; }
            count += 1;
            sole = Some(node);
            Some(node)
        } else { parent };
        if node["focused"] == true && (node["type"] == "workspace"
            || node["pid"].is_number() || node["shell"].is_string())
        {
            if node["type"] != "workspace" && (node["visible"] == false
                || std::mem::replace(&mut focused_leaf, true)) { return None; }
            let next = workspace.unwrap_or(root);
            if active.is_some_and(|ws| !std::ptr::eq(ws, next)) { return None; }
            active = Some(next);
        }
        for key in ["nodes", "floating_nodes"] {
            nodes.extend(node[key].as_array().into_iter().flatten().map(|child| (child, workspace)));
        }
    }
    match (active, count) {
        (Some(ws), _) if ws["visible"] != false => Some(ws),
        (Some(_), _) => None,
        (None, 0) => Some(root), // Flat synthetic/private tree.
        (None, 1) => sole.filter(|ws| ws["visible"] != false),
        _ => None,
    }
}



/// Original full-screen Home at the time of a verified game handoff.
/// The matching close can return focus but never change its display mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OriginalHome {
    pub(super) home: View,
    game: View,
    process: Process,
    workspace: u64,
}

impl<F: Fn(u32) -> Option<Process>> Watch<F> {
    pub(super) fn enable_original_home(&mut self) { self.original_home_enabled = true; }

    pub(super) fn original_home_witness(&self, tree: &Value, game: View, home: View) -> Option<OriginalHome> {
        if !self.original_home_enabled { return None; }
        let w = self.still_owned(game)?;
        let ws = unique_game_workspace(tree, game)?;
        if !std::ptr::eq(ws, super::ipc::active_workspace_one(tree)?) { return None; }
        let mut views = Vec::new();
        scene_all(ws, None, &mut views)?;
        if views.len() != 2 { return None; }
        let mut home_ok = false;
        let mut game_ok = false;
        for (_, n) in views {
            let v = View::from(n)?;
            if v == home {
                home_ok = v.pid == self.launcher && n["shell"] == "xdg_shell"
                    && n["app_id"] == self.launcher_app_id() && n["type"] == "con"
                    && n["fullscreen_mode"] == 1 && n["visible"] == true && n["focused"] == true
                    && ["x", "y", "width", "height"].into_iter().all(|k| n["rect"][k] == ws["rect"][k]);
            } else if v == game {
                game_ok = owned_role(n, &w.process, self.launcher) == Some(SurfaceRole::Main);
            } else { return None; }
        }
        (home_ok && game_ok).then(|| OriginalHome {
            home, game, process: w.process.clone(), workspace: ws["id"].as_u64().unwrap_or(0),
        })
    }

    pub(super) fn remember_original_home(&mut self, witness: Option<OriginalHome>) {
        self.original_home = witness;
    }

    pub(super) fn original_home_on_close(&mut self, event: &Value) -> Option<OriginalHome> {
        let witness = self.original_home.as_ref()?;
        if event["change"] != "close" || View::from(&event["container"]) != Some(witness.game) { return None; }
        let witness = self.original_home.take()?;
        let known = self.mapped.get(&witness.game.id)?;
        if known.view != witness.game || known.process != witness.process
            || (self.identify)(witness.game.pid).is_some_and(|p| p != witness.process)
        { return None; }
        Some(witness)
    }
}

pub(super) fn original_home_scene(tree: &Value, witness: &OriginalHome) -> Option<bool> {
    let (home, workspace, focused) = super::ipc::titleless_home(tree, witness.home.pid, "SteamInRust")?;
    (home == witness.home && workspace == witness.workspace).then_some(focused)
}

/// Original mapped game identity before one real managed menu opens. No
/// generic game picker: a changed container, process, seat or workspace
/// revokes the correction even if the same AppID remains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuFullscreen {
    pub(super) game: View,
    process: Process,
    home: Option<View>,
    workspace: u64,
    xid: Option<u64>,
    path: Vec<u64>,
    workspace_bounds: split::NativeMenuBounds,
    native_visit: Option<FocusToken>,
}

impl MenuFullscreen {
    pub(super) fn owns_game(&self, app: u32, launcher: u32) -> bool {
        self.process.scope.rsplit('/').next().and_then(|unit| launch_unit_id(unit, launcher)) == Some(app)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MenuPhase { Before, Exclusive, Returned }

/// A single active workspace with one actual Main and optionally our same
/// native launcher. The focus path is checked even when the real layer owns
/// the keyboard; absence of explicit focus alone is never layer authority.
pub(super) fn managed_menu_scene(
    tree: &Value, launcher: u32, known: Option<&MenuFullscreen>, phase: MenuPhase,
    identify: impl Fn(u32) -> Option<Process>,
) -> Option<MenuFullscreen> {
    #[cfg(not(test))]
    {
        managed_menu_scene_for(&MANAGED_NATIVE_MENU_GATE, tree, launcher, known, phase, identify)
    }
    #[cfg(test)]
    {
        MANAGED_NATIVE_MENU_GATE.with(|gate| {
            managed_menu_scene_for(gate, tree, launcher, known, phase, identify)
        })
    }
}

#[cfg(not(test))]
static MANAGED_NATIVE_MENU_GATE: FocusTokenGate = FocusTokenGate::new();

#[cfg(test)]
std::thread_local! {
    // Independent synthetic seats in parallel tests are not one real desktop.
    static MANAGED_NATIVE_MENU_GATE: FocusTokenGate = const { FocusTokenGate::new() };
}

fn managed_menu_scene_for(
    visits: &FocusTokenGate, tree: &Value, launcher: u32, known: Option<&MenuFullscreen>,
    phase: MenuPhase, identify: impl Fn(u32) -> Option<Process>,
) -> Option<MenuFullscreen> {
    let ws = super::ipc::active_workspace_one(tree)?;
    // Only the Before/None observation of a foreground fullscreen native
    // client can start another lease. A transient can still prevent the
    // stronger proof below; retire in that case, but not for a windowed
    // observation with no fullscreen lease to offer.
    let visit = match (phase, known) {
        (MenuPhase::Before, None) => {
            let mut opening = false;
            visit_scene(ws, None, &mut |scope, node| {
                opening |= scope.is_some_and(|scope| std::ptr::eq(scope, ws))
                    && node["type"] == "con" && node["shell"] == "xdg_shell"
                    && node["fullscreen_mode"] == 1 && node["visible"] == true
                    && node["focused"] == true
                    && View::from(node).is_some_and(|view| view.pid != launcher);
            });
            opening.then(|| visits.issue())
        }
        (_, Some(old)) => old.native_visit,
        _ => None,
    };
    if visit.is_some_and(|token| !visits.is_current(token)) {
        return None;
    }
    let mut scene = menu_scene_on(tree, ws, launcher, known, phase, identify)?;
    let keep_menu_focus = || {
        if matches!(phase, MenuPhase::Before | MenuPhase::Exclusive) {
            FOCUS_RETURN_GATE.revoke();
        }
    };
    if scene.xid.is_none() {
        let token = visit?;
        // Recheck after classifying the snapshot and its live PID. A late
        // Exclusive from the old menu must not retire the new menu's token.
        visits.if_current(token, keep_menu_focus)?;
        scene.native_visit = Some(token);
    } else {
        keep_menu_focus(); // Existing XWayland policy.
    }
    Some(scene)
}

pub(super) fn navigation_scene(
    tree: &Value, socket: &std::path::Path, peer: u32, game: (u64, u32, u64), known: Option<&MenuFullscreen>,
) -> std::result::Result<MenuFullscreen, &'static str> {
    let ws = super::ipc::nested::menu_workspace(tree, socket, peer, game)?;
    let launcher = std::process::id();
    menu_scene_on(tree, ws, launcher, known, MenuPhase::Before, |pid| process(pid, launcher)).ok_or("scene")
}

fn menu_scene_on(
    tree: &Value, ws: &Value, launcher: u32, known: Option<&MenuFullscreen>, phase: MenuPhase,
    identify: impl Fn(u32) -> Option<Process>,
) -> Option<MenuFullscreen> {
    let workspace = ws["id"].as_u64()?;
    let mut focused = Vec::new();
    // Global fullscreen belongs to a compositor node, not necessarily a
    // client leaf. A structural stack can own it while its game's mode is 0.
    let mut pending = vec![tree];
    while let Some(n) = pending.pop() {
        if n["fullscreen_mode"] == 2 { return None; }
        if n["focused"] == true
            && (n["pid"].is_u64() || n["shell"].is_string() || n["window"].is_number())
        {
            focused.push(View::from(n));
        }
        for list in ["nodes", "floating_nodes"] {
            pending.extend(n[list].as_array().into_iter().flatten());
        }
    }
    let mut views = Vec::new();
    scene_all(ws, None, &mut views)?;
    let mut home = None;
    let mut game = None;
    let mut seen = std::collections::HashSet::new();
    for (_, n) in views {
        let v = View::from(n)?;
        if !seen.insert(v.id) || n["sticky"] == true || floating_surface(n)
            || n["scratchpad_state"].as_str().is_some_and(|s| s != "none")
        { return None; }
        if v.pid == launcher {
            if n["type"] != "con" || n["shell"] != "xdg_shell" || n["app_id"] != "SteamInRust"
                || n["fullscreen_mode"] != 0 || n["focused"] != false || n["visible"] != false
                || home.replace(v).is_some()
            { return None; }
        } else {
            let p = identify(v.pid)?;
            if owned_role(n, &p, launcher) != Some(SurfaceRole::Main)
                || n["type"] != "con" || n["visible"] != true
            { return None; }
            let xid = (n["shell"] == "xwayland").then(|| n["window"].as_u64().filter(|&x| x != 0)).flatten();
            if n["shell"] == "xwayland" && xid.is_none() { return None; }
            if game.replace((v, p, n, xid)).is_some() { return None; }
        }
    }
    let (v, process, n, xid) = game?;
    if !std::ptr::eq(unique_game_workspace(tree, v)?, ws) { return None; }
    if n["shell"] == "xdg_shell" && exact_native_view(tree, v).is_none_or(|exact|
        exact.workspace != Some(workspace) || !std::ptr::eq(exact.node, n))
    {
        return None;
    }
    // Bind the inactive focus path rather than assuming that a visible tile
    // is the remembered seat target. Reject missing/branched child IDs and any
    // nested split container inside the stacked workspace.
    let mut parent = tree;
    let mut path = Vec::new();
    let mut inside_ws = false;
    let mut stacked_path = ws["layout"] == "stacked";
    while View::from(parent) != Some(v) {
        if std::ptr::eq(parent, ws) {
            inside_ws = true;
        } else if inside_ws {
            stacked_path &= parent["layout"] == "stacked";
        }
        let id = parent["focus"].as_array()?.first()?.as_u64()?;
        let mut children = parent["nodes"].as_array()?.iter()
            .chain(parent["floating_nodes"].as_array().into_iter().flatten())
            .filter(|child| child["id"].as_u64() == Some(id));
        let child = children.next()?;
        if children.next().is_some() || path.len() >= 16 { return None; }
        path.push(id);
        parent = child;
    }
    let same_rect = ["x", "y", "width", "height"].into_iter()
        .all(|k| n["rect"][k].as_i64().is_some() && n["rect"][k] == ws["rect"][k]);
    let titleless_full = same_rect
        && n["border"] == "none"
        && n["deco_rect"]["height"].as_u64() == Some(0);
    let top_gap = n["rect"]["x"] == ws["rect"]["x"]
        && n["rect"]["width"] == ws["rect"]["width"]
        && n["rect"]["y"].as_i64().zip(ws["rect"]["y"].as_i64())
            .is_some_and(|(y, wy)| y > wy)
        && n["rect"]["height"].as_i64().zip(ws["rect"]["height"].as_i64())
            .is_some_and(|(h, wh)| h > 0 && h < wh)
        && n["rect"]["y"].as_i64()?.checked_add(n["rect"]["height"].as_i64()?)
            == ws["rect"]["y"].as_i64()?.checked_add(ws["rect"]["height"].as_i64()?);
    match phase {
        MenuPhase::Before if n["fullscreen_mode"] == 1 && same_rect
            && focused.as_slice() == [Some(v)] => {}
        MenuPhase::Exclusive if n["fullscreen_mode"] == 0 && (top_gap || titleless_full)
            && stacked_path && focused.is_empty() && n["focused"] == false => {}
        MenuPhase::Returned if n["fullscreen_mode"] == 0 && (top_gap || titleless_full)
            && stacked_path && focused.as_slice() == [Some(v)] => {}
        _ => return None,
    }
    // A menu may release only the original workspace geometry. XWayland
    // preserves an XID across an output reflow, so the XID is not bounds proof.
    let workspace_bounds = split::NativeMenuBounds::verify(ws, n)?;
    let result = MenuFullscreen {
        game: v, process, home, workspace, xid, path, workspace_bounds,
        native_visit: known.and_then(|old| old.native_visit),
    };
    known.is_none_or(|old| old == &result).then_some(result)
}
/// A native toplevel is an addressable leaf, not merely a node whose label or
/// geometry looks like the game. Count all occurrences of the command ID,
/// including structural nodes; a hidden workspace and an explicit popup
/// cannot witness either an input target or a focus transfer.
pub(super) struct NativeTreeView<'a> {
    pub(super) node: &'a Value,
    pub(super) workspace: Option<u64>,
}

pub(super) fn exact_native_view(tree: &Value, view: View) -> Option<NativeTreeView<'_>> {
    let mut pending = vec![(tree, None::<&Value>, None::<&Value>)];
    let mut found = None;
    let mut workspace_ids = std::collections::HashSet::new();
    let mut ambiguous_workspaces = std::collections::HashSet::new();
    while let Some((node, output, parent)) = pending.pop() {
        let output = if node["type"] == "output" { Some(node) } else { output };
        let workspace = if node["type"] == "workspace" {
            if let Some(id) = node["id"].as_u64()
                && !workspace_ids.insert(id) { ambiguous_workspaces.insert(id); }
            Some(node)
        } else { parent };
        if node["id"].as_u64() == Some(view.id) {
            if found.is_some() || View::from(node) != Some(view)
                || !matches!(node["type"].as_str(), Some("con" | "floating_con"))
                || node["shell"] != "xdg_shell" || node["sticky"] == true
                || node["scratchpad_state"].as_str().is_some_and(|s| s != "none")
                || is_transient_or_placeholder_focus(node)
                || output.is_some_and(|out| {
                    out["active"] == false || out["power"] == false || out["name"] == "__i3"
                })
            {
                return None;
            }
            let workspace = match workspace {
                Some(ws) if ws["name"] != "__i3_scratch" && ws["visible"] != false
                    && output.is_none_or(|out| {
                        out["current_workspace"]
                            .as_str()
                            .zip(ws["name"].as_str())
                            .is_none_or(|(cur, name)| cur == name)
                    }) =>
                    Some(ws["id"].as_u64().filter(|&id| id != 0)?),
                Some(_) => return None,
                None => None,
            };
            found = Some(NativeTreeView { node, workspace });
        }
        for key in ["nodes", "floating_nodes"] {
            pending.extend(
                node[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|child| (child, output, workspace)),
            );
        }
    }
    found.filter(|scene| scene.workspace.is_none_or(|id| !ambiguous_workspaces.contains(&id)))
}

pub(super) fn focused_native_view(tree: &Value) -> Option<(View, NativeTreeView<'_>)> {
    let mut pending = vec![tree];
    let mut selected = None;
    let mut workspace_focused = false;
    while let Some(node) = pending.pop() {
        if node["type"] == "workspace" && node["focused"] == true {
            workspace_focused = true;
        }
        if node["focused"] == true && node["type"] != "workspace"
            && (matches!(node["type"].as_str(), Some("con" | "floating_con"))
                || node["shell"].is_string() || node["pid"].is_number() || node["window"].is_number())
        {
            if selected.replace(node).is_some() { return None; }
        }
        for key in ["nodes", "floating_nodes"] {
            pending.extend(node[key].as_array().into_iter().flatten());
        }
    }
    if workspace_focused {
        return None;
    }
    let node = selected?;
    let view = View::from(node)?;
    let exact = exact_native_view(tree, view)?;
    (std::ptr::eq(node, exact.node) && node["visible"] != false).then_some((view, exact))
}

pub(super) fn native_return_from_home(tree: &Value, target: View, launcher: u32) -> Option<(View, u64)> {
    let exact = exact_native_view(tree, target)?;
    let (home, current) = focused_native_view(tree)?;
    let workspace = exact.workspace?;
    if current.workspace != Some(workspace) || home.pid != launcher
        || current.node["type"] != "con" || current.node["app_id"] != "SteamInRust"
    {
        return None;
    }
    // A newly mapped native dialog/popup can be visible before it acquires
    // keyboard focus. The seat can still name Home in both reads; that is
    // not permission to dismiss the foreground transient by refocusing.
    let active = focus_search_root(tree)?;
    if active["id"].as_u64() != Some(workspace) {
        return None;
    }
    let mut obstructed = false;
    visit_scene(active, None, &mut |ws, node| {
        obstructed |= ws.is_some_and(|ws| std::ptr::eq(ws, active))
            && node["visible"] == true
            && matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland"))
            && is_secondary_surface(node);
    });
    (!obstructed).then_some((home, workspace))
}

/// Match the active live Main game view in one verified Aurora launch scope
/// independently of tree order, visibility, and fullscreen state.
///
/// Same-scope sibling Main windows are resolved deterministically (preferring
/// fullscreen, focused, visible, tiled, largest area, and newest container ID),
/// while foreign-scope ambiguity, duplicate IDs, transient dialogs, <=1x1
/// placeholders, <44px helpers, small/portrait floating windows, and console
/// helpers (`conhost.exe`/`wineconsole.exe`) are strictly rejected.
fn find_game_focus_candidate(
    tree: &Value,
    launcher_pid: u32,
    app_id: Option<u32>,
    mut identify: impl FnMut(u32) -> Option<Process>,
) -> Option<(View, &Value, Process, usize)> {
    if tree["type"] != "root" || !tree["nodes"].is_array() {
        return None;
    }
    let app_id = app_id.filter(|&id| id != 0);
    let mut nodes = vec![focus_search_root(tree)?];
    let mut processes = HashMap::new();
    let mut seen_ids = std::collections::HashSet::new();
    let mut candidates = 0;
    let mut matched_scope: Option<String> = None;
    let mut owned_windows = 0;
    let mut best: Option<((bool, bool, bool, bool, u64, u64), View, &Value, Process)> = None;
    while let Some(node) = nodes.pop() {
        for key in ["nodes", "floating_nodes"] {
            nodes.extend(node[key].as_array().into_iter().flatten());
        }
        if matches!(node["type"].as_str(), Some("con" | "floating_con"))
            && let Some(id) = node["id"].as_u64().filter(|&n| n > 0)
            && !seen_ids.insert(id)
        {
            return None;
        }
        if !matches!(node["type"].as_str(), Some("con" | "floating_con"))
            || node["app_id"] == "SteamInRust"
            || node["scratchpad_state"].as_str().is_some_and(|v| v != "none")
            || node["sticky"] == true
            || (node["fullscreen_mode"].is_number()
                && !matches!(node["fullscreen_mode"].as_u64(), Some(0 | 1)))
            || is_transient_or_placeholder_focus(node)
        {
            continue;
        }
        if !matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland")) {
            continue;
        }
        let p = &node["window_properties"];
        if p["window_type"].as_str().is_some_and(|t| t != "normal")
            || p["window_role"].as_str().is_some_and(|r| {
                matches!(
                    r.to_ascii_lowercase().as_str(),
                    "tooltip" | "menu" | "popup" | "pop-up" | "splash" | "dialog" | "utility" | "notification"
                )
            })
            || [p["class"].as_str(), node["app_id"].as_str()]
                .into_iter()
                .flatten()
                .any(is_console)
        {
            continue;
        }
        let floating = node["type"] == "floating_con"
            || matches!(node["floating"].as_str(), Some("user_on" | "auto_on"));
        let measured_rect = size(&node["rect"]);
        let measured_geom = size(&node["geometry"]);
        let (w, h) = match (measured_rect, measured_geom) {
            (Some((rw, rh)), Some((gw, gh))) => {
                if rw.min(gw) < 44 || rh.min(gh) < 44 {
                    continue;
                }
                (rw.max(gw), rh.max(gh))
            }
            (Some((w, h)), None) | (None, Some((w, h))) => {
                if w < 44 || h < 44 {
                    continue;
                }
                (w, h)
            }
            (None, None) => {
                // Floating windows must prove Main dimensions; tiled minimal
                // surfaces without rect metadata remain eligible.
                if floating {
                    continue;
                }
                (0, 0)
            }
        };
        if floating && !floating_main_geometry(node) {
            continue;
        }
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
        let Some(owned_app) = process.scope.rsplit('/').next().and_then(|u| launch_unit_id(u, launcher_pid)) else {
            continue;
        };
        let matches_game = app_id.is_none_or(|id| id == owned_app)
            && steam_app_id(node).is_none_or(|id| id == owned_app);
        if !matches_game {
            continue;
        }
        if let Some(ref scope) = matched_scope {
            if scope != &process.scope {
                return None;
            }
        } else {
            matched_scope = Some(process.scope.clone());
        }
        owned_windows += 1;
        let rank = (
            node["fullscreen_mode"] == 1,
            node["focused"] == true,
            node["visible"] == true,
            !floating,
            w.saturating_mul(h),
            view.id,
        );
        if best.as_ref().is_none_or(|(best_rank, ..)| rank > *best_rank) {
            best = Some((rank, view, node, process.clone()));
        }
    }
    best.map(|(_, view, node, process)| (view, node, process, owned_windows))
}

#[cfg(test)]
fn find_game_focus_view(
    tree: &Value, launcher: u32, app: Option<u32>, identify: impl FnMut(u32) -> Option<Process>,
) -> Option<View> {
    find_game_focus_candidate(tree, launcher, app, identify).map(|(view, ..)| view)
}

const FOCUS_RUN_COMMAND: u32 = 0;
const FOCUS_GET_TREE: u32 = 4;
const FOCUS_GET_SEATS: u32 = 101;

/// Monotonic single-use focus-return token fence. Issuing a newer token or
/// reopening QAM/menu immediately invalidates all older tokens so overlapping
/// dismissals can only hand focus back once to the current live window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FocusToken(u64);

pub(super) struct FocusTokenGate {
    generation: std::sync::Mutex<u64>,
}

impl FocusToken {
    fn next(self) -> Self { Self(self.0.wrapping_add(1).max(1)) }
}

impl FocusTokenGate {
    pub(super) const fn new() -> Self { Self { generation: std::sync::Mutex::new(0) } }

    pub(super) fn issue(&self) -> FocusToken {
        let mut generation = self.generation.lock().unwrap_or_else(|p| p.into_inner());
        let next = FocusToken(*generation).next();
        *generation = next.0;
        next
    }
    pub(super) fn revoke(&self) { self.issue(); }
    pub(super) fn is_current(&self, token: FocusToken) -> bool {
        self.if_current(token, || ()).is_some()
    }
    fn if_current<R>(&self, token: FocusToken, f: impl FnOnce() -> R) -> Option<R> {
        let generation = self.generation.lock().unwrap_or_else(|p| p.into_inner());
        (token.0 != 0 && *generation == token.0).then(f)
    }
    fn consume_with<R>(&self, token: FocusToken, f: impl FnOnce() -> R) -> Option<R> {
        let mut generation = self.generation.lock().unwrap_or_else(|p| p.into_inner());
        if token.0 == 0 || *generation != token.0 { return None; }
        *generation = token.next().0;
        Some(f())
    }
    pub(super) fn consume(&self, token: FocusToken) -> bool {
        self.consume_with(token, || ()).is_some()
    }
}

static FOCUS_RETURN_GATE: FocusTokenGate = FocusTokenGate::new();

// The generic token also observes the existing menu/QAM fence. The second
// gate is ordinary-Overlay-only: keyboard issuance or game/renderer teardown
// must not invalidate the exact OSK ticket or unrelated synchronous callers.
static OVERLAY_VISIT_GATE: FocusTokenGate = FocusTokenGate::new();
const OVERLAY_RETURN_BUDGET: Duration = Duration::from_millis(250);
pub(super) fn revoke_overlay_focus_return() { OVERLAY_VISIT_GATE.revoke(); }

#[derive(Clone, Copy)]
struct OverlayReturn {
    token: FocusToken,
    visit: FocusToken,
    app: u32,
    deadline: Instant,
}

fn submit_overlay_return(
    common: &FocusTokenGate, visits: &FocusTokenGate, app: u32, now: Instant,
    enqueue: impl FnOnce(OverlayReturn),
) {
    enqueue(OverlayReturn { token: common.issue(), visit: visits.issue(), app, deadline: now + OVERLAY_RETURN_BUDGET });
}

impl OverlayReturn {
    // Called after the normal matcher has consumed the common token. The
    // final deadline/generations and one nonblocking write are ordered with
    // revocation. Never hold these locks across connect, writable(), or a reply.
    fn publish<R>(self, common: &FocusTokenGate, visits: &FocusTokenGate,
                  clock: impl FnOnce() -> Instant, send: impl FnOnce() -> Option<R>) -> Option<R> {
        common.if_current(self.token.next(), || {
            visits.consume_with(self.visit, || (clock() < self.deadline).then(send).flatten()).flatten()
        }).flatten()
    }

    fn publish_for<R>(
        self, common: &FocusTokenGate, visits: &FocusTokenGate, proof: Option<&NativeFocusProof>,
        identify: impl FnOnce(u32) -> Option<Process>, clock: impl FnOnce() -> Instant,
        send: impl FnOnce() -> Option<R>,
    ) -> Option<R> {
        // Ownership can change while waiting for socket writability. Recheck
        // the original process birth, then enforce both fences and deadline
        // at the nonblocking send. No lock is held during the ownership read.
        if proof.is_some_and(|proof| !proof.still_owned(identify)) { return None; }
        self.publish(common, visits, clock, send)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn queue_overlay_focus_return(app: u32, release_keyboard_guard: impl FnOnce()) {
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    type Envelope = (OverlayReturn, std::ffi::OsString, Option<i32>);
    type Mailbox = Arc<(Mutex<Option<Envelope>>, Condvar)>;
    static BOX: OnceLock<Option<Mailbox>> = OnceLock::new();
    submit_overlay_return(&FOCUS_RETURN_GATE, &OVERLAY_VISIT_GATE, app, Instant::now(), |job| {
        // The OSK lock guards only issuance. Never hold it while retiring a
        // gyro target, starting a worker, or waiting for the mailbox.
        release_keyboard_guard();
        super::game_input::revoke();
        let Some(path) = std::env::var_os("SWAYSOCK").filter(|p| !p.is_empty()) else { return; };
        // Pin the original endpoint, not the environment at worker start.
        let peer = match std::env::var_os("AURORA_SWAY_PID") {
            None => None,
            Some(pid) => match pid.to_str().and_then(|s| s.parse::<i32>().ok()).filter(|pid| *pid > 0) {
                Some(pid) => Some(pid), None => return,
            }
        };
        let Some(mailbox) = BOX.get_or_init(|| {
            let mailbox: Mailbox = Arc::new((Mutex::new(None), Condvar::new()));
            let inbox = mailbox.clone();
            let _worker = std::thread::Builder::new().name("overlay-focus-return".into()).spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build() else { return };
                loop {
                    let (job, path, peer) = {
                        let slot = inbox.0.lock().unwrap_or_else(|e| e.into_inner());
                        let mut slot = inbox.1.wait_while(slot, |s| s.is_none()).unwrap_or_else(|e| e.into_inner());
                        slot.take().expect("mailbox signalled")
                    };
                    let _ = run_overlay_return(&rt, job, path, peer);
                }
            }).ok()?;
            Some(mailbox)
        }) else { return };
        // At most one running and one pending; a burst replaces old work.
        let mut slot = mailbox.0.lock().unwrap_or_else(|e| e.into_inner());
        if !FOCUS_RETURN_GATE.is_current(job.token) || !OVERLAY_VISIT_GATE.is_current(job.visit) { return; }
        *slot = Some((job, path, peer));
        mailbox.1.notify_one();
    });
}

#[cfg(target_os = "linux")]
fn run_overlay_return(rt: &tokio::runtime::Runtime, job: OverlayReturn, path: std::ffi::OsString, peer: Option<i32>) -> Option<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixStream;
    use tokio::time::timeout_at;
    let limit = tokio::time::Instant::from_std(job.deadline);
    let live = || Instant::now() < job.deadline && OVERLAY_VISIT_GATE.is_current(job.visit);
    if !live() || !FOCUS_RETURN_GATE.is_current(job.token) { return None; }
    let mut socket = rt.block_on(async { timeout_at(limit, UnixStream::connect(std::path::PathBuf::from(path))).await }).ok()?.ok()?;
    let cred = socket.peer_cred().ok()?;
    // SAFETY: geteuid has no preconditions. A configured supervisor PID is
    // strict, including a malformed value; never send to an unrelated peer.
    if cred.uid() != unsafe { libc::geteuid() } { return None; }
    if peer.is_some_and(|pid| cred.pid() != Some(pid)) { return None; }
    let launcher = std::process::id();
    let request = |kind: u32, payload: &[u8], native: Option<&NativeFocusProof>| -> Option<Value> {
        if !live() { return None; }
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.extend_from_slice(b"i3-ipc");
        frame.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
        frame.extend_from_slice(&kind.to_ne_bytes());
        frame.extend_from_slice(payload);
        rt.block_on(async { timeout_at(limit, async {
            if kind == FOCUS_RUN_COMMAND {
                socket.writable().await.ok()?;
                job.publish_for(&FOCUS_RETURN_GATE, &OVERLAY_VISIT_GATE, native,
                    |pid| process(pid, launcher), Instant::now,
                    || (socket.try_write(&frame).ok()? == frame.len()).then_some(()))?;
            } else {
                socket.write_all(&frame).await.ok()?;
            }
            let mut header = [0u8; 14];
            socket.read_exact(&mut header).await.ok()?;
            if &header[..6] != b"i3-ipc" || u32::from_ne_bytes(header[10..14].try_into().ok()?) != kind { return None; }
            let len = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
            if len > 2 * 1024 * 1024 { return None; }
            let mut body = vec![0u8; len];
            socket.read_exact(&mut body).await.ok()?;
            if Instant::now() >= job.deadline { return None; }
            let reply = serde_json::from_slice(&body).ok()?;
            (Instant::now() < job.deadline).then_some(reply)
        }).await.ok().flatten() })
    };
    restore_game_focus_with_token_checked(&FOCUS_RETURN_GATE, job.token, launcher, Some(job.app), true,
        |pid| process(pid, launcher), request).then_some(())
}

fn single_seat_focus(seats: &Value) -> Option<(&str, u64)> {
    let [seat] = seats.as_array()?.as_slice() else { return None };
    let name = seat["name"].as_str().filter(|s| !s.is_empty())?;
    let focus = seat["focus"].as_u64()?;
    Some((name, focus))
}

// A nonzero seat id alone is not a foreground proof: the seat and tree
// replies are independent snapshots. Require its exact visible focused leaf.
fn focus_at_seat(tree: &Value, focus: u64) -> Option<View> {
    let mut stack = vec![tree];
    let mut found = None;
    while let Some(node) = stack.pop() {
        if node["id"].as_u64() == Some(focus) {
            if found.is_some()
                || node["focused"] != true || node["visible"] == false
                || !matches!(node["type"].as_str(), Some("con" | "floating_con"))
                || !matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland"))
                || is_transient_or_placeholder_focus(node)
                || node["sticky"] == true
                || node["scratchpad_state"].as_str().is_some_and(|s| s != "none")
            {
                return None;
            }
            found = Some(View::from(node)?);
        }
        for key in ["nodes", "floating_nodes"] {
            stack.extend(node[key].as_array().into_iter().flatten());
        }
    }
    found
}

fn has_focused_foreign_or_secondary(
    root: &Value,
    launcher_pid: u32,
    target: View,
    scope: &str,
    identify: &mut impl FnMut(u32) -> Option<Process>,
) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node["focused"] == true && node["type"] != "workspace" {
            if is_secondary_surface(node) {
                return true;
            }
            if let Some(v) = View::from(node) {
                let is_home = v.pid == launcher_pid
                    && node["shell"] == "xdg_shell"
                    && node["app_id"] == "SteamInRust";
                let is_same_scope = v == target
                    || identify(v.pid).is_some_and(|p| p.scope == scope);
                if !is_home && !is_same_scope {
                    return true;
                }
            }
        }
        for key in ["nodes", "floating_nodes"] {
            stack.extend(node[key].as_array().into_iter().flatten());
        }
    }
    false
}

#[derive(Clone, Debug)]
struct NativeFocusProof {
    view: View,
    process: Process,
}

impl NativeFocusProof {
    fn still_owned(&self, identify: impl FnOnce(u32) -> Option<Process>) -> bool {
        identify(self.view.pid).as_ref() == Some(&self.process)
    }
}

fn restore_game_focus_with_token(
    gate: &FocusTokenGate,
    token: FocusToken,
    launcher_pid: u32,
    app_id: Option<u32>,
    check_seat: bool,
    identify: impl FnMut(u32) -> Option<Process>,
    mut request: impl FnMut(u32, &[u8]) -> Option<Value>,
) -> bool {
    restore_game_focus_with_token_checked(gate, token, launcher_pid, app_id, check_seat,
        identify, |kind, payload, _| request(kind, payload))
}

fn restore_game_focus_with_token_checked(
    gate: &FocusTokenGate,
    token: FocusToken,
    launcher_pid: u32,
    app_id: Option<u32>,
    check_seat: bool,
    mut identify: impl FnMut(u32) -> Option<Process>,
    mut request: impl FnMut(u32, &[u8], Option<&NativeFocusProof>) -> Option<Value>,
) -> bool {
    if !gate.is_current(token) {
        return false;
    }
    let initial_seat = if check_seat {
        let Some(seats) = request(FOCUS_GET_SEATS, &[], None) else { return false };
        let Some((name, focus)) = single_seat_focus(&seats) else { return false };
        Some((name.to_owned(), focus))
    } else {
        None
    };
    if !gate.is_current(token) {
        return false;
    }
    let Some(tree) = request(FOCUS_GET_TREE, &[], None) else {
        return false;
    };
    if !gate.is_current(token) {
        return false;
    }
    let Some((view, node, process, owned_windows)) =
        find_game_focus_candidate(&tree, launcher_pid, app_id, &mut identify)
    else { return false; };
    let native = node["shell"] == "xdg_shell";
    if native {
        // Unmapping a layer may already return the seat to this exact game.
        // If not, only our current Home may hand it back, and only when there
        // is exactly one owned Main. Never pick an alternate after a popup
        // disappears or a same-title sibling is selected.
        if process.started == 0 { return false; }
        if focused_native_view(&tree).is_some_and(|(active, _)| active == view) {
            if initial_seat.as_ref().is_some_and(|(_, focus)| *focus != view.id) {
                return false;
            }
            return gate.consume(token);
        }
        if owned_windows != 1 { return false; }
        let Some(anchor) = native_return_from_home(&tree, view, launcher_pid) else { return false; };
        if initial_seat.as_ref().is_some_and(|(_, focus)| *focus != anchor.0.id) {
            return false;
        }
        if !gate.is_current(token) {
            return false;
        }
        let Some(next) = request(FOCUS_GET_TREE, &[], None) else { return false; };
        if !gate.is_current(token) {
            return false;
        }
        let Some((current, current_node, current_process, count)) =
            find_game_focus_candidate(&next, launcher_pid, app_id, &mut identify)
        else { return false; };
        if current != view || current_node["shell"] != "xdg_shell" || current_process != process {
            return false;
        }
        if focused_native_view(&next).is_some_and(|(active, scene)| active == view && scene.workspace == Some(anchor.1)) {
            if check_seat {
                let Some(seats) = request(FOCUS_GET_SEATS, &[], None) else { return false };
                let Some((name, focus)) = single_seat_focus(&seats) else { return false };
                if initial_seat.as_ref().is_some_and(|(orig, _)| orig.as_str() != name) || focus != view.id {
                    return false;
                }
            }
            // A successful no-command handoff must also describe the same
            // process after the seat round trip, not a recycled PID.
            if check_seat && identify(view.pid).as_ref() != Some(&process) { return false; }
            return gate.consume(token);
        }
        if count != 1 || native_return_from_home(&next, view, launcher_pid) != Some(anchor) {
            return false;
        }
        if check_seat {
            let Some(seats) = request(FOCUS_GET_SEATS, &[], None) else { return false };
            let Some((name, focus)) = single_seat_focus(&seats) else { return false };
            if initial_seat.as_ref().is_some_and(|(orig, _)| orig.as_str() != name) || focus != anchor.0.id {
                return false;
            }
        }
    } else if check_seat {
        // XWayland was using only the first tree/seat and carried no process
        // birth to the writable boundary. A newer game, OSK or seat can take
        // over while the independent event listener is still draining.
        let Some((seat, focus)) = initial_seat.as_ref() else { return false };
        let Some(origin) = focus_at_seat(&tree, *focus) else { return false };
        if process.started == 0
            || has_focused_foreign_or_secondary(&tree, launcher_pid, view, &process.scope, &mut identify)
        {
            return false;
        }
        if origin == view {
            if identify(view.pid).as_ref() != Some(&process) { return false; }
            return gate.consume(token);
        }
        if !gate.is_current(token) { return false; }
        let Some(next) = request(FOCUS_GET_TREE, &[], None) else { return false; };
        if !gate.is_current(token) { return false; }
        let Some((current, current_node, current_process, _)) =
            find_game_focus_candidate(&next, launcher_pid, app_id, &mut identify)
        else { return false; };
        if current != view || current_node["shell"] != "xwayland" || current_process != process
            || has_focused_foreign_or_secondary(&next, launcher_pid, view, &process.scope, &mut identify)
        {
            return false;
        }
        let Some(seats) = request(FOCUS_GET_SEATS, &[], None) else { return false; };
        let Some((name, focus)) = single_seat_focus(&seats) else { return false; };
        let Some(current_focus) = focus_at_seat(&next, focus) else { return false; };
        if name != seat || (current_focus != origin && current_focus != view) { return false; }
        if current_focus == view {
            if identify(view.pid).as_ref() != Some(&process) { return false; }
            return gate.consume(token);
        }
    }
    let native_proof = (native || check_seat).then(|| NativeFocusProof { view, process });
    // The final seat query can outlive a process generation even when its
    // focus ID still refers to Home. Do not authorize a command from that
    // stale tree. The asynchronous caller also rechecks at publication.
    if check_seat && native_proof.as_ref().is_some_and(|proof| !proof.still_owned(&mut identify)) {
        return false;
    }
    if !gate.consume(token) {
        return false;
    }
    let command = format!("[con_id={} pid={}] focus", view.id, view.pid);
    request(FOCUS_RUN_COMMAND, command.as_bytes(), native_proof.as_ref()).is_some_and(|reply| {
        if native {
            reply.as_array().is_some_and(|rows| rows.len() == 1 && rows[0]["success"] == true)
        } else {
            reply[0]["success"] == true
        }
    })
}

#[cfg(test)]
fn restore_game_focus(
    launcher_pid: u32,
    app_id: Option<u32>,
    identify: impl FnMut(u32) -> Option<Process>,
    request: impl FnMut(u32, &[u8]) -> Option<Value>,
) -> bool {
    let gate = FocusTokenGate::new();
    let token = gate.issue();
    restore_game_focus_with_token(&gate, token, launcher_pid, app_id, false, identify, request)
}

/// Restore the unique Sway game view using its numeric container and PID.
/// An unverified or ambiguous scene must not issue a focus command.
#[cfg(target_os = "linux")]
pub(crate) fn restore_game_focus_via_sway(app_id: Option<u32>) -> bool {
    // Focus restoration is not a gyro grant. Retire the old target and any
    // older focus-return token before leaving the menu.
    super::game_input::revoke();
    let token = FOCUS_RETURN_GATE.issue();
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
    restore_game_focus_with_token(
        &FOCUS_RETURN_GATE,
        token,
        launcher,
        app_id,
        true,
        |pid| process(pid, launcher),
        request,
    )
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
    fn w32_unknown_fullscreen_event_does_not_consume_real_tiled_edge() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, game_process);
        let event = |change, mode| json!({"change":change,"container":{
            "id":GAME.id,"pid":GAME.pid,"type":"con","shell":"xdg_shell","app_id":"steam_app_42",
            "focused":true,"rect":{"width":960,"height":1080},"fullscreen_mode":mode}});
        watch.event(&event("new", json!(1)), now);
        assert_eq!(watch.event(&event("fullscreen_mode", Value::Null), now), None);
        assert_eq!(watch.event(&event("fullscreen_mode", json!(0)), now),
            Some(Reason::PromoteGameFullscreen { game: GAME }));
        assert_eq!(watch.event(&event("fullscreen_mode", json!(0)), now), None);
        watch.event(&event("fullscreen_mode", json!(1)), now);
        watch.event(&event("fullscreen_mode", json!(2)), now);
        assert_eq!(watch.event(&event("fullscreen_mode", json!(0)), now), None);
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
    fn unscoped_steam_labels_never_trigger_a_handoff() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, |_| None);
        for change in ["new", "floating", "title", "focus", "fullscreen_mode", "close"] {
            let event = json!({"change":change,"container":{"id": GAME.id,"pid": GAME.pid,
                "shell":"xwayland","type":"floating_con","fullscreen_mode":0,
                "window_properties":{"class":"steam_app_553420"},"rect":{"width":1920,"height":1080}}});
            assert_eq!(watch.event(&event, now), None);
        }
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
                        "class": "steam_app_42",
                        "instance": "steam_app_42",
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
        assert_eq!(why, Reason::PromoteGameFullscreen { game: GAME });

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

        // The Witness-style config window stays behind the fullscreen game.
        // Even an urgent helper is harmless only if it is tracked and still
        // the same small launcher belonging to the exact same launch scope.
        let mut companion = floating_tree["floating_nodes"][0].clone();
        companion["id"] = json!(217);
        companion["focused"] = json!(false);
        companion["urgent"] = json!(true);
        companion["window_properties"]["class"] = json!("steam_app_42");
        companion["rect"] = json!({"width":480,"height":300});
        companion["geometry"] = companion["rect"].clone();
        let mut with_launcher = floating_tree;
        with_launcher["floating_nodes"].as_array_mut().unwrap().push(companion.clone());
        assert_eq!(watch.select(&with_launcher, why, now), None);
        let _ = watch.event(&json!({"change":"new","container":companion}), now);
        assert_eq!(watch.select(&with_launcher, why, now), Some(GAME));
        with_launcher["floating_nodes"][1]["window_properties"]["class"] = json!("steam_app_99");
        assert_eq!(watch.select(&with_launcher, why, now), None);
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
    fn w53_native_overlay_close_does_not_wait_for_sway_queries() {
        use std::cell::Cell;
        let start = Instant::now();
        let home = json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
            "visible":true,"app_id":"SteamInRust"});
        let main = json!({"id":201,"pid":8123,"type":"con","shell":"xdg_shell","app_id":"VVVVVV",
            "fullscreen_mode":0,"focused":false,"rect":{"width":960,"height":1080}});
        for scenario in ["timely", "timeout", "menu", "replacement", "seat", "late-reopen", "late-common", "late-clock"] {
            let common = FocusTokenGate::new();
            let visits = FocusTokenGate::new();
            let clock = Cell::new(start);
            let mut pending = None;
            let mut trace = Vec::new();
            let mut sent = Vec::new();
            // Production close submits only this envelope. The compositor/clock
            // are not available to the caller; no query is made until dispatch.
            submit_overlay_return(&common, &visits, 70300, start, |job| pending = Some(job));
            assert!(trace.is_empty() && sent.is_empty() && clock.get() == start);
            let job = pending.take().unwrap();
            let identify = |pid| (pid == 8123).then(|| Process::test_game("app.slice/app-aurora-game70300-57.scope",1));
            let ok = restore_game_focus_with_token(&common, job.token, APP, Some(job.app), true, identify, |kind, payload| {
                if kind == FOCUS_RUN_COMMAND {
                    if scenario == "late-reopen" { visits.revoke(); }
                    if scenario == "late-common" { common.revoke(); }
                    if scenario == "late-clock" { clock.set(job.deadline); }
                    return job.publish(&common, &visits, || clock.get(), || {
                        sent.push(String::from_utf8(payload.to_vec()).unwrap());
                        Some(json!([{"success":true}]))
                    });
                }
                if !visits.is_current(job.visit) || clock.get() >= job.deadline { return None; }
                trace.push(kind);
                clock.set(clock.get()+Duration::from_millis(if scenario=="timeout" {70} else {55}));
                if clock.get() >= job.deadline { return None; }
                if trace.len()==3 && scenario=="menu" { common.revoke(); }
                match kind {
                    FOCUS_GET_SEATS => Some(json!([{"name": if trace.len()==4 && scenario=="seat" {"new-seat"} else {"seat0"}, "focus":11}])),
                    FOCUS_GET_TREE => {
                        let mut view = main.clone();
                        if trace.len()==3 && scenario=="replacement" { view["id"]=202.into(); }
                        Some(json!({"type":"root","nodes":[{"type":"workspace","id":10,"nodes":[home.clone(),view]}]}))
                    }
                    _ => panic!("unexpected query"),
                }
            });
            assert_eq!(ok, scenario=="timely", "{scenario}");
            if ok {
                assert_eq!(trace, [FOCUS_GET_SEATS,FOCUS_GET_TREE,FOCUS_GET_TREE,FOCUS_GET_SEATS]);
                assert_eq!(clock.get()-start,Duration::from_millis(220));
                assert_eq!(sent,["[con_id=201 pid=8123] focus"]);
                assert!(job.publish(&common,&visits,||clock.get(),||Some(())).is_none());
            } else { assert!(sent.is_empty(), "{scenario}"); }
        }
    }


    #[test]
    fn w53_m43j_native_return_rechecks_birth_after_seat_and_before_publish() {
        use std::cell::Cell;
        let start = Instant::now();
        let home = json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
            "visible":true,"app_id":"SteamInRust"});
        let main = json!({"id":201,"pid":8123,"type":"con","shell":"xdg_shell","app_id":"steam_app_42",
            "fullscreen_mode":0,"focused":false,"visible":true,
            "rect":{"width":1920,"height":1080}});
        for scenario in ["stable", "first-popup", "replacement", "second-birth",
            "final-seat-birth", "final-seat-gone", "writable-birth", "writable-menu"] {
            let common = FocusTokenGate::new();
            let visits = FocusTokenGate::new();
            let mut queued = None;
            submit_overlay_return(&common, &visits, 42, start, |job| queued = Some(job));
            let job = queued.unwrap();
            let birth = Cell::new(Some(1));
            let identify = |pid| (pid == 8123).then(|| birth.get()).flatten()
                .map(|started| Process::test_game("app.slice/app-aurora-game42-57.scope", started));
            let mut gets = 0;
            let mut seats = 0;
            let mut attempts = 0;
            let mut sent = Vec::new();
            let ok = restore_game_focus_with_token_checked(&common, job.token, APP, Some(job.app), true,
                identify, |kind, payload, proof| match kind {
                FOCUS_GET_SEATS => {
                    seats += 1;
                    if seats == 2 && scenario == "final-seat-birth" { birth.set(Some(2)); }
                    if seats == 2 && scenario == "final-seat-gone" { birth.set(None); }
                    Some(json!([{"name":"seat0","focus":if seats == 1 && scenario == "first-popup" { 18 } else { 11 }}]))
                }
                FOCUS_GET_TREE => {
                    gets += 1;
                    let mut target = main.clone();
                    let mut current = home.clone();
                    let mut floating = Vec::new();
                    if gets == 1 && scenario == "first-popup" {
                        current["focused"] = false.into();
                        floating.push(json!({"id":18,"pid":APP,"type":"floating_con","shell":"xdg_shell",
                            "xdg_role":"xdg_popup","visible":true,"focused":true}));
                    }
                    if gets == 2 && scenario == "replacement" { target["id"] = 202.into(); }
                    if gets == 2 && scenario == "second-birth" { birth.set(Some(2)); }
                    Some(json!({"type":"root","nodes":[{"type":"workspace","id":10,"visible":true,
                        "nodes":[current,target],"floating_nodes":floating}]}))
                }
                FOCUS_RUN_COMMAND => {
                    attempts += 1;
                    // Same boundary as run_overlay_return after socket.writable().
                    if scenario == "writable-birth" { birth.set(Some(2)); }
                    if scenario == "writable-menu" { visits.revoke(); }
                    let proof = proof.expect("native command must carry the sampled original birth");
                    job.publish_for(&common, &visits, Some(proof), identify, || start, || {
                        sent.push(String::from_utf8(payload.to_vec()).unwrap());
                        Some(json!([{"success":true}]))
                    })
                }
                _ => panic!("unexpected Sway request"),
            });
            assert_eq!(ok, scenario == "stable", "{scenario}");
            let expected_attempts = usize::from(matches!(scenario, "stable" | "writable-birth" | "writable-menu"));
            assert_eq!(attempts, expected_attempts, "{scenario}");
            if ok {
                assert_eq!((gets, seats), (2, 2));
                assert_eq!(sent, ["[con_id=201 pid=8123] focus"]);
                assert!(job.publish(&common, &visits, || start, || Some(())).is_none());
            } else {
                assert!(sent.is_empty(), "{scenario}: no physical focus command");
            }
        }
    }


    #[test]
    fn w53_m43j_final_seat_recycled_pid_never_sends_focus() {
        use std::cell::Cell;
        let tree = json!({"type":"root","nodes":[{"type":"workspace","id":10,"visible":true,"nodes":[
            {"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
                "visible":true,"app_id":"SteamInRust"},
            {"id":201,"pid":8123,"type":"con","shell":"xdg_shell","app_id":"steam_app_42",
                "focused":false,"fullscreen_mode":0,"visible":true,"rect":{"width":1920,"height":1080}}
        ]}]});
        for replacement_birth in [None, Some(1), Some(2)] {
            let gate = FocusTokenGate::new();
            let token = gate.issue();
            let birth = Cell::new(Some(1));
            let mut seats = 0;
            let mut commands = Vec::new();
            let ok = restore_game_focus_with_token(&gate, token, APP, Some(42), true,
                |pid| (pid == 8123).then(|| birth.get()).flatten()
                    .map(|stamp| Process::test_game("app.slice/app-aurora-game42-57.scope", stamp)),
                |kind, payload| match kind {
                    FOCUS_GET_SEATS => {
                        seats += 1;
                        if seats == 2 { birth.set(replacement_birth); }
                        Some(json!([{"name":"seat0","focus":11}]))
                    }
                    FOCUS_GET_TREE => Some(tree.clone()),
                    FOCUS_RUN_COMMAND => {
                        commands.push(String::from_utf8(payload.to_vec()).unwrap());
                        Some(json!([{"success":true}]))
                    }
                    _ => panic!("unexpected request"),
                });
            assert_eq!(seats, 2);
            assert_eq!(ok, replacement_birth == Some(1), "{replacement_birth:?}");
            if replacement_birth == Some(1) {
                assert_eq!(commands, ["[con_id=201 pid=8123] focus"]);
            } else {
                assert!(commands.is_empty(), "{replacement_birth:?}");
            }
        }
    }

    #[test]
    fn restore_focus_traces_native_home_handoff_and_never_displaces_another_active_window() {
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
        let home = json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
            "visible":true,"app_id":"SteamInRust"});
        let inactive = { let mut w = unrelated.clone(); w["focused"] = false.into(); w };
        for nodes in [vec![home.clone(), native.clone(), inactive.clone()],
                      vec![inactive.clone(), native.clone(), home.clone()]] {
            let tree = json!({"type":"root","nodes":[{"type":"workspace","id":10,"nodes":nodes}]});
            let (ok, trace) = restore_trace(&tree, Some(APP_ID), live_process);
            assert!(ok);
            assert_eq!(trace, [
                (FOCUS_GET_TREE, String::new()), (FOCUS_GET_TREE, String::new()),
                (FOCUS_RUN_COMMAND, "[con_id=201 pid=8123] focus".to_owned())
            ]);
        }
        let other_active = json!({"type":"root","nodes":[{"type":"workspace","id":10,
            "nodes":[native.clone(),unrelated.clone()]}]});
        assert_eq!(restore_trace(&other_active, Some(APP_ID), live_process),
            (false, vec![(FOCUS_GET_TREE, String::new())]));
        // A same-scope fullscreen sibling Main window (multi-window launcher +
        // game child) deterministically selects the active fullscreen surface
        // regardless of tree order, while foreign-scope ambiguity (app_id=None
        // across two distinct verified scopes) still refuses to guess.
        let mut twin = native.clone();
        twin["id"] = json!(202);
        twin["fullscreen_mode"] = json!(1);
        twin["focused"] = json!(true);
        for nodes in [[native.clone(), twin.clone()], [twin.clone(), native.clone()]] {
            let tree = json!({"type":"root","nodes":nodes});
            let (ok, trace) = restore_trace(&tree, Some(APP_ID), live_process);
            assert!(ok);
            // Already on the exact current game; no command is necessary.
            assert_eq!(trace, [(FOCUS_GET_TREE, String::new())]);
        }
        let foreign_ambiguous = json!({"type":"root","nodes":[{"type":"workspace","nodes":[native, unrelated.clone()]}]});
        let (ok, trace) = restore_trace(&foreign_ambiguous, None, live_process);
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
    fn native_return_aborts_on_popup_focus_container_replacement_or_owner_change() {
        let home = json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
            "visible":true,"app_id":"SteamInRust"});
        let game = json!({"id":12,"pid":8123,"type":"con","shell":"xdg_shell",
            "visible":true,"fullscreen_mode":0,"app_id":"steam_app_42","name":"Same title",
            "rect":{"x":0,"y":0,"width":1920,"height":1080}});
        let tree = |nodes, floats| json!({"type":"root","nodes":[{"type":"workspace",
            "id":10,"visible":true,"nodes":nodes,"floating_nodes":floats}]});
        let initial = tree(vec![home.clone(), game.clone()], vec![]);
        let mut popup = game.clone();
        popup["id"] = 18.into();
        popup["focused"] = true.into();
        popup["xdg_role"] = "xdg_popup".into();
        let mut no_home = home.clone();
        no_home["focused"] = false.into();
        let mut replacement = game.clone();
        replacement["id"] = 13.into();
        let mut other_home = home.clone();
        other_home["id"] = 14.into();
        let cases = [
            (tree(vec![no_home.clone(), game.clone()], vec![popup.clone()]), initial.clone(), [1, 1], false, 1),
            (initial.clone(), tree(vec![no_home, game.clone()], vec![popup]), [1, 1], false, 2),
            (initial.clone(), tree(vec![home.clone(), replacement.clone()], vec![]), [1, 1], false, 2),
            (initial.clone(), initial.clone(), [1, 2], false, 2),
            (initial.clone(), tree(vec![other_home, game.clone()], vec![]), [1, 1], false, 2),
            (tree(vec![home.clone(), game.clone(), replacement], vec![]), initial.clone(), [1, 1], false, 1),
            (tree(vec![home, game.clone(), json!({"type":"con","id":12})], vec![]), initial.clone(), [1, 1], false, 1),
            (initial.clone(), initial, [1, 1], true, 2),
        ];
        for (first, last, stamps, want, gets) in cases {
            let mut samples = [first, last].into_iter();
            let mut owners = stamps.into_iter();
            let mut trace = Vec::new();
            let ok = restore_game_focus(APP, Some(42), |pid| {
                assert_eq!(pid, 8123);
                Some(Process::test_game("app.slice/app-aurora-game42-57.scope", owners.next()?))
            }, |kind, payload| {
                trace.push(kind);
                match kind {
                    FOCUS_GET_TREE => samples.next(),
                    FOCUS_RUN_COMMAND => {
                        assert_eq!(payload, b"[con_id=12 pid=8123] focus");
                        Some(json!([{"success":true}]))
                    }
                    _ => panic!("unexpected request"),
                }
            });
            assert_eq!(ok, want);
            assert_eq!(trace.iter().filter(|&&kind| kind == FOCUS_GET_TREE).count(), gets);
            assert_eq!(trace.iter().filter(|&&kind| kind == FOCUS_RUN_COMMAND).count(), if want { 1 } else { 0 });
        }
    }

    #[test]
    fn restore_never_follows_an_inactive_or_ambiguous_workspace() {
        let home = json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
                          "app_id":"SteamInRust","urgent":true});
        let game = json!({"id":12,"pid":8123,"type":"floating_con","shell":"xwayland","focused":false,
                          "window_properties":{"class":"steam_app_42"},"rect":{"width":1280,"height":720}});
        let identify = |pid| (pid == 8123).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 1));
        let mut tree = json!({"type":"root","nodes":[{"type":"workspace","nodes":[home]},
                                                  {"type":"workspace","floating_nodes":[game]}]});
        assert_eq!(restore_trace(&tree, Some(42), identify), (false, vec![(FOCUS_GET_TREE, String::new())]));
        tree["nodes"][1]["floating_nodes"][0]["focused"] = json!(true);
        assert_eq!(find_game_focus_view(&tree, APP, Some(42), identify), None);
        tree["nodes"][0]["nodes"][0]["focused"] = json!(false);
        assert_eq!(find_game_focus_view(&tree, APP, Some(42), identify), Some(View { id:12, pid:8123 }));
    }

    #[test]
    fn restore_focus_rejects_unowned_labels_even_when_unique() {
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
            None
        );
        assert_eq!(find_game_focus_view(&tree, APP, Some(553420), |_| None), None);
    }

    #[test]
    fn restore_focus_refuses_same_app_from_other_aurora_and_external_labels() {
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
                launch_scope(raw, APP).map(|scope| Process::test_game(scope, u64::from(pid)))
            };
            for (nodes, expected) in [
                (vec![foreign.clone(), own.clone()], Some("[con_id=31 pid=301] focus")),
                (vec![foreign.clone()], None),
                (vec![external.clone(), foreign.clone()], None),
                (vec![own.clone(), external.clone()], Some("[con_id=31 pid=301] focus")),
            ] {
                let mut nodes = nodes;
                nodes.push(json!({"id":11,"pid":APP,"type":"con","shell":"xdg_shell",
                    "focused":true,"visible":true,"app_id":"SteamInRust"}));
                let tree = json!({"type":"root","nodes":[{"type":"workspace","id":10,"nodes":nodes}]});
                let (ok, trace) = restore_trace(&tree, Some(42), identify_fixture);
                let mut wanted = vec![(FOCUS_GET_TREE, String::new())];
                if let Some(expected) = expected {
                    wanted.push((FOCUS_GET_TREE, String::new()));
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
            "nodes": [{"type":"workspace","id":10,"nodes":[
                {"id":11,"pid":APP,"type":"con","shell":"xdg_shell","focused":true,
                 "visible":true,"app_id":"SteamInRust"},
                {"id": 41, "pid": 401, "type": "con", "shell": "xdg_shell",
                 "app_id": "VVVVVV", "fullscreen_mode": 0},
                {"id": 99, "pid": 999, "type": "con", "shell": "xdg_shell",
                 "app_id": "OtherWindow", "fullscreen_mode": 1}
            ]}]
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
                (FOCUS_GET_TREE, String::new()), (FOCUS_GET_TREE, String::new()),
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
        assert_eq!(find_game_focus_view(&tree, APP, Some(553420), external), None);
        assert_eq!(find_game_focus_view(&tree, APP, None, external), None);
    }

    #[test]
    fn find_game_focus_view_tolerates_same_scope_main_siblings_and_rejects_foreign_and_non_main() {
        let same_scope = |pid| match pid {
            201 | 202 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", u64::from(pid))),
            203 => Some(Process {
                scope: "app.slice/app-aurora-game42-57.scope".to_owned(),
                started: 203,
                console: true,
            }),
            901 => Some(Process::test_game("app.slice/app-aurora-game99-57.scope", 901)),
            _ => None,
        };
        let parent = json!({
            "id": 216, "pid": 201, "type": "con", "shell": "xdg_shell",
            "app_id": "generic-parent", "fullscreen_mode": 0, "focused": false, "visible": false,
            "rect": {"width": 1920, "height": 1080}
        });
        let child = json!({
            "id": 220, "pid": 202, "type": "con", "shell": "xdg_shell",
            "app_id": "generic-child", "fullscreen_mode": 1, "focused": false, "visible": true,
            "rect": {"width": 1920, "height": 1080}
        });
        let dialog = json!({
            "id": 221, "pid": 202, "type": "floating_con", "shell": "xwayland",
            "fullscreen_mode": 0, "focused": false, "visible": true,
            "window_properties": {"class": "steam_app_42", "window_type": "dialog", "transient_for": 220},
            "rect": {"width": 1280, "height": 720}
        });
        let placeholder = json!({
            "id": 222, "pid": 202, "type": "floating_con", "shell": "xwayland",
            "fullscreen_mode": 0, "focused": false, "visible": true,
            "rect": {"width": 1, "height": 1}
        });
        let tiny = json!({
            "id": 223, "pid": 202, "type": "con", "shell": "xdg_shell",
            "fullscreen_mode": 0, "focused": false, "visible": true,
            "rect": {"width": 32, "height": 32}
        });
        let small_float = json!({
            "id": 224, "pid": 202, "type": "floating_con", "shell": "xdg_shell",
            "fullscreen_mode": 0, "focused": false, "visible": true,
            "rect": {"width": 640, "height": 400}
        });
        let portrait_float = json!({
            "id": 225, "pid": 202, "type": "floating_con", "shell": "xdg_shell",
            "fullscreen_mode": 0, "focused": false, "visible": true,
            "rect": {"width": 600, "height": 960}
        });
        let console_proc = json!({
            "id": 226, "pid": 203, "type": "con", "shell": "xwayland",
            "fullscreen_mode": 1, "focused": false, "visible": true,
            "rect": {"width": 1920, "height": 1080}
        });
        let console_class = json!({
            "id": 227, "pid": 202, "type": "con", "shell": "xwayland",
            "fullscreen_mode": 1, "focused": false, "visible": true,
            "window_properties": {"class": "wineconsole.exe", "window_type": "normal", "transient_for": null},
            "rect": {"width": 1920, "height": 1080}
        });
        let conhost_class = json!({
            "id": 228, "pid": 202, "type": "con", "shell": "xwayland",
            "fullscreen_mode": 1, "focused": false, "visible": true,
            "window_properties": {"class": "conhost.exe", "window_type": "normal", "transient_for": null},
            "rect": {"width": 1920, "height": 1080}
        });

        // Multi-window same-scope tree with companions picks fullscreen child Main regardless of order.
        for nodes in [
            vec![parent.clone(), child.clone(), tiny.clone(), console_proc.clone(), console_class.clone(), conhost_class.clone()],
            vec![child.clone(), parent.clone(), tiny.clone(), console_proc.clone(), console_class.clone(), conhost_class.clone()],
        ] {
            let tree = json!({
                "type": "root",
                "nodes": [{
                    "type": "workspace",
                    "nodes": nodes,
                    "floating_nodes": [dialog.clone(), placeholder.clone(), small_float.clone(), portrait_float.clone()]
                }]
            });
            assert_eq!(find_game_focus_view(&tree, APP, Some(42), same_scope), Some(View { id: 220, pid: 202 }));
            assert_eq!(find_game_focus_view(&tree, APP, None, same_scope), Some(View { id: 220, pid: 202 }));
        }

        // Non-Main surfaces alone are NEVER selected as focus targets.
        for rejected in [dialog, placeholder, tiny, small_float, portrait_float, console_proc, console_class, conhost_class] {
            let tree = json!({"type": "root", "nodes": [{"type": "workspace", "nodes": [rejected.clone()]}]});
            assert_eq!(find_game_focus_view(&tree, APP, Some(42), same_scope), None, "{rejected}");
        }

        // Foreign-scope co-resident makes app_id=None ambiguous, while explicit app_id still resolves.
        let foreign = json!({
            "id": 900, "pid": 901, "type": "con", "shell": "xdg_shell",
            "app_id": "foreign-game", "fullscreen_mode": 0, "focused": false, "visible": true,
            "rect": {"width": 1920, "height": 1080}
        });
        let mixed = json!({
            "type": "root",
            "nodes": [{"type": "workspace", "nodes": [parent, child, foreign]}]
        });
        assert_eq!(find_game_focus_view(&mixed, APP, None, same_scope), None);
        assert_eq!(find_game_focus_view(&mixed, APP, Some(42), same_scope), Some(View { id: 220, pid: 202 }));
    }
}

#[cfg(test)]
mod m48a_wayland_guide_tests {
    use super::*;
    use serde_json::json;

    const LAUNCHER: u32 = 57;
    const GAME: View = View { id: 1225, pid: 201 };

    fn identify(pid: u32) -> Option<Process> {
        (pid == GAME.pid).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17))
    }

    fn tree(shell: &str, phase: MenuPhase, x: i64, y: i64, width: i64, height: i64, strip: i64) -> Value {
        let rect = json!({"x":x,"y":y,"width":width,"height":height});
        let mut game = json!({
            "id":GAME.id,"pid":GAME.pid,"type":"con","shell":shell,
            "visible":true,"focused":phase != MenuPhase::Exclusive,
            "fullscreen_mode":u8::from(phase == MenuPhase::Before),
            "border":"none","deco_rect":{"height":0},"nodes":[],"floating_nodes":[],
            "rect":{"x":x,"y":y+strip,"width":width,"height":height-strip}
        });
        if shell == "xdg_shell" {
            game["app_id"] = json!("steam_app_42");
        } else {
            game["window"] = json!(4225);
            game["window_properties"] = json!({"class":"steam_app_42","window_type":"normal"});
        }
        let home = json!({
            "id":1218,"pid":LAUNCHER,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":0,"visible":false,"focused":false,
            "rect":rect.clone()
        });
        json!({
            "type":"root","id":1,"focus":[2],"nodes":[{
                "type":"output","id":2,"name":"DSI-1","active":true,"current_workspace":"1",
                "focus":[4],"rect":rect.clone(),"nodes":[{
                    "type":"workspace","id":4,"name":"1","output":"DSI-1","visible":true,
                    "layout":"stacked","rect":rect,"focus":[GAME.id,1218],"nodes":[home,game]
                }]
            }]
        })
    }

    fn observe(tree: &Value, phase: MenuPhase, original: Option<&MenuFullscreen>) -> Option<MenuFullscreen> {
        // Same selectors as managed_menu_scene, without writing its global test fence.
        menu_scene_on(tree, super::super::ipc::active_workspace_one(tree)?, LAUNCHER, original, phase, identify)
    }

    #[test]
    fn m48a_menu_output_reflow_cannot_resume_an_old_fullscreen_witness() {
        for shell in ["xwayland", "xdg_shell"] {
            let before = tree(shell, MenuPhase::Before, 0, 0, 1920, 1080, 0);
            let original = observe(&before, MenuPhase::Before, None).expect("stable original");
            assert_eq!(original.game, GAME);
            let mut stale_admitted = Vec::new();
            for phase in [MenuPhase::Before, MenuPhase::Exclusive, MenuPhase::Returned] {
                let strip = if phase == MenuPhase::Before { 0 } else { 24 };
                for (x, y, width, height) in [(0, 0, 960, 1080), (-64, 0, 1920, 1080), (0, 0, 1920, 720)] {
                    let moved = tree(shell, phase, x, y, width, height, strip);
                    if observe(&moved, phase, Some(&original)).is_some() {
                        stale_admitted.push((phase,x,y,width,height));
                    }
                    if phase == MenuPhase::Before {
                        assert!(observe(&moved, phase, None).is_some(), "fresh geometry is permitted");
                    }
                }
            }
            assert!(stale_admitted.is_empty(), "{shell}: stale reflow witnesses {stale_admitted:?}");
        }
    }

    #[test]
    fn m48a_guide_qam_cancel_and_target_close_keep_full_width_or_decline() {
        for shell in ["xwayland", "xdg_shell"] {
            // Two stable open/close cycles with distinct layer geometry. GET_TREE cannot
            // witness which layer owns keyboard focus; that live check stays with the caller.
            for strip in [0, 24] {
                let before = tree(shell, MenuPhase::Before, 0, 0, 1920, 1080, 0);
                let original = observe(&before, MenuPhase::Before, None).unwrap();
                let during = tree(shell, MenuPhase::Exclusive, 0, 0, 1920, 1080, strip);
                assert!(observe(&during, MenuPhase::Exclusive, Some(&original)).is_some());
                assert!(observe(&during, MenuPhase::Returned, Some(&original)).is_none());
                let returned = tree(shell, MenuPhase::Returned, 0, 0, 1920, 1080, strip);
                assert_eq!(&observe(&returned, MenuPhase::Returned, Some(&original)).unwrap(), &original);

                let mut narrow = returned.clone();
                narrow["nodes"][0]["nodes"][0]["nodes"][1]["rect"]["width"] = json!(960);
                assert!(observe(&narrow, MenuPhase::Returned, Some(&original)).is_none());

                let mut popup = returned.clone();
                popup["nodes"][0]["nodes"][0]["nodes"][1]["popup"] = json!(true);
                assert!(observe(&popup, MenuPhase::Returned, Some(&original)).is_none());
                assert!(observe(&returned, MenuPhase::Returned, Some(&original)).is_some());

                let mut closed = returned.clone();
                closed["nodes"][0]["nodes"][0]["nodes"].as_array_mut().unwrap().pop();
                assert!(observe(&closed, MenuPhase::Returned, Some(&original)).is_none());

                let mut successor = returned.clone();
                successor["nodes"][0]["nodes"][0]["nodes"][1]["id"] = json!(1226);
                successor["nodes"][0]["nodes"][0]["focus"][0] = json!(1226);
                assert!(observe(&successor, MenuPhase::Returned, Some(&original)).is_none());
            }
        }
    }

    #[test]
    fn m48k_global_fullscreen_on_a_structural_stack_retires_menu_observation() {
        fn with_stack(shell: &str, phase: MenuPhase, mode: u8) -> Value {
            let mut snapshot = tree(shell, phase, 0, 0, 1920, 1080, 0);
            let ws = &mut snapshot["nodes"][0]["nodes"][0];
            let children = ws["nodes"].take();
            ws["focus"] = json!([1219]);
            ws["nodes"] = json!([{
                "id": 1219, "type": "con", "layout": "stacked",
                "fullscreen_mode": mode, "focus": [GAME.id, 1218],
                "nodes": children, "floating_nodes": []
            }]);
            snapshot
        }

        for shell in ["xdg_shell", "xwayland"] {
            let before = with_stack(shell, MenuPhase::Before, 0);
            let original = observe(&before, MenuPhase::Before, None).expect("live full-width game");
            for phase in [MenuPhase::Before, MenuPhase::Exclusive, MenuPhase::Returned] {
                let stable = with_stack(shell, phase, 0);
                assert_eq!(observe(&stable, phase, Some(&original)), Some(original.clone()));
                let occupied = with_stack(shell, phase, 2);
                assert!(observe(&occupied, phase, Some(&original)).is_none(),
                    "{shell} {phase:?}: structural global fullscreen must block a menu scene");
            }

            let returned = with_stack(shell, MenuPhase::Returned, 0);
            let reused = |pid| {
                (pid == GAME.pid).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 18))
            };
            let ws = super::super::ipc::active_workspace_one(&returned).unwrap();
            assert!(menu_scene_on(&returned, ws, LAUNCHER, Some(&original), MenuPhase::Returned, reused).is_none(),
                "{shell}: same container and PID but a new process generation");
        }
    }

    #[test]
    fn m48k_structural_global_fullscreen_in_floating_subtree_blocks_return() {
        let shell = "xdg_shell";
        let before = tree(shell, MenuPhase::Before, 0, 0, 1920, 1080, 0);
        let original = observe(&before, MenuPhase::Before, None).unwrap();
        let mut returned = tree(shell, MenuPhase::Returned, 0, 0, 1920, 1080, 24);
        // A second workspace's floating container does not occur on the
        // remembered root path. Only its global mode makes it obstruct return.
        returned["nodes"][0]["nodes"].as_array_mut().unwrap().push(json!({
            "id": 51, "name": "2", "type": "workspace", "nodes": [],
            "floating_nodes": [{"id": 53, "type": "floating_con", "fullscreen_mode": 0,
                "nodes": [{"id": 54, "pid": 188, "type": "con", "shell": "xdg_shell",
                    "focused": false, "visible": false, "fullscreen_mode": 0}]
            }]
        }));
        assert!(observe(&returned, MenuPhase::Returned, Some(&original)).is_some());
        returned["nodes"][0]["nodes"][1]["floating_nodes"][0]["fullscreen_mode"] = json!(2);
        assert!(observe(&returned, MenuPhase::Returned, Some(&original)).is_none(),
            "structural global fullscreen anywhere in the snapshot blocks restoration");
    }
}

#[cfg(test)]
mod m49x_overlay_focus_tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    const LAUNCHER: u32 = 57;
    const PID: u32 = 8123;
    const APP: u32 = 42;
    const HOME: u64 = 11;
    const GAME: u64 = 201;
    fn tree(focus:u64, replacement:bool) -> Value {
        let game = json!({"id":GAME,"pid":PID,"type":"con","shell":"xwayland",
            "window_properties":{"class":"steam_app_42","window_type":"normal"},
            "visible":true,"focused":focus==GAME,"fullscreen_mode":1,
            "rect":{"width":1920,"height":1080}});
        let home = json!({"id":HOME,"pid":LAUNCHER,"type":"con","shell":"xdg_shell",
            "app_id":"SteamInRust","visible":true,"focused":focus==HOME});
        let other = json!({"id":301,"pid":9001,"type":"con","shell":"xdg_shell",
            "app_id":"steam_app_99","visible":true,"focused":focus==301,"fullscreen_mode":0,
            "rect":{"width":1920,"height":1080}});
        let mut nodes=vec![home,other];
        if !replacement { nodes.push(game); }
        json!({"type":"root","nodes":[{"id":10,"type":"workspace","visible":true,
            "nodes":nodes}]})
    }
    fn replay(scenario:&str, expected:bool, send_count:usize) {
        let common=FocusTokenGate::new();
        let visits=FocusTokenGate::new();
        let now=Instant::now();
        let mut queued=None;
        // Left menu close queues A; QAM opening, then OSK opening invalidate A.
        submit_overlay_return(&common,&visits,APP,now,|job| queued=Some(job));
        let first=queued.take().unwrap();
        common.revoke(); visits.revoke();
        let mut qam=None;
        submit_overlay_return(&common,&visits,APP,now,|job| qam=Some(job));
        let middle=qam.unwrap();
        common.revoke(); visits.revoke();
        // Last cover retires. A queued return from either earlier visit
        // cannot be published even after the newest token is consumed.
        submit_overlay_return(&common,&visits,APP,now,|job| queued=Some(job));
        let job=queued.take().unwrap();
        assert!(!common.is_current(first.token) && !common.is_current(middle.token));
        let birth=Cell::new(Some(17u64));
        let identify=|pid| match pid {
            PID=>birth.get().map(|n|Process::test_game("app.slice/app-aurora-game42-57.scope",n)),
            9001=>Some(Process::test_game("app.slice/app-aurora-game99-57.scope",29)),
            _=>None,
        };
        let mut gets=0;
        let mut seats=0;
        let mut published=Vec::new();
        let ok=restore_game_focus_with_token_checked(&common,job.token,LAUNCHER,Some(APP),true,identify,
            |kind,payload,proof| match kind {
                FOCUS_GET_SEATS=>{
                    seats+=1;
                    let focus=match scenario {
                        "initial_seat_other"=>301,
                        "already"=>GAME,
                        "natural_return" if seats==2=>GAME,
                        "final_seat_other" if seats==2=>301,
                        "final_osk" if seats==2=>0,
                        _=>HOME,
                    };
                    if scenario=="final_gone" && seats==2 { birth.set(None); }
                    Some(json!([{"name":if scenario=="final_other_seat"&&seats==2 {"seat1"}else{"seat0"},
                        "focus":focus}]))
                }
                FOCUS_GET_TREE=>{
                    gets+=1;
                    let focused=match scenario {
                        "already"=>GAME,
                        "natural_return" if gets==2=>GAME,
                        "other_game" if gets==2=>301,
                        _=>HOME,
                    };
                    Some(tree(focused,scenario=="retired_view"&&gets==2))
                }
                FOCUS_RUN_COMMAND=>{
                    if scenario=="writable_gone" { birth.set(None); }
                    if scenario=="writable_recycled" { birth.set(Some(18)); }
                    if scenario=="new_cover" { visits.revoke(); }
                    // Real publisher rechecks actual ownership, visit and common token
                    // at the nonblocking send boundary.
                    job.publish_for(&common,&visits,proof,identify,||now,||{
                        published.push(String::from_utf8(payload.to_vec()).unwrap());
                        Some(json!([{"success":true}]))
                    })
                }
                _=>panic!("unexpected IPC {kind}"),
            });
        assert_eq!((ok,published.len()),(expected,send_count),"{scenario}");
        if send_count==1 { assert_eq!(published,["[con_id=201 pid=8123] focus"]); }
        assert!(first.publish(&common,&visits,||now,||Some(())).is_none());
        assert!(middle.publish(&common,&visits,||now,||Some(())).is_none());
        if ok && send_count==1 {
            assert!(job.publish(&common,&visits,||now,||Some(())).is_none());
        }
    }
    #[test] fn last_cover_returns_live_game_once(){ replay("stable",true,1); }
    #[test] fn already_game_not_refocused(){ replay("already",true,0); }
    #[test] fn natural_return_after_snapshot(){ replay("natural_return",true,0); }
    #[test] fn delayed_event_other_game(){ replay("other_game",false,0); }
    #[test] fn retired_view_no_fallback(){ replay("retired_view",false,0); }
    #[test] fn stale_first_seat(){ replay("initial_seat_other",false,0); }
    #[test] fn final_seat_other_game(){ replay("final_seat_other",false,0); }
    #[test] fn final_seat_osk(){ replay("final_osk",false,0); }
    #[test] fn final_seat_replaced(){ replay("final_other_seat",false,0); }
    #[test] fn dead_after_final_seat(){ replay("final_gone",false,0); }
    #[test] fn dead_at_writable(){ replay("writable_gone",false,0); }
    #[test] fn recycled_pid_at_writable(){ replay("writable_recycled",false,0); }
    #[test] fn next_cover_retires_publish(){ replay("new_cover",false,0); }
}
