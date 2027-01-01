//! Verify owned Wayland/XWayland presentation plans and manage temporary
//! native split parking. Never infer launch ownership from a title or app ID.
//!
//! The parked launcher stays on a private workspace until the game's launch
//! scope is gone. Focus changes, dialogs and output layout changes may all
//! happen while it waits: they must not lose its original workspace. The
//! decision to bring it back is made from the current tree, never from a
//! remembered focus event, and a launcher is only moved without focusing it
//! when the focused workspace is somewhere else.
use super::{STARTUP, View, Watch, eligible, eligible_known_launcher};
use serde_json::Value;
use std::time::Instant;

/// Only the exact Home discovered alongside this owned target can be lowered,
/// plus any same-scope fullscreen sibling views that must yield fullscreen
/// before promoting a newly mapped or focused owned child window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Presentation {
    pub(in super::super) home: Option<View>,
    pub(in super::super) lower_home: bool,
    pub(in super::super) lower_siblings: Vec<View>,
    pub(in super::super) target: View,
}

impl<F: Fn(u32) -> Option<super::Process>> Watch<F> {
    pub(in super::super) fn presentation(&self, root: &Value, reason: super::Reason) -> Option<Presentation> {
        let game = reason.game();
        let role = reason.role()?;
        let own = self.still_owned(game)?;
        if own.applied == Some(role) { return None; }
        let own_app_id = own
            .process
            .scope
            .rsplit('/')
            .next()
            .and_then(|u| super::launch_unit_id(u, self.launcher))?;

        let mut target_ws = None;
        let mut duplicate = false;
        let mut focused = None;
        super::visit_scene(root, None, &mut |ws, node| {
            if node["id"].as_u64() == Some(game.id) {
                duplicate |= target_ws.is_some();
                if super::View::from(node) == Some(game) {
                    target_ws = ws;
                } else {
                    duplicate = true;
                }
            }
            if node["focused"] == true {
                duplicate |= focused.is_some();
                focused = Some((ws, node));
            }
        });
        let ws = target_ws?;
        // During hot-unplug a stale focused leaf can briefly remain under an
        // explicitly inactive output. It cannot authorize a new promotion.
        if duplicate || !ws["output"].as_str().is_some_and(super::is_managed_focus_output)
            || all_workspaces(root).into_iter().any(|(output, owner)| {
                std::ptr::eq(owner, ws) && output["active"] == false
            })
        {
            return None;
        }
        let mut home = None;
        let mut lower_siblings = Vec::new();
        let mut target = false;
        let mut valid = true;
        super::visit_scene(ws, None, &mut |_, node| {
            let Some(v) = View::from(node) else { valid = false; return };
            if v == game {
                target = super::owned_role(node, &own.process, self.launcher) == Some(role)
                    && node["fullscreen_mode"] == 0
                    // Revalidate focus and tiling after debounce, not only in the event.
                    // Initial promotion and the small floating launcher retain their own policy.
                    && (!own.self_unset_pending || (!self.launcher_focused && super::focused_tile(node)))
                    && (!own.focus_promote_pending || (!self.launcher_focused && node["focused"] == true));
            } else if v.pid == self.launcher {
                valid &= eligible_known_launcher(node) && node["shell"] == "xdg_shell"
                    && node["app_id"] == self.launcher_app_id();
                valid &= home.replace((v, node["fullscreen_mode"] == 1)).is_none();
            } else {
                // An inert, unfocused 1x1 window may predate the event socket.
                // Ignoring it does not grant permission to target its process.
                if node["focused"] != true && node["fullscreen_mode"] == 0 && super::is_placeholder_surface(node) {
                    return;
                }
                let other = if self.mapped.contains_key(&v.id) {
                    self.still_owned(v).map(|w| w.process.clone())
                } else {
                    (self.identify)(v.pid)
                };
                // Any verified same-scope co-resident (dialog, splash, helper,
                // launcher, console, or fullscreen parent/sibling) is allowed;
                // foreign scopes or unidentified/global-fullscreen containers still veto.
                let same_scope = other.is_some_and(|p| p.scope == own.process.scope);
                let label_ok = super::steam_app_id(node).is_none_or(|label| label == own_app_id);
                let known_shell = matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland"));
                if same_scope
                    && label_ok
                    && (known_shell || super::is_placeholder_surface(node))
                    && node["fullscreen_mode"] != 2
                {
                    if node["fullscreen_mode"] == 1 {
                        lower_siblings.push(v);
                    }
                } else {
                    valid = false;
                }
            }
        });
        let (home, lower_home) = match home {
            Some((v, lower)) => (Some(v), lower),
            None => (None, false),
        };
        let same_scope_view = |v: View| -> bool {
            if self.mapped.contains_key(&v.id) {
                self.still_owned(v).is_some_and(|w| w.process.scope == own.process.scope)
            } else {
                (self.identify)(v.pid).is_some_and(|p| p.scope == own.process.scope)
            }
        };
        let foreground = focused.map_or(ws["focused"] == true, |(other_ws, node)| {
            other_ws.is_some_and(|w| std::ptr::eq(w, ws))
                && (node["visible"] != false || !lower_siblings.is_empty() || lower_home)
                && View::from(node).is_some_and(|v| home == Some(v) || same_scope_view(v))
        });
        // RE-1: a freshly verified Main takes over from its same-scope
        // fullscreen sibling regardless of its size. A reveal-only launcher
        // can be shown after the sibling closes, but cannot displace it.
        // Transient/secondary/placeholder surfaces were rejected by owned_role.
        (valid && target && foreground
            && (role == super::SurfaceRole::Main || lower_siblings.is_empty())).then_some(Presentation {
            home,
            lower_home,
            lower_siblings,
            target: game,
        })
    }
}

const PARK: &str = "9001";
const MAX_DIALOGS: usize = 2;

/// How long the launcher may be held while the game process group exits.
/// A bounded wait keeps `cgroup.events` notification failures from stranding
/// the launcher forever; the tree is still verified before anything moves.
#[cfg(test)]
pub(crate) const RESTORE_WAIT: std::time::Duration = std::time::Duration::from_millis(150);
#[cfg(not(test))]
pub(crate) const RESTORE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(target_os = "linux")]
use std::{
    fs::File,
    os::unix::fs::{FileExt, MetadataExt},
    path::PathBuf,
};
#[cfg(target_os = "linux")]
use tokio::io::{Interest, unix::AsyncFd};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Home {
    id: u64,
    name: String,
    output: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pair {
    game: View,
    launcher: View,
    home: Home,
    scope: String,
    game_started: u64,
    xwayland: bool,
    native_split: Option<NativeSplit>,
}

/// Included in the two fresh-tree comparison before parking a native game.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NativeSplit {
    output: ParkGeometry,
    game_rect: Rect,
    launcher_rect: Rect,
    stacked: bool,
}

/// The next safe step for a parked launcher, derived from a fresh IPC tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Move the launcher from its parked workspace back to `to`.
    Move { from: String, to: String },
    /// The launcher is already on its home workspace as its only view; make
    /// it fullscreen again.
    ShowHome { home: String },
    /// The launcher is already fullscreen on the active home workspace, but
    /// Sway left it unfocused (`focused != true`). Re-focus and enforce
    /// fullscreen so Aurora Home does not remain stranded without focus.
    FocusHome { home: String },
    /// The launcher is restored, visible to the user, or changed by someone
    /// else. Stop watching it.
    Done,
    /// Leave everything untouched and retry on the next relevant event.
    Wait,
}

fn children(node: &Value) -> Option<&[Value]> {
    node["floating_nodes"]
        .as_array()?
        .is_empty()
        .then_some(node["nodes"].as_array()?.as_slice())
}

type Rect = (i64, i64, i64, i64);

fn rect(node: &Value) -> Option<Rect> {
    let r = &node["rect"];
    Some((
        r["x"].as_i64()?,
        r["y"].as_i64()?,
        r["width"].as_i64()?,
        r["height"].as_i64()?,
    ))
}


/// A native menu lease revalidates the same logical workspace rectangle,
/// not merely the workspace ID. Coordinates may be translated in GET_TREE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeMenuBounds(Rect);

impl NativeMenuBounds {
    pub(super) fn verify(workspace: &Value, game: &Value) -> Option<Self> {
        fn checked_rect(node: &Value) -> Option<Rect> {
            let r = rect(node)?;
            let (x, y, width, height) = r;
            if width <= 0 || height <= 0 {
                return None;
            }
            x.checked_add(width)?;
            y.checked_add(height)?;
            Some(r)
        }
        // In particular, two overflowing bottom edges may not compare equal
        // when menu_scene_on checks that a stacked tile only lost a top strip.
        let bounds = checked_rect(workspace)?;
        checked_rect(game)?;
        Some(Self(bounds))
    }
}


fn is_view(node: &Value) -> bool {
    node["pid"].is_u64() || node["shell"].is_string() || node["window"].is_number()
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Only enabled, non-desktop outputs are part of the sway tree.
fn real_outputs(root: &Value) -> Vec<&Value> {
    root["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["type"] == "output" && node["name"] != "__i3")
        .collect()
}

fn all_workspaces<'a>(root: &'a Value) -> Vec<(&'a Value, &'a Value)> {
    let mut found = Vec::new();
    for output in real_outputs(root) {
        for workspace in output["nodes"].as_array().into_iter().flatten() {
            if workspace["type"] == "workspace" {
                found.push((output, workspace));
            }
        }
    }
    found
}

fn walk<'a>(node: &'a Value, workspace: &'a Value, out: &mut Vec<(&'a Value, &'a Value)>) {
    out.push((workspace, node));
    for child in node["nodes"].as_array().into_iter().flatten() {
        if child["type"] == "workspace" {
            walk(child, child, out);
        } else {
            walk(child, workspace, out);
        }
    }
    for child in node["floating_nodes"].as_array().into_iter().flatten() {
        walk(child, workspace, out);
    }
}

fn all_nodes<'a>(root: &'a Value) -> Vec<(&'a Value, &'a Value)> {
    let mut out = Vec::new();
    for (_, workspace) in all_workspaces(root) {
        walk(workspace, workspace, &mut out);
    }
    out
}

struct Focus<'a> {
    workspace: &'a Value,
    view: Option<View>,
}

/// Sway reports at most one focused node. Refuse to guess if that is not so.
fn focus(root: &Value) -> Option<Focus<'_>> {
    let mut found = None;
    for (workspace, node) in all_nodes(root) {
        if node["focused"] != true {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(Focus {
            workspace,
            view: is_view(node).then(|| View::from(node)).flatten(),
        });
    }
    found
}

struct Located<'a> {
    workspace: &'a Value,
    view: &'a Value,
}

fn locate_view<'a>(root: &'a Value, view: View) -> Option<Located<'a>> {
    let mut found = None;
    for (workspace, node) in all_nodes(root) {
        if node["id"].as_u64() == Some(view.id) {
            // Commands address con_id alone. Duplicate ids in a stale snapshot
            // are unsafe even when only one of the two pids still matches.
            if found.is_some() || !is_view(node) || View::from(node) != Some(view) {
                return None;
            }
            found = Some(Located { workspace, view: node });
        }
    }
    found
}

struct WsLoc<'a> {
    output: &'a Value,
    workspace: &'a Value,
}

fn locate_home<'a>(root: &'a Value, home: &Home) -> Option<WsLoc<'a>> {
    let mut by_name = None;
    for (output, workspace) in all_workspaces(root) {
        if workspace["id"].as_u64() == Some(home.id) {
            return Some(WsLoc { output, workspace });
        }
        if workspace["name"].as_str() == Some(home.name.as_str()) {
            by_name = Some(WsLoc { output, workspace });
        }
    }
    by_name
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParkGeometry {
    output_id: Option<u64>,
    quarter_turn: bool,
    scale_bits: u32,
    width: i64,
    height: i64,
}

impl ParkGeometry {
    fn from_output(output: &Value) -> Option<Self> {
        let quarter_turn = match output["transform"].as_str()? {
            "90" => true,
            "270" => false,
            _ => return None,
        };
        let scale = output["scale"].as_f64()? as f32;
        if !(1.0..=8.0).contains(&scale) {
            return None;
        }
        if let Some(mode) = output.get("current_mode") {
            if mode["width"].as_u64()? != 1080 || mode["height"].as_u64()? != 1920 {
                return None;
            }
        } else if scale != 1.0 {
            // Older 1x trees provide the same exact 1920x1080 witness as before.
            // Fractional scale must additionally prove the physical panel mode.
            return None;
        }
        let output_id = match output.get("id") {
            Some(id) => Some(id.as_u64().filter(|id| *id > 0)?),
            None => None,
        };
        // wlroots divides the transformed raster by its float scale and
        // truncates to the logical integer dimensions used by GET_TREE.
        let width = (1920.0f32 / scale) as i64;
        let height = (1080.0f32 / scale) as i64;
        (rect(output)? == (0, 0, width, height)).then_some(Self {
            output_id,
            quarter_turn,
            scale_bits: scale.to_bits(),
            width,
            height,
        })
    }

    fn workspace(self, workspace: &Value) -> bool {
        rect(workspace) == Some((0, 0, self.width, self.height))
    }

    fn split_tile(self, tile: Rect) -> bool {
        let (x, y, w, h) = tile;
        y == 0 && h == self.height && (w == self.width / 2 || w == (self.width + 1) / 2)
            && (x == 0 || x == self.width - w)
    }

    fn horizontal_pair(self, left: Rect, right: Rect) -> bool {
        self.split_tile(left) && self.split_tile(right) && left.0 == 0 && right.0 == left.2
    }

    fn stacked_tile(self, node: &Value, tile: Rect) -> bool {
        let (x, y, w, h) = tile;
        if x != 0 || w != self.width || h <= 0 || h > self.height || y != self.height - h {
            return false;
        }
        if y == 0 { return true; }
        // A titlebar only removes a top strip, not a bottom/side strip.
        // Preserve the older 1x geometry contract when decoration is omitted.
        match node.get("deco_rect") {
            Some(deco) => deco["height"].as_i64().is_some_and(|h| h > 0
                && (y == h || h.checked_mul(2) == Some(y))),
            None => self.scale_bits == 1.0f32.to_bits(),
        }
    }
}

fn park_output(root: &Value) -> Option<(&Value, ParkGeometry)> {
    let [scratch, output] = children(root)? else { return None };
    let [hidden] = children(scratch)? else { return None };
    if root["type"] != "root"
        || scratch["name"] != "__i3"
        || hidden["name"] != "__i3_scratch"
        || !children(hidden)?.is_empty()
        || output["type"] != "output"
        || output["name"] != "DSI-1"
        || output["active"] != true
        || output["power"] != true
    {
        return None;
    }
    Some((output, ParkGeometry::from_output(output)?))
}

fn full_width_tile_rect((x, y, w, h): (i64, i64, i64, i64)) -> bool {
    x == 0 && w == 1920 && y >= 0 && h > 0 && h <= 1080 && y + h <= 1080
}

fn park_scene(root: &Value) -> Option<(&Value, ParkGeometry)> {
    let (output, geometry) = park_output(root)?;
    if output["current_workspace"] != "1" {
        return None;
    }
    let [home] = children(output)? else { return None };
    if home["type"] != "workspace"
        || home["name"] != "1"
        || home["output"] != "DSI-1"
        || home["urgent"] != false
        || !geometry.workspace(home)
        || !matches!(home["layout"].as_str(), Some("splith" | "stacked" | "tabbed"))
    {
        return None;
    }
    Some((home, geometry))
}

fn native(v: &Value) -> Option<View> {
    (eligible(v) && v["shell"] == "xdg_shell" && v["fullscreen_mode"] == 0 && v["window"].is_null() && children(v)?.is_empty())
        .then_some(View::from(v)?)
}

/// A game may be an X11 toplevel; the Aurora launcher never is. A bare shell
/// string is not sufficient: require a real XID, a normal nontransient tile
/// and measured geometry. Process generation/scope are checked by Watch.
fn xwayland_game_tile(v: &Value, scope: &str, launcher: u32) -> bool {
    let app = scope.rsplit('/').next().and_then(|unit| super::launch_unit_id(unit, launcher));
    app.is_some() && super::steam_app_id(v).is_none_or(|label| Some(label) == app)
        && v["type"] == "con" && v["shell"] == "xwayland"
        && v["window"].as_u64().is_some_and(|id| (1..=u32::MAX as u64).contains(&id))
        && v["window_properties"].get("transient_for").is_some_and(Value::is_null)
        && super::eligible_known_xwayland_game(v) && !super::is_transient_or_placeholder_focus(v)
        && super::surface_role(v) == Some(super::SurfaceRole::Main)
        && !matches!(v["floating"].as_str(), Some("auto_on" | "user_on"))
}

fn game_tile(v: &Value, game: View, scope: &str, launcher: u32) -> bool {
    View::from(v) == Some(game) && !super::is_placeholder_surface(v)
        && (native(v) == Some(game)
            || (xwayland_game_tile(v, scope, launcher) && children(v).is_some_and(<[Value]>::is_empty)))
}

/// Restoration filter for an already-identified launcher window. Unlike initial
/// discovery (`native`), `urgent=true` must not strand the launcher on workspace 9001.
fn restorable_launcher(v: &Value) -> Option<View> {
    (eligible_known_launcher(v)
        && v["shell"] == "xdg_shell" && v["app_id"] == "SteamInRust"
        && v["fullscreen_mode"] == 0
        && v["window"].is_null()
        && children(v)?.is_empty())
        .then_some(View::from(v)?)
}

/// A floating toplevel belonging to the game's own launch is a dialog, not a
/// second game window. Its geometry and class are irrelevant.
fn dialog(v: &Value) -> Option<View> {
    (v["type"] == "floating_con"
        && v["shell"] == "xdg_shell"
        && v["sticky"] != true
        && v["urgent"] != true
        && v["fullscreen_mode"] == 0
        && v["window"].is_null()
        && children(v).is_some_and(<[Value]>::is_empty))
        .then(|| View::from(v))?
}

// The workspace_layout policy may add a non-view stack around a tiled pair.
// Only unwrap one unambiguous stack. Never treat split descendants as siblings.
fn stacked_views(workspace: &Value) -> Option<&[Value]> {
    let tiles = workspace["nodes"].as_array()?.as_slice();
    if let [wrapper] = tiles
        && wrapper["type"] == "con" && wrapper["layout"] == "stacked"
        && !is_view(wrapper) && wrapper["floating_nodes"].as_array()?.is_empty()
    {
        return Some(wrapper["nodes"].as_array()?.as_slice());
    }
    Some(tiles)
}

fn sole_view(workspace: &Value, view: View) -> bool {
    workspace["type"] == "workspace"
        && workspace["floating_nodes"].as_array().is_some_and(Vec::is_empty)
        && match stacked_views(workspace) {
            Some([only]) => is_view(only) && View::from(only) == Some(view),
            _ => false,
        }
}

fn empty_workspace(workspace: &Value) -> bool {
    workspace["type"] == "workspace"
        && workspace["nodes"].as_array().is_some_and(Vec::is_empty)
        && workspace["floating_nodes"].as_array().is_some_and(Vec::is_empty)
}

impl<F: Fn(u32) -> Option<super::Process>> Watch<F> {
    /// Called before event() updates the previous fullscreen state.
    pub(crate) fn split_trigger(&mut self, event: &Value, now: Instant) -> Option<View> {
        let v = &event["container"];
        if event["change"] != "fullscreen_mode" || v["fullscreen_mode"] != 0 {
            return None;
        }
        let view = View::from(v)?;
        let w = self.owned_parked_game(view)?;
        let x11 = xwayland_game_tile(v, &w.process.scope, self.launcher);
        if !w.fullscreen || w.split_spent
            || v["shell"].as_str().is_some_and(|shell| shell != "xdg_shell" && !x11)
            || v["type"].as_str().is_some_and(|kind| kind != "con")
            || matches!(v["floating"].as_str(), Some("user_on" | "auto_on"))
        {
            return None;
        }
        // Sparse startup events are hints only: both fresh trees must still prove the
        // exact pair. A late self-unset needs positive main-tile evidence.
        if now.saturating_duration_since(w.mapped) > STARTUP
            && (w.repromote_count < super::MAX_SELF_UNSET_REPROMOTES
                || (v["shell"] != "xdg_shell" && !x11) || v["type"] != "con"
                || super::owned_role(v, &w.process, self.launcher) != Some(super::SurfaceRole::Main))
        {
            return None;
        }
        let w = self.mapped.get_mut(&view.id)?;
        w.split_spent = true;
        w.split_requested = Some(now);
        Some(view)
    }

    pub(crate) fn split_pair(&self, root: &Value, game: View, now: Instant) -> Option<Pair> {
        let w = self.owned_parked_game(game)?;
        // Measure freshness from the eligible edge, not map time: a 2s startup edge
        // may be dispatched just after 2s, and a retry-exhausted late edge is valid too.
        if w.fullscreen || now.saturating_duration_since(w.split_requested?) > STARTUP {
            return None;
        }
        let (home, geometry) = park_scene(root)?;
        let tiling = stacked_views(home)?;
        let floating = home["floating_nodes"].as_array()?;
        if tiling.len() != 2 || floating.len() > MAX_DIALOGS {
            return None;
        }
        let (left, right) = (&tiling[0], &tiling[1]);
        let stacked_layout = matches!(home["layout"].as_str(), Some("stacked" | "tabbed"));
        let left_rect = rect(left)?;
        let right_rect = rect(right)?;
        let game_on_left = View::from(left)? == game;
        let (target, ui) = if game_on_left { (left, right) } else { (right, left) };
        let xwayland = target["shell"] == "xwayland";
        let valid_rects = if xwayland {
            // This route retains the original XWayland parking policy.
            geometry.scale_bits == 1.0f32.to_bits() && if stacked_layout {
                full_width_tile_rect(left_rect) && full_width_tile_rect(right_rect)
            } else {
                left_rect == (0, 0, 960, 1080) && right_rect == (960, 0, 960, 1080)
            }
        } else if stacked_layout {
            left_rect == right_rect && geometry.stacked_tile(left, left_rect)
                && geometry.stacked_tile(right, right_rect)
        } else {
            geometry.horizontal_pair(left_rect, right_rect)
        };
        if !valid_rects { return None; }
        let launcher = native(ui)?;
        if !game_tile(target, game, &w.process.scope, self.launcher)
            || matches!(target["floating"].as_str(), Some("user_on" | "auto_on"))
            || matches!(ui["floating"].as_str(), Some("user_on" | "auto_on"))
            || game.pid == self.launcher
            || game.id == launcher.id
            || launcher.pid != self.launcher
            || locate_view(root, game).is_none()
            || locate_view(root, launcher).is_none()
            || target["visible"] != true
            || (!stacked_layout && ui["visible"] != true)
            || ui["focused"] != false
            || ui["app_id"] != "SteamInRust"
        {
            return None;
        }
        let mut dialogs = Vec::new();
        for node in floating {
            let view = dialog(node)?;
            // During a native menu transition, a stale focus bit on a hidden
            // popup does not prove that the game still owns the foreground.
            if !xwayland && node["focused"] == true && node["visible"] != true {
                return None;
            }
            let owned = self.still_owned(view)?;
            if view.pid != game.pid || view.id == game.id || view.id == launcher.id
                || owned.process != w.process || locate_view(root, view).is_none()
            {
                return None;
            }
            dialogs.push(view);
        }
        // The game keeps focus, or one of its own floating dialogs does.
        let focused = focus(root)?;
        if !std::ptr::eq(focused.workspace, home) {
            return None;
        }
        let focused = focused.view?;
        if focused != game && !dialogs.contains(&focused) {
            return None;
        }
        Some(Pair {
            game,
            launcher,
            home: Home {
                id: home["id"].as_u64()?,
                name: home["name"].as_str()?.to_owned(),
                output: home["output"].as_str()?.to_owned(),
            },
            scope: w.process.scope.clone(),
            game_started: w.process.started,
            xwayland,
            native_split: (!xwayland).then_some(NativeSplit {
                output: geometry,
                game_rect: if game_on_left { left_rect } else { right_rect },
                launcher_rect: if game_on_left { right_rect } else { left_rect },
                stacked: stacked_layout,
            }),
        })
    }

    /// Recheck the same non-console process and cgroup opened by the
    /// successful parking transition, not merely a matching numeric PID.
    pub(crate) fn parked_game_is_live(&self, lease: &Lease) -> bool {
        let pair = &lease.pair;
        lease.populated() == Some(true) && self.owns_pair_game(pair)
    }

    fn owns_pair_game(&self, pair: &Pair) -> bool {
        self.owned_parked_game(pair.game).is_some_and(|w|
            w.process.started == pair.game_started && w.process.scope == pair.scope)
    }

    /// Whether any window from this launch scope is still mapped. While one
    /// remains, restoring the launcher would cover a live game window.
    pub(crate) fn scope_open(&self, scope: &str) -> bool {
        self.mapped.values().any(|w| w.process.scope == scope)
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn pin_split(&self, pair: Pair) -> Option<Lease> {
        if !self.owns_pair_game(&pair) { return None; }
        #[cfg(test)]
        if let Some(pin) = &self.pin_override {
            return pin(pair);
        }
        #[cfg(target_os = "linux")]
        {
            let scope = &pair.scope;
            // The exact leaf was already checked against /proc/<pid>/cgroup in
            // launch_scope(), and still_owned() just re-read it. Use that path
            // instead of guessing the user-manager prefix: nested slices and
            // session scopes still address the same verified launch unit.
            if scope.len() > 4096 {
                return None;
            }
            // `path` is the events file itself: populated() compares the open
            // descriptor's inode with this path to reject a replaced unit.
            let path = PathBuf::from("/sys/fs/cgroup").join(scope).join("cgroup.events");
            let file = File::open(&path).ok()?;
            // SAFETY: AsyncFd owns this File. Its descriptor is never replaced,
            // borrowed for closing, or transferred during registration.
            let fd = match unsafe { AsyncFd::register_with_interest(file, Interest::PRIORITY | Interest::ERROR) } {
                Ok(fd) => LeaseFd::Notify(fd),
                // Event notification is an optimisation. A plain open file still
                // lets restore re-check the state without depending on epoll.
                Err(error) => LeaseFd::Poll(error.into_parts().0),
            };
            let lease = Lease { pair, path, fd };
            self.parked_game_is_live(&lease).then_some(lease)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pair;
            None
        }
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct ParkedGameScene {
    parked_workspace: u64,
    game_rect: Rect,
    output: ParkGeometry,
}

impl Pair {
    pub(crate) fn game(&self) -> View {
        self.game
    }
    pub(crate) fn launcher(&self) -> View {
        self.launcher
    }
    pub(crate) fn scope(&self) -> &str {
        &self.scope
    }
    pub(crate) fn rebind_game(&mut self, game: View, game_started: u64, xwayland: bool) {
        self.game = game;
        self.game_started = game_started;
        self.xwayland = xwayland;
    }

    /// Only the exact split that this lease parked is eligible. For both
    /// protocols, retain the output, geometry, focus and launcher constraints;
    /// callers also verify the pinned process generation and cgroup twice.
    pub(crate) fn parked_game_scene(&self, root: &Value) -> Option<ParkedGameScene> {
        let (output, geometry) = park_output(root)?;
        let [a, b] = children(output)? else { return None };
        let (home, parked) = if a["id"].as_u64() == Some(self.home.id) { (a, b) } else { (b, a) };
        let parking_id = parked["id"].as_u64().filter(|&id| id != self.home.id)?;
        if output["name"] != self.home.output.as_str()
            || output["current_workspace"] != self.home.name.as_str()
            || home["id"].as_u64() != Some(self.home.id)
            || home["name"] != self.home.name.as_str()
            || home["output"] != self.home.output.as_str()
            || parked["name"] != PARK
            || parked["output"] != self.home.output.as_str()
            || !sole_view(home, self.game)
            || !sole_view(parked, self.launcher)
            || !geometry.workspace(home)
            || self.native_split.as_ref().is_some_and(|s| s.output.output_id != geometry.output_id)
        {
            return None;
        }
        let game = stacked_views(home)?.first()?;
        let launcher = stacked_views(parked)?.first()?;
        let game_rect = rect(game)?;
        let focus = focus(root)?;
        let valid_rect = if self.xwayland {
            geometry.scale_bits == 1.0f32.to_bits()
                && (matches!(game_rect, (0 | 960, 0, 960, 1080)) || full_width_tile_rect(game_rect))
        } else {
            geometry.split_tile(game_rect) || geometry.stacked_tile(game, game_rect)
        };
        if !game_tile(game, self.game, &self.scope, self.launcher.pid)
            || (game["shell"] == "xwayland") != self.xwayland
            || !valid_rect
            || locate_view(root, self.game).is_none()
            || locate_view(root, self.launcher).is_none()
            || super::is_placeholder_surface(game)
            || game["visible"] != true
            || restorable_launcher(launcher)? != self.launcher
            || launcher["app_id"] != "SteamInRust"
            || launcher["visible"] != false
            || launcher["focused"] != false
            || focus.view != Some(self.game)
            || !std::ptr::eq(focus.workspace, home)
        {
            return None;
        }
        Some(ParkedGameScene { parked_workspace: parking_id, game_rect, output: geometry })
    }

    /// Exact selector: only the verified launcher, currently on its original
    /// workspace, may be moved to the parked workspace.
    pub(crate) fn park_command(&self) -> String {
        format!(
            r#"[con_id={} pid={} app_id="^SteamInRust$" workspace="^{}$" tiling] move container to workspace number {PARK}"#,
            self.launcher.id, self.launcher.pid, self.home.name
        )
    }

    /// Exact selector: only the verified launcher, currently on the parked
    /// workspace, may be moved back. Names come from validated tree values.
    pub(crate) fn restore_command(&self, from: &str, to: &str) -> Option<String> {
        if !safe_name(from) || !safe_name(to) {
            return None;
        }
        Some(format!(
            r#"[con_id={} pid={} app_id="^SteamInRust$" workspace="^{from}$" tiling] move container to workspace {to}"#,
            self.launcher.id, self.launcher.pid
        ))
    }

    /// Decide the next step from a fresh GET_TREE. No event history is used:
    /// a temporary focus change, a dialog, an output move or the user taking
    /// the launcher all leave the same usable state.
    pub(crate) fn plan(&self, root: &Value) -> Plan {
        let Some(focus) = focus(root).or_else(|| self.empty_home_focus(root)) else { return Plan::Wait };
        // The launcher's own close event releases the lease. Missing from the
        // tree while we still hold it can also mean its output is temporarily
        // disabled, so wait for an output event instead of forgetting it.
        let Some(launcher) = locate_view(root, self.launcher) else { return Plan::Wait };
        let launcher_ws = launcher.workspace;
        let Some(launcher_name) = launcher_ws["name"].as_str() else { return Plan::Wait };
        let home = locate_home(root, &self.home);
        let on_home = home.as_ref().is_some_and(|h| h.workspace["id"] == launcher_ws["id"]);
        if on_home {
            return self.plan_home(launcher, &focus);
        }
        if launcher_name != PARK {
            // The launcher was moved elsewhere (or its workspace was renamed).
            // Do not fight whoever did that.
            return Plan::Done;
        }
        // The user is looking at the parked launcher (workspace switch, or
        // another output showing it). Leaving it alone is the whole restore.
        let visible = launcher.view["visible"] == true
            || launcher.view["focused"] == true
            || focus.workspace["id"] == launcher_ws["id"];
        if visible {
            return Plan::Done;
        }
        if !sole_view(launcher_ws, self.launcher) || restorable_launcher(launcher.view) != Some(self.launcher) {
            return Plan::Wait;
        }
        let Some(home) = home else {
            // The original workspace was destroyed (for example while the
            // user was on another workspace when the game exited). Recreate
            // it only once the original output is enabled again.
            let original = real_outputs(root)
                .iter()
                .any(|output| output["name"] == self.home.output && output["active"] == true);
            if !original || !safe_name(&self.home.name) {
                return Plan::Wait;
            }
            return Plan::Move { from: PARK.to_owned(), to: self.home.name.clone() };
        };
        if home.output["active"] != true || home.output["name"] == "__i3" {
            return Plan::Wait;
        }
        let Some(to) = home.workspace["name"].as_str().filter(|name| safe_name(name)).map(str::to_owned) else {
            return Plan::Wait;
        };
        if to == PARK || !empty_workspace(home.workspace) {
            // Somebody is using the home workspace. Wait until it is empty;
            // a focus event or the closing window will wake the restore.
            return Plan::Wait;
        }
        Plan::Move { from: PARK.to_owned(), to }
    }

    // During game exit Sway may briefly focus no node at all. Infer only an
    // active, unambiguous *original* home with exactly the pinned launcher in
    // 9001, not an arbitrary empty workspace or a duplicate focus report.
    fn empty_home_focus<'a>(&self, root: &'a Value) -> Option<Focus<'a>> {
        if all_nodes(root).iter().any(|(_, node)| node["focused"] == true) {
            return None;
        }
        let home = locate_home(root, &self.home)?;
        let parked = locate_view(root, self.launcher)?;
        let enabled = real_outputs(root).into_iter().filter(|o| o["active"] == true).count();
        if enabled != 1 || home.output["active"] != true || home.output["power"] == false
            || home.output["name"] != self.home.output.as_str()
            || home.output["current_workspace"] != self.home.name.as_str()
            || home.workspace["id"].as_u64() != Some(self.home.id)
            || home.workspace["name"] != self.home.name.as_str()
            || parked.workspace["output"] != self.home.output.as_str() || parked.view["app_id"] != "SteamInRust"
            || !sole_view(parked.workspace, self.launcher) || parked.view["focused"] != false
        {
            return None;
        }
        let already_home = std::ptr::eq(parked.workspace, home.workspace)
            && parked.view["visible"] == true;
        let returning_from_park = empty_workspace(home.workspace) && parked.workspace["name"] == PARK
            && parked.view["visible"] == false && restorable_launcher(parked.view) == Some(self.launcher);
        (already_home || returning_from_park).then_some(Focus { workspace: home.workspace, view: None })
    }

    fn plan_home(&self, launcher: Located<'_>, focus: &Focus<'_>) -> Plan {
        let workspace = launcher.workspace;
        if !sole_view(workspace, self.launcher) {
            // Other windows share the home workspace; leave them alone.
            return Plan::Done;
        }
        let on_focused_workspace = focus.workspace["id"] == workspace["id"];
        if launcher.view["fullscreen_mode"] == 1 {
            if launcher.view["focused"] == true || !on_focused_workspace {
                return Plan::Done;
            }
            if !eligible_known_launcher(launcher.view)
                || launcher.view["shell"] != "xdg_shell"
                || !launcher.view["window"].is_null()
            {
                return Plan::Done;
            }
            let Some(home) = workspace["name"].as_str().filter(|name| safe_name(name)).map(str::to_owned) else {
                return Plan::Done;
            };
            return Plan::FocusHome { home };
        }
        if restorable_launcher(launcher.view) != Some(self.launcher) {
            return Plan::Done;
        }
        let Some(home) = workspace["name"].as_str().filter(|name| safe_name(name)).map(str::to_owned) else {
            return Plan::Done;
        };
        if on_focused_workspace && launcher.view["focused"] != true {
            Plan::FocusHome { home }
        } else {
            // A background restore must not switch workspaces.
            Plan::ShowHome { home }
        }
    }
}

#[cfg(target_os = "linux")]
enum LeaseFd {
    Notify(AsyncFd<File>),
    Poll(File),
    #[cfg(test)]
    Mock(std::sync::Arc<std::sync::atomic::AtomicU8>),
}

#[cfg(target_os = "linux")]
pub(crate) struct Lease {
    pub(crate) pair: Pair,
    path: PathBuf,
    fd: LeaseFd,
}

#[cfg(target_os = "linux")]
impl Lease {
    #[cfg(test)]
    pub(crate) fn mock(pair: Pair, populated: std::sync::Arc<std::sync::atomic::AtomicU8>) -> Lease {
        Lease { pair, path: PathBuf::new(), fd: LeaseFd::Mock(populated) }
    }

    fn file(&self) -> Option<&File> {
        match &self.fd {
            LeaseFd::Notify(fd) => Some(fd.get_ref()),
            LeaseFd::Poll(file) => Some(file),
            #[cfg(test)]
            LeaseFd::Mock(_) => None,
        }
    }

    // Pin the events inode, not just the reusable unit name. A failed read
    // or a replacement with the same name grants no permission to move.
    pub(crate) fn populated(&self) -> Option<bool> {
        let Some(file) = self.file() else {
            #[cfg(test)]
            if let LeaseFd::Mock(state) = &self.fd {
                return match state.load(std::sync::atomic::Ordering::SeqCst) {
                    0 => Some(false),
                    1 => Some(true),
                    _ => None,
                };
            }
            return None;
        };
        let now = match self.path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
        };
        let old = file.metadata().ok()?;
        if (old.dev(), old.ino()) != (now.dev(), now.ino()) {
            return None;
        }
        let mut bytes = [0; 512];
        let n = file.read_at(&mut bytes, 0).ok()?;
        let mut rows = std::str::from_utf8(&bytes[..n])
            .ok()?
            .lines()
            .filter(|s| s.starts_with("populated "));
        match (rows.next(), rows.next()) {
            (Some("populated 0"), None) => Some(false),
            (Some("populated 1"), None) => Some(true),
            _ => None,
        }
    }

    /// Wait, bounded by `since + grace`, for the launch scope to become
    /// empty. `cgroup.events` is polled through epoll when registration
    /// succeeded, and re-read on a short timer in all cases so a missing
    /// notification cannot hold the launcher forever.
    pub(crate) async fn settled(&self, since: Instant, grace: std::time::Duration) -> bool {
        loop {
            if self.populated() == Some(false) {
                return true;
            }
            let now = Instant::now();
            let deadline = since + grace;
            if now >= deadline {
                return true;
            }
            let tick = (deadline - now).min(std::time::Duration::from_millis(250));
            let notified = async {
                match &self.fd {
                    LeaseFd::Notify(fd) => {
                        if let Ok(mut notice) = fd.ready(Interest::PRIORITY | Interest::ERROR).await {
                            notice.clear_ready();
                        }
                    }
                    LeaseFd::Poll(_) => std::future::pending::<()>().await,
                    #[cfg(test)]
                    LeaseFd::Mock(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
                }
            };
            let _ = tokio::time::timeout(tick, notified).await;
        }
    }
}

// Host tests use the same event loop, plan and commands with an in-memory
// lease. Only the Linux build owns a real cgroup event descriptor.
#[cfg(all(test, not(target_os = "linux")))]
pub(crate) struct Lease {
    pub(crate) pair: Pair,
    populated: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

#[cfg(all(test, not(target_os = "linux")))]
impl Lease {
    pub(crate) fn mock(pair: Pair, populated: std::sync::Arc<std::sync::atomic::AtomicU8>) -> Lease {
        Lease { pair, populated }
    }

    pub(crate) fn populated(&self) -> Option<bool> {
        match self.populated.load(std::sync::atomic::Ordering::SeqCst) {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    pub(crate) async fn settled(&self, since: Instant, grace: std::time::Duration) -> bool {
        loop {
            if self.populated() == Some(false) {
                return true;
            }
            let now = Instant::now();
            let deadline = since + grace;
            if now >= deadline {
                return true;
            }
            let tick = (deadline - now).min(std::time::Duration::from_millis(250));
            let _ = tokio::time::timeout(tick, tokio::time::sleep(std::time::Duration::from_millis(5))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    const LAUNCHER: View = View { id: 7, pid: 99 };
    const GAME: View = View { id: 8, pid: 313 };
    const DIALOG: View = View { id: 10, pid: 313 };

    fn process(pid: u32) -> Option<super::super::Process> {
        (pid == GAME.pid).then(|| super::super::Process {
            scope: "app.slice/app-aurora-game42-99.scope".into(),
            started: 44,
            console: false,
        })
    }

    fn event(change: &str, view: View, mode: u8) -> Value {
        json!({"change":change,"container":{"id":view.id,"pid":view.pid,"fullscreen_mode":mode}})
    }

    fn ready(now: Instant) -> Watch<impl Fn(u32) -> Option<super::super::Process>> {
        let mut w = Watch::new(LAUNCHER.pid, process);
        w.event(&event("new", GAME, 0), now);
        w.event(&event("fullscreen_mode", GAME, 1), now);
        let leave = event("fullscreen_mode", GAME, 0);
        assert_eq!(w.split_trigger(&leave, now), Some(GAME));
        w.event(&leave, now);
        w
    }

    fn rect() -> Value {
        json!({"x":0,"y":0,"width":1920,"height":1080})
    }

    fn output(name: &str, current: &str, workspaces: Vec<Value>) -> Value {
        json!({"type":"output","name":name,"current_workspace":current,"active":true,"power":true,
            "scale":1.0,"transform":"90","rect":rect(),"nodes":workspaces,"floating_nodes":[]})
    }

    fn root(outputs: Vec<Value>) -> Value {
        let mut nodes = vec![json!({"name":"__i3","type":"output",
            "nodes":[{"name":"__i3_scratch","type":"workspace","nodes":[],"floating_nodes":[]}],
            "floating_nodes":[]})];
        nodes.extend(outputs);
        json!({"type":"root","nodes":nodes,"floating_nodes":[]})
    }

    fn view(id: u64, pid: u32, app_id: &str, focused: bool, visible: bool, x: i64, mode: u8) -> Value {
        json!({"id":id,"pid":pid,"shell":"xdg_shell","type":"con","app_id":app_id,
            "focused":focused,"visible":visible,"rect":{"x":x,"y":0,"width":960,"height":1080},
            "nodes":[],"floating_nodes":[],"fullscreen_mode":mode,"window":null})
    }

    fn floating(id: u64, pid: u32, focused: bool) -> Value {
        json!({"id":id,"pid":pid,"shell":"xdg_shell","type":"floating_con","app_id":"test",
            "focused":focused,"visible":true,"rect":{"x":100,"y":100,"width":400,"height":300},
            "nodes":[],"floating_nodes":[],"fullscreen_mode":0,"window":null})
    }

    fn workspace(id: u64, name: &str, focused: bool, nodes: Vec<Value>, floating: Vec<Value>) -> Value {
        json!({"type":"workspace","name":name,"id":id,"layout":"splith","output":"DSI-1",
            "urgent":false,"focused":focused,"rect":rect(),"nodes":nodes,"floating_nodes":floating})
    }

    fn split(focused: Option<View>, floating: Vec<Value>) -> Value {
        let game_focused = focused == Some(GAME);
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", focused == Some(LAUNCHER), true, 0, 0);
        let game = view(GAME.id, GAME.pid, "test", game_focused, true, 960, 0);
        let home = workspace(3, "1", false, vec![launcher, game], floating);
        root(vec![output("DSI-1", "1", vec![home])])
    }

    fn parked() -> Value {
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let home = workspace(3, "1", true, vec![], vec![]);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        root(vec![output("DSI-1", "1", vec![home, away])])
    }

    fn on_home(fullscreen: bool, focused_launcher: bool) -> Value {
        let mut launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", focused_launcher, true, 0, u8::from(fullscreen));
        launcher["rect"] = rect();
        let home = workspace(3, "1", !focused_launcher, vec![launcher], vec![]);
        root(vec![output("DSI-1", "1", vec![home])])
    }

    fn parked_on(output_name: &str) -> Value {
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let mut home = workspace(3, "1", true, vec![], vec![]);
        let mut away = workspace(9, PARK, false, vec![launcher], vec![]);
        home["output"] = json!(output_name);
        away["output"] = json!(output_name);
        root(vec![output(output_name, "1", vec![home, away])])
    }

    fn pair(now: Instant) -> Pair {
        let watch = ready(now);
        watch.split_pair(&split(Some(GAME), vec![]), GAME, now).unwrap()
    }

    #[test]
    fn split_refuses_conflicting_launcher_state_and_reused_container_ids() {
        let now = Instant::now();
        let watch = ready(now);
        let mut floating_ui = split(Some(GAME), vec![]);
        floating_ui["nodes"][1]["nodes"][0]["nodes"][0]["floating"] = json!("auto_on");
        assert!(watch.split_pair(&floating_ui, GAME, now).is_none());

        let mut tree = split(Some(GAME), vec![]);
        let stale = view(LAUNCHER.id, 501, "other", false, false, 0, 0);
        tree["nodes"][1]["nodes"].as_array_mut().unwrap().push(workspace(81, "9", false, vec![stale], vec![]));
        assert!(locate_view(&tree, LAUNCHER).is_none());
        assert!(watch.split_pair(&tree, GAME, now).is_none());
    }

    fn x11_game(node: &mut Value) {
        node["shell"] = json!("xwayland");
        node["app_id"] = Value::Null;
        node["window"] = json!(0x460001_u32);
        node["window_properties"] = json!({
            "class": "steam_app_42", "window_type": "normal", "transient_for": null
        });
    }

    #[test]
    fn w34_verified_xwayland_exit_pins_the_game_not_the_launcher() {
        let now = Instant::now();
        let mut watch = Watch::new(LAUNCHER.pid, process);
        let mut tree = split(Some(GAME), vec![]);
        let game = &mut tree["nodes"][1]["nodes"][0]["nodes"][1];
        x11_game(game);
        game["fullscreen_mode"] = json!(1);
        watch.event(&json!({"change":"new","container":game}), now);
        game["fullscreen_mode"] = json!(0);
        let exit = json!({"change":"fullscreen_mode","container":game});
        assert_eq!(watch.split_trigger(&exit, now), Some(GAME));
        watch.event_inner(&exit, now, false);
        let pair = watch.split_pair(&tree, GAME, now).expect("verified X11 split");
        assert_eq!(pair.launcher(), LAUNCHER);
        let mut moved = parked();
        let home = &mut moved["nodes"][1]["nodes"][0];
        home["focused"] = json!(false);
        home["nodes"] = json!([tree["nodes"][1]["nodes"][0]["nodes"][1]]);
        assert!(pair.parked_game_scene(&moved).is_some());
        for (field, bad) in [
            ("window", json!(0)), ("shell", json!("other")), ("floating", json!("user_on")),
            ("geometry", json!({"width":1,"height":1})),
            ("window_properties", json!({"transient_for":3})),
            ("window_properties", json!({"class":"steam_app_7","transient_for":null})),
            ("window_properties", json!({"class":"conhost.exe","transient_for":null})),
        ] {
            let mut parked_bad = moved.clone();
            parked_bad["nodes"][1]["nodes"][0]["nodes"][0][field] = bad.clone();
            assert!(pair.parked_game_scene(&parked_bad).is_none(), "{field}");
            let mut unparked_bad = tree.clone();
            unparked_bad["nodes"][1]["nodes"][0]["nodes"][1][field] = bad;
            assert!(watch.split_pair(&unparked_bad, GAME, now).is_none(), "{field}");
        }
        x11_game(&mut moved["nodes"][1]["nodes"][1]["nodes"][0]);
        assert!(pair.parked_game_scene(&moved).is_none(), "Home must remain native");
    }

    #[test]
    fn w34_pinned_scope_and_generation_rechecked_on_each_live_query() {
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};
        let now = Instant::now();
        let mut watch = ready(now);
        let pair = watch.split_pair(&split(Some(GAME), vec![]), GAME, now).unwrap();
        let state = Arc::new(AtomicU8::new(1));
        let lease = Lease::mock(pair.clone(), state.clone());
        assert!(watch.parked_game_is_live(&lease));
        for stale in [0, 2] {
            state.store(stale, Ordering::SeqCst);
            assert!(!watch.parked_game_is_live(&lease));
        }
        state.store(1, Ordering::SeqCst);
        let mut wrong_start = pair.clone();
        wrong_start.game_started += 1;
        assert!(!watch.parked_game_is_live(&Lease::mock(wrong_start, state.clone())));
        let mut wrong_scope = pair;
        wrong_scope.scope.push_str("-different");
        assert!(!watch.parked_game_is_live(&Lease::mock(wrong_scope, state)));
        let measured = |width| json!({"change":"focus","container":{
            "id":GAME.id,"pid":GAME.pid,"fullscreen_mode":0,"rect":{"width":width,"height":width}}});
        watch.event(&measured(1), now);
        assert!(!watch.parked_game_is_live(&lease));
        watch.event(&event("focus", GAME, 0), now); // sparse: still a placeholder
        assert!(!watch.parked_game_is_live(&lease));
        watch.event(&measured(720), now);
        assert!(watch.parked_game_is_live(&lease));
        watch.mapped.get_mut(&GAME.id).unwrap().process.console = true;
        assert!(!watch.parked_game_is_live(&lease));
    }

    #[test]
    fn w34_refocus_event_rejects_replaced_owner_or_mapped_placeholder() {
        use std::cell::RefCell;
        let now = Instant::now();
        let original = process(GAME.pid).unwrap();
        let owner = RefCell::new(original.clone());
        let mut watch = Watch::new(LAUNCHER.pid, |pid| (pid == GAME.pid).then(|| owner.borrow().clone()));
        watch.event(&event("new", GAME, 1), now);
        let mut tree = split(Some(GAME), vec![]);
        x11_game(&mut tree["nodes"][1]["nodes"][0]["nodes"][1]);
        let why = super::super::Reason::RefocusGame { game: GAME };
        for cause in ["start", "scope", "console", "placeholder", "unchanged"] {
            *owner.borrow_mut() = original.clone();
            watch.mapped.get_mut(&GAME.id).unwrap().placeholder = cause == "placeholder";
            match cause {
                "start" => owner.borrow_mut().started += 1,
                "scope" => owner.borrow_mut().scope.push_str("-different"),
                "console" => owner.borrow_mut().console = true,
                _ => (),
            }
            watch.event(&event("focus", LAUNCHER, 0), now);
            assert_eq!(watch.event(&event("focus", GAME, 0), now), (cause == "unchanged").then_some(why), "{cause}");
            assert_eq!(watch.select(&tree, why, now), (cause == "unchanged").then_some(GAME), "{cause}");
        }
        let mut dup = tree.clone();
        let stale = view(GAME.id, 999, "foreign", false, false, 0, 0);
        dup["nodes"][1]["nodes"].as_array_mut().unwrap().push(workspace(88, "8", false, vec![stale], vec![]));
        assert_eq!(watch.select(&dup, why, now), None);
        dup["nodes"][1]["nodes"][0]["nodes"][1]["fullscreen_mode"] = json!(1);
        assert!(!watch.refocus_confirmed(&dup, GAME));
        let mut small = tree;
        small["nodes"][1]["nodes"][0]["nodes"][1]["geometry"] = json!({"width":1,"height":1});
        assert_eq!(watch.select(&small, why, now), None);
    }

    #[test]
    fn native_split_only_moves_the_exact_unfocused_launcher() {
        let now = Instant::now();
        let mut watch = ready(now);
        let tree = split(Some(GAME), vec![]);
        let pair = watch.split_pair(&tree, GAME, now).unwrap();
        assert_eq!(pair.game(), GAME);
        assert_eq!(pair.launcher(), LAUNCHER);
        assert_eq!(pair.scope(), "app.slice/app-aurora-game42-99.scope");
        assert_eq!(
            pair.park_command(),
            r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#
        );
        assert_eq!(watch.split_trigger(&event("fullscreen_mode", GAME, 0), now), None);
        assert_eq!(watch.split_pair(&tree, GAME, now + Duration::from_secs(3)), None);
        for (pointer, value) in [
            ("/nodes/1/name", json!("DP-1")),
            ("/nodes/1/current_workspace", json!("9001")),
            ("/nodes/1/nodes/0/nodes/0/focused", json!(true)),
            ("/nodes/1/nodes/0/nodes/0/pid", json!(101)),
            ("/nodes/1/nodes/0/nodes/0/app_id", json!("Other")),
            ("/nodes/1/nodes/0/nodes/1/focused", json!(false)),
            ("/nodes/1/nodes/0/nodes/1/shell", json!("xwayland")),
            ("/nodes/1/nodes/0/nodes/1/rect/width", json!(950)),
            ("/nodes/1/nodes/0/nodes/1/fullscreen_mode", json!(1)),
            ("/nodes/1/nodes/0/floating_nodes", json!([{"type":"floating_con"}])),
            ("/nodes/1/nodes/0/floating_nodes", json!([{"id":10,"pid":313,"type":"con"}])),
            ("/nodes/0/nodes/0/floating_nodes", json!([{}])),
        ] {
            let mut bad = tree.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert_eq!(watch.split_pair(&bad, GAME, now), None, "{pointer}");
        }
        let mut third = tree.clone();
        third["nodes"][1]["nodes"][0]["nodes"].as_array_mut().unwrap().push(json!({"id":9}));
        assert_eq!(watch.split_pair(&third, GAME, now), None);
        let mut focused_launcher = split(Some(LAUNCHER), vec![]);
        focused_launcher["nodes"][1]["nodes"][0]["nodes"][1]["focused"] = json!(false);
        assert_eq!(watch.split_pair(&focused_launcher, GAME, now), None);
        watch.mapped.get_mut(&GAME.id).unwrap().process.started += 1;
        assert_eq!(watch.split_pair(&tree, GAME, now), None);
    }

    fn set_scaled_output(tree: &mut Value, scale: f32, width: i64, height: i64) {
        let output = &mut tree["nodes"][1];
        output["id"] = json!(70);
        output["scale"] = json!(scale);
        output["current_mode"] = json!({"width":1080,"height":1920,"refresh":59940});
        output["rect"] = json!({"x":0,"y":0,"width":width,"height":height});
        output["nodes"][0]["rect"] = output["rect"].clone();
    }

    #[test]
    fn m43j_native_logical_half_split_validates_physical_panel_and_exact_tiles() {
        let now = Instant::now();
        let watch = ready(now);
        for (scale, width, height) in [(1.25, 1536, 864), (1.75, 1097, 617)] {
            let mut tree = split(Some(GAME), vec![]);
            set_scaled_output(&mut tree, scale, width, height);
            let left = (width + 1) / 2;
            let tiles = &mut tree["nodes"][1]["nodes"][0]["nodes"];
            tiles[0]["floating"] = json!("auto_off");
            tiles[0]["rect"] = json!({"x":0,"y":0,"width":left,"height":height});
            tiles[1]["rect"] = json!({"x":left,"y":0,"width":width-left,"height":height});
            let pair = watch.split_pair(&tree, GAME, now).expect("rotated physical 1080x1920 with two logical tiles");
            assert_eq!(pair.launcher(), LAUNCHER);
            for (path, value) in [
                ("/nodes/1/current_mode", Value::Null),
                ("/nodes/1/current_mode/height", json!(1080)),
                ("/nodes/1/rect/x", json!(23)),
                ("/nodes/1/rect/width", json!(width + 1)),
                ("/nodes/1/nodes/0/rect/width", json!(1920)),
                ("/nodes/1/nodes/0/nodes/1/rect/x", json!(left - 1)),
                ("/nodes/1/nodes/0/nodes/1/rect/width", json!(width - left - 1)),
                ("/nodes/1/nodes/0/nodes/0/floating", json!("user_on")),
                ("/nodes/1/nodes/0/floating_nodes", json!([floating(21, 401, false)])),
            ] {
                let mut stale = tree.clone();
                *stale.pointer_mut(path).unwrap() = value;
                assert_eq!(watch.split_pair(&stale, GAME, now), None, "{path}");
            }
            let mut old = tree.clone();
            old["nodes"][1]["nodes"][0]["nodes"][0]["rect"] =
                json!({"x":0,"y":0,"width":960,"height":1080});
            old["nodes"][1]["nodes"][0]["nodes"][1]["rect"] =
                json!({"x":960,"y":0,"width":960,"height":1080});
            assert_eq!(watch.split_pair(&old, GAME, now), None, "stale tile geometry");
            let mut two_outputs = tree.clone();
            two_outputs["nodes"].as_array_mut().unwrap().push(output("DP-1", "2", vec![]));
            assert_eq!(watch.split_pair(&two_outputs, GAME, now), None);
            let mut xwayland = tree.clone();
            x11_game(&mut xwayland["nodes"][1]["nodes"][0]["nodes"][1]);
            assert_eq!(watch.split_pair(&xwayland, GAME, now), None, "do not extend XWayland");
        }
    }

    #[test]
    fn m43j_native_prepark_second_tree_must_prove_the_same_output_and_geometry() {
        let now = Instant::now();
        let watch = ready(now);
        let mut before = split(Some(GAME), vec![]);
        before["nodes"][1]["id"] = json!(70);
        let first = watch.split_pair(&before, GAME, now).unwrap();
        assert_eq!(watch.split_pair(&before, GAME, now), Some(first.clone()));
        for (field, changed) in [("id", json!(71)), ("transform", json!("270"))] {
            let mut second = before.clone();
            second["nodes"][1][field] = changed;
            assert_ne!(watch.split_pair(&second, GAME, now), Some(first.clone()), "{field}");
        }
        let mut reordered = before;
        let tiles = reordered["nodes"][1]["nodes"][0]["nodes"].as_array_mut().unwrap();
        tiles.swap(0, 1);
        tiles[0]["rect"]["x"] = json!(0);
        tiles[1]["rect"]["x"] = json!(960);
        assert_ne!(watch.split_pair(&reordered, GAME, now), Some(first));
    }

    #[test]
    fn m43j_native_scaled_titlebar_and_parked_target_keep_output_identity() {
        let now = Instant::now();
        let watch = ready(now);
        let mut tree = split(Some(GAME), vec![]);
        set_scaled_output(&mut tree, 1.5, 1280, 720);
        let ws = &mut tree["nodes"][1]["nodes"][0];
        ws["layout"] = json!("stacked");
        for tile in ws["nodes"].as_array_mut().unwrap() {
            tile["rect"] = json!({"x":0,"y":48,"width":1280,"height":672});
            tile["deco_rect"] = json!({"height":24});
        }
        let pair = watch.split_pair(&tree, GAME, now).expect("two proven logical titlebars");
        let mut moved = parked();
        set_scaled_output(&mut moved, 1.5, 1280, 720);
        let home = &mut moved["nodes"][1]["nodes"][0];
        home["focused"] = json!(false);
        home["layout"] = json!("stacked");
        home["nodes"] = json!([tree["nodes"][1]["nodes"][0]["nodes"][1]]);
        let witnessed = pair.parked_game_scene(&moved);
        assert!(witnessed.is_some());
        let mut replacement = moved.clone();
        replacement["nodes"][1]["id"] = json!(71);
        assert!(pair.parked_game_scene(&replacement).is_none());
        let mut rotated = moved.clone();
        rotated["nodes"][1]["transform"] = json!("270");
        assert!(rotated["nodes"][1]["id"] == json!(70));
        assert!(pair.parked_game_scene(&rotated).is_some());
        assert!(pair.parked_game_scene(&rotated) != witnessed);

        let tile = &mut moved["nodes"][1]["nodes"][0]["nodes"][0];
        tile["rect"]["height"] = json!(671);
        assert!(pair.parked_game_scene(&moved).is_none(), "bottom gap is not titlebar space");
        let ws = &mut tree["nodes"][1]["nodes"][0];
        ws["nodes"][0]["deco_rect"]["height"] = json!(16);
        assert_eq!(watch.split_pair(&tree, GAME, now), None, "wrong titlebar witness");
    }

    #[test]
    fn native_split_requires_own_new_game_and_observed_fullscreen_exit() {
        let now = Instant::now();
        let leave = event("fullscreen_mode", GAME, 0);
        let mut watch = Watch::new(LAUNCHER.pid, process);
        watch.event(&event("new", GAME, 0), now);
        assert_eq!(watch.split_trigger(&leave, now), None);
        watch.event(&event("fullscreen_mode", GAME, 1), now);
        watch.event(&event("focus", LAUNCHER, 0), now);
        assert_eq!(watch.split_trigger(&leave, now), None);
    }

    #[test]
    fn a_dialog_keeps_focus_and_does_not_cancel_the_split() {
        let now = Instant::now();
        // A dialog already mapped when the game leaves fullscreen must not
        // block the trigger.
        let mut early = Watch::new(LAUNCHER.pid, process);
        early.event(&event("new", GAME, 0), now);
        early.event(&event("fullscreen_mode", GAME, 1), now);
        early.event(&event("new", DIALOG, 0), now);
        let leave = event("fullscreen_mode", GAME, 0);
        assert_eq!(early.split_trigger(&leave, now), Some(GAME));
        early.event(&leave, now);

        let mut watch = ready(now);
        watch.event(&event("new", DIALOG, 0), now);
        let mut t = split(Some(DIALOG), vec![floating(DIALOG.id, DIALOG.pid, true)]);
        t["nodes"][1]["nodes"][0]["nodes"][1]["focused"] = json!(false);
        let pair = watch.split_pair(&t, GAME, now).unwrap();
        assert_eq!(pair.game(), GAME);
        // A dialog we did not observe in the launch scope is never accepted.
        let mut stranger = t.clone();
        stranger["nodes"][1]["nodes"][0]["floating_nodes"][0]["pid"] = json!(401);
        assert_eq!(watch.split_pair(&stranger, GAME, now), None);
        let mut unowned = t.clone();
        unowned["nodes"][1]["nodes"][0]["floating_nodes"] = json!([floating(11, GAME.pid, false)]);
        assert_eq!(watch.split_pair(&unowned, GAME, now), None);
        let mut foreign_focus = t.clone();
        foreign_focus["nodes"][1]["nodes"][0]["floating_nodes"] = json!([floating(11, GAME.pid, false)]);
        foreign_focus["nodes"][1]["nodes"][0]["nodes"][1]["focused"] = json!(false);
        foreign_focus["nodes"][1]["nodes"][0]["floating_nodes"][0]["focused"] = json!(false);
        assert_eq!(watch.split_pair(&foreign_focus, GAME, now), None);
    }

    #[test]
    fn m46y_hidden_popup_focus_cannot_authorize_native_split() {
        let now = Instant::now();
        let mut watch = ready(now);
        watch.event(&event("new", DIALOG, 0), now);
        for stacked in [false, true] {
            let mut tree = split(Some(DIALOG), vec![floating(DIALOG.id, DIALOG.pid, true)]);
            if stacked {
                let ws = &mut tree["nodes"][1]["nodes"][0];
                ws["layout"] = json!("stacked");
                ws["nodes"][0]["visible"] = json!(false);
                for tile in ws["nodes"].as_array_mut().unwrap() {
                    tile["rect"] = rect();
                }
            }
            let visible = watch.split_pair(&tree, GAME, now).expect("visible owned dialog keeps focus");
            assert_eq!(visible.game(), GAME);
            let mut stale = tree.clone();
            stale["nodes"][1]["nodes"][0]["floating_nodes"][0]["visible"] = json!(false);
            assert!(watch.split_pair(&stale, GAME, now).is_none(),
                "an invisible dialog with stale focus is not foreground for parking");
            // An unfocused, hidden popup is not a permanent veto: a fresh game
            // focus on the same scope and measured tiles can authorize the pair.
            let ws = &mut stale["nodes"][1]["nodes"][0];
            ws["floating_nodes"][0]["focused"] = json!(false);
            ws["nodes"][1]["focused"] = json!(true);
            assert_eq!(watch.split_pair(&stale, GAME, now), Some(visible));
        }
    }

    #[test]
    fn m46y_repeated_native_menu_visits_require_fresh_game_focus() {
        use super::super::{MenuPhase, managed_menu_scene};
        let full = (0, 0, 1920, 1080);
        let before = m44r_menu_tree(full, full, true, false);
        let covered = m44r_menu_tree(full, full, false, true);
        let returned = m44r_menu_tree(full, full, false, false);
        for _ in 0..3 {
            let lease = managed_menu_scene(&before, LAUNCHER.pid, None, MenuPhase::Before, process)
                .expect("fresh native fullscreen before switching menus");
            let during = |tree| managed_menu_scene(tree, LAUNCHER.pid, Some(&lease), MenuPhase::Exclusive, process);
            let back = |tree| managed_menu_scene(tree, LAUNCHER.pid, Some(&lease), MenuPhase::Returned, process);
            assert!(during(&covered).is_some());
            assert!(back(&covered).is_none(), "the menu still owns the keyboard");
            let mut popup = covered.clone();
            popup["nodes"][0]["nodes"][0]["floating_nodes"] =
                json!([floating(DIALOG.id, DIALOG.pid, true)]);
            assert!(during(&popup).is_none() && back(&popup).is_none());
            let narrow = m44r_menu_tree(full, (0, 0, 960, 1080), false, false);
            assert!(back(&narrow).is_none());
            let mut hidden = returned.clone();
            hidden["nodes"][0]["nodes"][0]["nodes"][0]["nodes"][0]["visible"] = json!(false);
            assert!(back(&hidden).is_none());
            assert!(back(&returned).is_some(), "the original full-width visible game regained focus");
        }
    }

    #[test]
    fn restore_moves_the_launcher_home_and_then_makes_it_fullscreen() {
        let now = Instant::now();
        let pair = pair(now);
        let move_plan = Plan::Move { from: PARK.into(), to: "1".into() };
        assert_eq!(pair.plan(&parked()), move_plan);
        assert_eq!(
            pair.restore_command(PARK, "1").unwrap(),
            r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#
        );
        assert_eq!(pair.restore_command("9001; exit", "1"), None);
        assert_eq!(pair.plan(&on_home(false, false)), Plan::FocusHome { home: "1".into() });
        assert_eq!(pair.plan(&on_home(true, true)), Plan::Done);
        assert_eq!(pair.plan(&on_home(true, false)), Plan::FocusHome { home: "1".into() });
        assert_eq!(pair.plan(&on_home(false, true)), Plan::ShowHome { home: "1".into() });

        // Background fullscreen on home while the user is on workspace 2 remains Done.
        let mut bg_launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 1);
        bg_launcher["rect"] = rect();
        let bg_home = workspace(3, "1", false, vec![bg_launcher], vec![]);
        let other = view(20, 401, "Other", true, true, 0, 0);
        let second = workspace(11, "2", false, vec![other], vec![]);
        let bg_tree = root(vec![output("DSI-1", "2", vec![bg_home, second])]);
        assert_eq!(pair.plan(&bg_tree), Plan::Done);
    }

    #[test]
    fn urgent_flag_does_not_strand_a_known_parked_launcher_but_still_blocks_initial_discovery() {
        let now = Instant::now();
        // Initial launcher discovery still excludes urgent=true.
        let watch = ready(now);
        let mut urgent_split = split(Some(GAME), vec![]);
        urgent_split["nodes"][1]["nodes"][0]["nodes"][0]["urgent"] = json!(true);
        assert_eq!(watch.split_pair(&urgent_split, GAME, now), None);

        // Once the launcher is already identified and parked on workspace 9001,
        // urgent=true on the launcher (or its workspace) must NOT block restore.
        let pair = pair(now);
        let mut urgent_parked = parked();
        urgent_parked["nodes"][1]["nodes"][1]["urgent"] = json!(true);
        urgent_parked["nodes"][1]["nodes"][1]["nodes"][0]["urgent"] = json!(true);
        assert_eq!(
            pair.plan(&urgent_parked),
            Plan::Move { from: PARK.into(), to: "1".into() }
        );

        // After moving back to workspace 1, urgent=true still allows fullscreen restore.
        let mut urgent_home = on_home(false, false);
        urgent_home["nodes"][1]["nodes"][0]["nodes"][0]["urgent"] = json!(true);
        assert_eq!(
            pair.plan(&urgent_home),
            Plan::FocusHome { home: "1".into() }
        );

        // Identity, sticky, floating, and other-window guards remain enforced even when urgent=true.
        let mut sticky_parked = urgent_parked.clone();
        sticky_parked["nodes"][1]["nodes"][1]["nodes"][0]["sticky"] = json!(true);
        assert_eq!(pair.plan(&sticky_parked), Plan::Wait);

        let mut busy_home = urgent_parked.clone();
        busy_home["nodes"][1]["nodes"][0]["nodes"] = json!([view(20, 401, "Other", true, true, 0, 0)]);
        assert_eq!(pair.plan(&busy_home), Plan::Wait);
    }

    #[test]
    fn focus_elsewhere_never_moves_the_launcher_back_over_the_user() {
        let now = Instant::now();
        let pair = pair(now);
        // The user switched to another window on the home workspace.
        let other = view(20, 401, "Other", true, true, 0, 0);
        let home = workspace(3, "1", false, vec![other], vec![]);
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let tree = root(vec![output("DSI-1", "1", vec![home, away])]);
        assert_eq!(pair.plan(&tree), Plan::Wait);
        // The user's dialog also blocks the move until it closes.
        let dialog = floating(DIALOG.id, DIALOG.pid, true);
        let home = workspace(3, "1", false, vec![], vec![dialog]);
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let tree = root(vec![output("DSI-1", "1", vec![home, away])]);
        assert_eq!(pair.plan(&tree), Plan::Wait);
        // Once the user is on the empty home workspace again it restores.
        assert_eq!(pair.plan(&parked()), Plan::Move { from: PARK.into(), to: "1".into() });
    }

    #[test]
    fn a_launcher_the_user_is_viewing_or_moved_is_released_not_restealed() {
        let now = Instant::now();
        let pair = pair(now);
        // The user switched to the parked workspace: launcher is visible and
        // focused, home is no longer the focused workspace.
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", true, true, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let home = workspace(3, "1", false, vec![], vec![]);
        let tree = root(vec![output("DSI-1", PARK, vec![home, away])]);
        assert_eq!(pair.plan(&tree), Plan::Done);
        // Another application moved the launcher somewhere else.
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, true, 0, 0);
        let other = workspace(11, "2", true, vec![launcher], vec![]);
        let away = workspace(9, PARK, false, vec![], vec![]);
        let home = workspace(3, "1", false, vec![], vec![]);
        let tree = root(vec![output("DSI-1", "2", vec![home, away, other])]);
        assert_eq!(pair.plan(&tree), Plan::Done);
        // A temporarily disabled output removes the launcher from GET_TREE;
        // its close event is what releases the lease.
        let home = workspace(3, "1", true, vec![], vec![]);
        let away = workspace(9, PARK, false, vec![], vec![]);
        let tree = root(vec![output("DSI-1", "1", vec![home, away])]);
        assert_eq!(pair.plan(&tree), Plan::Wait);
    }

    #[test]
    fn home_workspace_and_output_changes_do_not_strand_the_launcher() {
        let now = Instant::now();
        let pair = pair(now);
        // The user is on another workspace while the home workspace is still
        // empty: move back in the background (fullscreen will not focus it).
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let home = workspace(3, "1", false, vec![], vec![]);
        let other = view(20, 401, "Other", true, true, 0, 0);
        let second = workspace(11, "2", false, vec![other], vec![]);
        let tree = root(vec![output("DSI-1", "2", vec![home, away, second])]);
        assert_eq!(pair.plan(&tree), Plan::Move { from: PARK.into(), to: "1".into() });
        // The panel was reconfigured under a new output name; the workspace
        // moved with it and is still usable.
        assert_eq!(pair.plan(&parked_on("DP-1")), Plan::Move { from: PARK.into(), to: "1".into() });
        // The original workspace was destroyed while focus is elsewhere on
        // the original output: recreate it and restore in the background.
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let second = workspace(11, "2", false, vec![view(20, 401, "Other", true, true, 0, 0)], vec![]);
        let tree = root(vec![output("DSI-1", "2", vec![away, second])]);
        assert_eq!(pair.plan(&tree), Plan::Move { from: PARK.into(), to: "1".into() });
        // The original output is gone: wait instead of recreating the
        // workspace on an unrelated display.
        let launcher = view(LAUNCHER.id, LAUNCHER.pid, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, PARK, false, vec![launcher], vec![]);
        let second = workspace(11, "2", false, vec![view(20, 401, "Other", true, true, 0, 0)], vec![]);
        let tree = root(vec![output("DP-1", "2", vec![away, second])]);
        assert_eq!(pair.plan(&tree), Plan::Wait);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_events_path_parses_populated_and_rejects_a_replaced_unit() {
        use std::fs;

        let now = Instant::now();
        let pair = pair(now);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("aurora-split-events-{}-{stamp}.tmp", std::process::id()));
        fs::write(&path, b"populated 1\n").unwrap();
        let file = File::open(&path).unwrap();
        let lease = Lease { pair, path: path.clone(), fd: LeaseFd::Poll(file) };
        assert_eq!(lease.populated(), Some(true));
        fs::write(&path, b"populated 0\n").unwrap();
        assert_eq!(lease.populated(), Some(false));
        fs::remove_file(&path).unwrap();
        // --collect removes the unit; a missing path also means empty.
        assert_eq!(lease.populated(), Some(false));
    }

    #[test]
    fn stacking_and_tabbed_layouts_support_full_width_split_pair_and_parked_game_scene() {
        let now = Instant::now();
        let watch = ready(now);
        for (layout, y, height, ui_visible) in [
            ("stacked", 0, 1080, false),
            ("stacked", 24, 1056, false),
            ("tabbed", 24, 1056, true),
        ] {
            let mut tree = split(Some(GAME), vec![]);
            tree["nodes"][1]["nodes"][0]["layout"] = json!(layout);
            tree["nodes"][1]["nodes"][0]["nodes"][0]["rect"] = json!({"x": 0, "y": y, "width": 1920, "height": height});
            tree["nodes"][1]["nodes"][0]["nodes"][0]["visible"] = json!(ui_visible);
            tree["nodes"][1]["nodes"][0]["nodes"][1]["rect"] = json!({"x": 0, "y": y, "width": 1920, "height": height});
            let pair = watch.split_pair(&tree, GAME, now).expect(layout);
            assert_eq!(pair.game(), GAME);
            if layout == "stacked" {
                let mut wrapped = tree.clone();
                let ws = &mut wrapped["nodes"][1]["nodes"][0];
                let children = ws["nodes"].take();
                ws["nodes"] = json!([{"type":"con","id":1173,"layout":"stacked",
                    "focused":false,"nodes":children,"floating_nodes":[]}]);
                assert_eq!(watch.split_pair(&wrapped, GAME, now).unwrap().game(), GAME);
                wrapped["nodes"][1]["nodes"][0]["nodes"][0]["layout"] = json!("splith");
                assert_eq!(watch.split_pair(&wrapped, GAME, now), None);
            }

            // Non-full-width rects are still rejected in stacking/tabbed layouts.
            let mut narrow = tree.clone();
            narrow["nodes"][1]["nodes"][0]["nodes"][1]["rect"]["width"] = json!(960);
            assert_eq!(watch.split_pair(&narrow, GAME, now), None, "{layout}");

            // Parked scene accepts full-width game rects (1920x1080 and titlebar-offset 1920x1056).
            let mut moved = parked();
            let home = &mut moved["nodes"][1]["nodes"][0];
            home["layout"] = json!(layout);
            home["focused"] = json!(false);
            home["nodes"] = json!([tree["nodes"][1]["nodes"][0]["nodes"][1]]);
            assert!(pair.parked_game_scene(&moved).is_some(), "{layout}");
        }
    }

    // Use the actual menu lifecycle on an offline GET_TREE payload. The
    // workspace origin is global, and the focused layer is not an IPC view.
    fn m44r_menu_tree(bounds: Rect, game: Rect, fullscreen: bool, exclusive: bool) -> Value {
        let (x, y, width, height) = bounds;
        let bounds = json!({"x": x, "y": y, "width": width, "height": height});
        let (x, y, width, height) = game;
        let game = json!({
            "id": GAME.id, "pid": GAME.pid, "type": "con", "shell": "xdg_shell",
            "app_id": "steam_app_42", "fullscreen_mode": u8::from(fullscreen),
            "visible": true, "focused": !exclusive, "border": "none",
            "deco_rect": {"height": 0},
            "rect": {"x":x,"y":y,"width":width,"height":height}
        });
        json!({"id": 1, "type": "root", "focus": [2], "nodes": [{
            "id": 2, "type": "output", "name": "DSI-1", "active": true,
            "current_workspace": "1", "rect": bounds, "focus": [3], "nodes": [{
                "id": 3, "type": "workspace", "name": "1", "output": "DSI-1",
                "layout": "stacked", "rect": bounds, "focus": [1173],
                "floating_nodes": [], "nodes": [{
                    "id": 1173, "type": "con", "layout": "stacked",
                    "focus": [GAME.id], "floating_nodes": [], "nodes": [game]
                }]
            }]
        }]})
    }

    fn m44r_menu_scene(
        tree: &Value,
        known: Option<&super::super::MenuFullscreen>,
        phase: super::super::MenuPhase,
    ) -> Option<super::super::MenuFullscreen> {
        let ws = super::super::super::ipc::active_workspace_one(tree)?;
        super::super::menu_scene_on(tree, ws, LAUNCHER.pid, known, phase, process)
    }

    #[test]
    fn m44r_native_stacked_menu_keeps_original_logical_bounds() {

        for (full, stacked) in [
            ((420, -96, 1920, 1080), (420, -72, 1920, 1056)),
            ((-1920, 160, 1920, 1080), (-1920, 208, 1920, 1032)),
        ] {
            let before = m44r_menu_tree(full, full, true, false);
            let original = m44r_menu_scene(&before, None, super::super::MenuPhase::Before)
                .expect("full native game on a nonzero workspace");
            let covered = m44r_menu_tree(full, stacked, false, true);
            let returned = m44r_menu_tree(full, stacked, false, false);
            assert!(m44r_menu_scene(&covered, Some(&original), super::super::MenuPhase::Exclusive).is_some());
            assert!(m44r_menu_scene(&returned, Some(&original), super::super::MenuPhase::Returned).is_some());
            assert!(m44r_menu_scene(&covered, Some(&original), super::super::MenuPhase::Returned).is_none());

            let (x, y, _, height) = full;
            let half = (x, y, 960, height);
            let half_game = m44r_menu_tree(full, half, false, false);
            assert!(m44r_menu_scene(&half_game, Some(&original), super::super::MenuPhase::Returned).is_none());
            let resized = m44r_menu_tree(half, half, false, false);
            assert!(m44r_menu_scene(&resized, Some(&original), super::super::MenuPhase::Returned).is_none(),
                "same workspace ID on newly 960-wide output must not reuse the old menu witness");
            let shifted = (x + 1, y, 1920, height);
            let moved = m44r_menu_tree(shifted, shifted, false, true);
            assert!(m44r_menu_scene(&moved, Some(&original), super::super::MenuPhase::Exclusive).is_none(),
                "same workspace ID after output relocation is not the old scene");
            let reopened = m44r_menu_tree(shifted, shifted, true, false);
            let fresh = m44r_menu_scene(&reopened, None, super::super::MenuPhase::Before)
                .expect("fresh menu may bind the new geometry");
            assert!(m44r_menu_scene(&moved, Some(&fresh), super::super::MenuPhase::Exclusive).is_some());

            // An actual floating toplevel is not a keyboard layer. Its rectangle
            // cannot substitute for the tiles even if its PID belongs to the game.
            let mut floating_dialog = returned.clone();
            floating_dialog["nodes"][0]["nodes"][0]["floating_nodes"] =
                json!([floating(DIALOG.id, DIALOG.pid, false)]);
            assert!(m44r_menu_scene(&floating_dialog, Some(&original), super::super::MenuPhase::Returned).is_none());
        }
    }

    #[test]
    fn m44r_native_stacked_menu_rejects_unrepresentable_bottom_edges() {
        let workspace = (12, i64::MAX - 20, 1920, 1080);
        let game = (12, i64::MAX - 10, 1920, 1070);
        let returned = m44r_menu_tree(workspace, game, false, false);
        assert!(m44r_menu_scene(&returned, None, super::super::MenuPhase::Returned).is_none(),
            "two overflowing edges do not prove a matching workspace bottom");
    }
    #[test]
    fn m49l_menu_witness_tracks_current_output_and_workspace_through_reflow() {
        use super::super::MenuPhase::{Before, Exclusive, Returned};

        let full = (-1536, 120, 1536, 864);
        let double_titlebar = (-1536, 168, 1536, 816);
        let before = m44r_menu_tree(full, full, true, false);
        let original = m44r_menu_scene(&before, None, Before).expect("original fullscreen tile");

        // A physical output can move in the array without changing its identity.
        // A floating dialog on an inactive workspace is not a local co-resident.
        let inactive = json!({
            "id": 41, "type": "output", "name": "DP-2", "active": false,
            "current_workspace": "8", "nodes": [{
                "id": 42, "type": "workspace", "name": "8", "output": "DP-2",
                "nodes": [], "floating_nodes": [floating(43, 801, false)]
            }]
        });
        let mut covered = m44r_menu_tree(full, double_titlebar, false, true);
        covered["nodes"].as_array_mut().unwrap().insert(0, inactive);
        let covered_workspace = &mut covered["nodes"][1]["nodes"][0];
        covered_workspace["nodes"][0]["nodes"][0]["deco_rect"]["height"] = json!(24);
        covered_workspace["nodes"][0]["nodes"][0]["border"] = json!("normal");
        assert!(m44r_menu_scene(&covered, Some(&original), Exclusive).is_some());
        assert!(m44r_menu_scene(&covered, Some(&original), Returned).is_none());

        let mut returned = covered.clone();
        returned["nodes"][1]["nodes"][0]["nodes"][0]["nodes"][0]["focused"] = json!(true);
        assert!(m44r_menu_scene(&returned, Some(&original), Returned).is_some());

        let mut second_active_output = returned.clone();
        second_active_output["nodes"][0]["active"] = json!(true);
        assert!(m44r_menu_scene(&second_active_output, Some(&original), Returned).is_none());

        let mut hidden_workspace = returned.clone();
        hidden_workspace["nodes"][1]["nodes"][0]["visible"] = json!(false);
        assert!(m44r_menu_scene(&hidden_workspace, Some(&original), Returned).is_none());

        let mut on_other_workspace = returned.clone();
        let output = &mut on_other_workspace["nodes"][1];
        output["current_workspace"] = json!("2");
        output["nodes"].as_array_mut().unwrap().push(workspace(33, "2", false, vec![], vec![]));
        // A stale focused leaf, and even a stale root focus chain, cannot make
        // workspace 1 current while the output reports workspace 2.
        assert!(m44r_menu_scene(&on_other_workspace, Some(&original), Returned).is_none());

        let mut popup = returned.clone();
        popup["nodes"][1]["nodes"][0]["nodes"][0]["floating_nodes"] =
            json!([floating(DIALOG.id, DIALOG.pid, false)]);
        assert!(m44r_menu_scene(&popup, Some(&original), Returned).is_none());

        let mut narrow = returned.clone();
        narrow["nodes"][1]["nodes"][0]["nodes"][0]["nodes"][0]["rect"]["width"] = json!(1535);
        assert!(m44r_menu_scene(&narrow, Some(&original), Returned).is_none());

        let moved = (0, -240, 1280, 720);
        let mut relocated = m44r_menu_tree(moved, (0, -192, 1280, 672), false, false);
        relocated["nodes"][0]["name"] = json!("DP-1");
        relocated["nodes"][0]["nodes"][0]["output"] = json!("DP-1");
        assert!(m44r_menu_scene(&relocated, Some(&original), Returned).is_none());
        let mut reopened = m44r_menu_tree(moved, moved, true, false);
        reopened["nodes"][0]["name"] = json!("DP-1");
        reopened["nodes"][0]["nodes"][0]["output"] = json!("DP-1");
        let fresh = m44r_menu_scene(&reopened, None, Before).expect("fresh relocated scene");
        assert!(m44r_menu_scene(&relocated, Some(&fresh), Returned).is_some());
    }

    #[test]
    fn m49l_scaled_park_stacks_require_full_width_and_exact_titlebar_inset() {
        let output = json!({
            "id": 70, "transform": "270", "scale": 1.25,
            "current_mode": {"width": 1080, "height": 1920},
            "rect": {"x": 0, "y": 0, "width": 1536, "height": 864}
        });
        let geometry = ParkGeometry::from_output(&output).expect("exact physical-mode witness");
        let tile = |top, width, height| json!({
            "rect": {"x": 0, "y": top, "width": width, "height": height},
            "deco_rect": {"height": 24}
        });
        for (top, width, height, expected) in [
            (0, 1536, 864, true),
            (24, 1536, 840, true),
            (48, 1536, 816, true),
            (47, 1536, 817, false),
            (48, 1535, 816, false),
            (48, 1536, 815, false),
        ] {
            let node = tile(top, width, height);
            assert_eq!(geometry.stacked_tile(&node, super::rect(&node).unwrap()), expected,
                "top={top}, width={width}, height={height}");
        }
    }
}
