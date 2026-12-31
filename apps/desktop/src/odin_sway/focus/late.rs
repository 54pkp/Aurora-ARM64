//! Bounded continuation of one actually observed native window::new.
//! A late cgroup/label/geometry is not launch authority: command admission
//! still needs the exact live Aurora launch scope and original process birth.
use super::{Process, Reason, SurfaceRole, View, Watch};
use serde_json::Value;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(2);
const ATTEMPTS: u8 = 8;
type Birth = fn(u32, u32) -> Option<u64>;

#[derive(Default)]
pub(super) struct Pending {
    birth: Option<Birth>,
    map: Option<Mapping>,
    // An abandoned real new event cannot renew its deadline through duplicate
    // new packets; retire the spent container only on its actual close.
    seen: std::collections::HashSet<u64>,
}

#[derive(Clone)]
struct Mapping {
    view: View,
    birth: u64,
    home: View,
    workspace: Option<u64>,
    owner: Option<Process>,
    label: Option<u32>,
    expires: Instant,
    remaining: u8,
}

pub(in super::super) enum Poll {
    Stop,
    Wait,
    Ready(Reason),
}

/// Read the initial process generation even before systemd has placed it in
/// its final scope. Do not accept a process already in a different game scope.
/// This is provisional observation only; process() must later prove ownership.
#[cfg(target_os = "linux")]
pub(in super::super) fn birth(pid: u32, launcher: u32) -> Option<u64> {
    use std::{fs, os::unix::fs::MetadataExt};
    if pid <= 1 || pid == launcher { return None; }
    let path = format!("/proc/{pid}");
    // SAFETY: geteuid has no preconditions.
    if fs::metadata(&path).ok()?.uid() != unsafe { libc::geteuid() } { return None; }
    let stamp = || {
        let raw = fs::read_to_string(format!("{path}/stat")).ok()?;
        let tail = raw.rsplit_once(") ")?.1;
        if tail.starts_with("Z ") || tail.starts_with("X ") { return None; }
        tail.split_ascii_whitespace().nth(19)?.parse::<u64>().ok()
    };
    let started = stamp()?;
    let group = fs::read_to_string(format!("{path}/cgroup")).ok()?;
    if group.contains("app-aurora-game") && super::launch_scope(&group, launcher).is_none() {
        return None;
    }
    (stamp()? == started).then_some(started)
}

impl<F: Fn(u32) -> Option<Process>> Watch<F> {
    pub(in super::super) fn enable_late_native(&mut self, birth: Birth) {
        self.late_native.birth = Some(birth);
    }

    pub(in super::super) fn cancel_late_native(&mut self) {
        self.late_native.map = None;
    }

    pub(in super::super) fn late_native_target(&self) -> Option<View> {
        self.late_native.map.as_ref().map(|m| m.view)
    }

    pub(in super::super) fn late_native_waiting(&self, now: Instant) -> bool {
        self.late_native.map.as_ref().is_some_and(|m| now < m.expires && m.remaining > 0)
    }

    pub(super) fn late_native_supersedes(&self, view: View, scope: &str, now: Instant) -> bool {
        self.late_native.map.as_ref().is_some_and(|m| {
            now < m.expires
                && m.remaining > 0
                && m.view != view
                && m.view.pid != view.pid
                && m.owner.as_ref().is_none_or(|p| p.scope != scope)
        })
    }

    fn is_previous_game_for_late(&self, view: View, m: &Mapping) -> bool {
        view != m.view
            && view != m.home
            && view.pid != m.view.pid
            && self.mapped.get(&view.id).is_some_and(|w| {
                w.view == view
                    && !w.process.console
                    && m.owner.as_ref().is_none_or(|p| p.scope != w.process.scope)
            })
    }

    /// No rearming from snapshots, reconnect, or subsequent title/size events.
    /// A new event alone is not sufficient: keep the observed Home foreground
    /// and original PID birth, and fail closed if either is unavailable.
    pub(in super::super) fn reserve_late_native(&mut self, event: &Value, now: Instant) {
        if self.late_native.map.as_ref().is_some_and(|m| now >= m.expires || m.remaining == 0) {
            self.late_native.map = None;
        }
        if event["change"] != "new" || self.late_native.map.is_some() || !self.launcher_focused {
            return;
        }
        let node = &event["container"];
        let Some(view) = View::from(node) else { return };
        let Some(home) = self.last_focused.filter(|v| v.pid == self.launcher) else { return };
        if view.pid == self.launcher || node["focused"] == true || node["visible"] == true
            || node["fullscreen_mode"] != 0
            || !matches!(node["shell"].as_str(), None | Some("xdg_shell" | "xwayland"))
            || super::is_secondary_surface(node)
            || node["sticky"] == true
            || node["scratchpad_state"].as_str().is_some_and(|s| s != "none")
            || self.mapped.contains_key(&view.id)
            || self.late_native.seen.contains(&view.id) || self.late_native.seen.len() >= super::MAX_WINDOWS
        { return; }
        let Some(started) = self.late_native.birth.and_then(|f| f(view.pid, self.launcher)) else { return };
        let owner = (self.identify)(view.pid);
        let label = super::steam_app_id(node);
        if let Some(p) = &owner {
            let app = p.scope.rsplit('/').next().and_then(|u| super::launch_unit_id(u, self.launcher));
            if p.started != started || p.console || app.is_none() || label.is_some_and(|l| Some(l) != app) {
                return;
            }
            // A fully classified, owned native event already has its normal
            // scheduled presentation, with existing native retries.
            if label.is_some() && super::owned_role(node, p, self.launcher).is_some() {
                return;
            }
        }
        self.late_native.seen.insert(view.id);
        self.late_native.map = Some(Mapping {
            view, birth: started, home, workspace: None, owner, label,
            expires: now + WINDOW, remaining: ATTEMPTS,
        });
    }

    /// Do not use a delayed initial presentation after a real intervening
    /// focus/workspace/structural transition or a changed container identity.
    pub(in super::super) fn revoke_late_native_on_event(&mut self, event: &Value) -> bool {
        let node = &event["container"];
        let change = event["change"].as_str();
        if change == Some("close") {
            if let Some(id) = node["id"].as_u64().filter(|&id| id > 0) {
                self.late_native.seen.remove(&id);
            }
        }
        let Some(m) = &self.late_native.map else { return false };
        let view = View::from(node);
        let same = view == Some(m.view);
        let same_home = view == Some(m.home);
        // Popup/card/IME dismissal, redundant focus on the same fullscreen Home,
        // or delayed close/focus from a withdrawn or previous game must not abort
        // a newly witnessed native game birth; late_scene still verifies the exact
        // two-window scene on both fresh GET_TREE snapshots before any command.
        if !same && !same_home {
            let non_primary = super::is_transient_or_placeholder_focus(node)
                || view.is_some_and(|v| {
                    self.mapped.get(&v.id).is_some_and(|w| w.view == v && w.process.console)
                });
            let withdrawn = view.is_some_and(|v| self.is_withdrawn(v));
            let previous_game = view.is_some_and(|v| self.is_previous_game_for_late(v, m));
            if (non_primary || withdrawn)
                && matches!(change, Some("focus" | "close" | "floating" | "fullscreen_mode"))
            {
                return false;
            }
            if previous_game && matches!(change, Some("focus" | "close")) {
                return false;
            }
        }
        if same_home
            && change == Some("focus")
            && !super::is_transient_or_placeholder_focus(node)
            && node["shell"].as_str().is_none_or(|s| s == "xdg_shell")
            && node["app_id"].as_str().is_none_or(|id| id == self.launcher_app_id())
            && (node["fullscreen_mode"].is_null() || node["fullscreen_mode"] == 1)
        {
            return false;
        }
        let revoke = matches!(change, Some("focus" | "move" | "new" | "close"))
            || (!same && matches!(change, Some("floating" | "fullscreen_mode")))
            || (node["id"].as_u64() == Some(m.view.id) && (!same
                || super::is_secondary_surface(node) || node["fullscreen_mode"] == 1
                || node["fullscreen_mode"] == 2));
        if revoke { self.cancel_late_native(); }
        revoke
    }

    /// Strictly narrower than ordinary presentation: exactly the original
    /// Home and the candidate, no foreign process, no alternate focus owner.
    fn late_scene<'a>(&self, root: &'a Value, m: &Mapping, initial: bool) -> Option<(u64, &'a Value)> {
        let ws = super::unique_game_workspace(root, m.view)?;
        if !std::ptr::eq(ws, super::focus_search_root(root)?)
            || !ws["output"].as_str().is_some_and(super::is_managed_focus_output)
        { return None; }
        let id = ws["id"].as_u64().filter(|&id| id != 0)?;
        if m.workspace.is_some_and(|old| old != id) { return None; }
        let mut home_count = 0;
        let mut focused_count = 0;
        let mut global_fullscreen = false;
        super::visit_scene(root, None, &mut |_, n| {
            if n["id"].as_u64() == Some(m.home.id) { home_count += 1; }
            if n["focused"] == true { focused_count += 1; }
            global_fullscreen |= n["fullscreen_mode"] == 2;
        });
        if home_count != 1 || focused_count != 1 || global_fullscreen { return None; }
        let mut views = Vec::new();
        super::scene_all(ws, None, &mut views)?;
        if views.len() != 2 { return None; }
        let mut target = None;
        let mut home = false;
        for (_, n) in views {
            let v = View::from(n)?;
            if v == m.home {
                home = super::eligible_known_launcher(n)
                    && n["shell"] == "xdg_shell" && n["app_id"] == self.launcher_app_id()
                    && n["focused"] == true && n["visible"] == true
                    && (!initial || n["fullscreen_mode"] == 1);
            } else if v == m.view {
                if n["focused"] != false || n["fullscreen_mode"] != 0 || n["sticky"] == true
                    || !matches!(n["shell"].as_str(), None | Some("xdg_shell" | "xwayland"))
                    || super::is_secondary_surface(n)
                    || n["scratchpad_state"].as_str().is_some_and(|s| s != "none")
                { return None; }
                target = Some(n);
            } else { return None; }
        }
        if !home { return None; }
        Some((id, target?))
    }

    fn late_owner(&self, m: &Mapping) -> Option<Option<Process>> {
        if (self.late_native.birth?)(m.view.pid, self.launcher)? != m.birth { return None; }
        let owner = (self.identify)(m.view.pid);
        if m.owner.as_ref().is_some_and(|p| owner.as_ref() != Some(p)) { return None; }
        if let Some(p) = &owner {
            let app = p.scope.rsplit('/').next().and_then(|u| super::launch_unit_id(u, self.launcher))?;
            if p.console || p.started != m.birth || m.label.is_some_and(|l| l != app) { return None; }
        }
        Some(owner)
    }

    pub(in super::super) fn poll_late_native(&mut self, tree: &Value, now: Instant) -> Poll {
        let Some(mut m) = self.late_native.map.take() else { return Poll::Stop };
        if now >= m.expires || m.remaining == 0 { return Poll::Stop; }
        m.remaining -= 1;
        let Some((ws, target)) = self.late_scene(tree, &m, true) else { return Poll::Stop };
        m.workspace = Some(ws);
        let Some(owner) = self.late_owner(&m) else { return Poll::Stop };
        m.owner = owner;
        let label = super::steam_app_id(target);
        if m.label.is_some() && label.is_some() && m.label != label { return Poll::Stop; }
        if m.label.is_none() { m.label = label; }
        let ready = m.owner.as_ref().is_some_and(|p| {
            let app = p.scope.rsplit('/').next().and_then(|u| super::launch_unit_id(u, self.launcher));
            label.is_some() && label == app && super::owned_role(target, p, self.launcher) == Some(SurfaceRole::Main)
        });
        if let (Some(p), Some(label)) = (&m.owner, label) {
            if p.scope.rsplit('/').next().and_then(|u| super::launch_unit_id(u, self.launcher)) != Some(label) {
                return Poll::Stop;
            }
        }
        if !ready {
            if m.remaining == 0 { return Poll::Stop; }
            self.late_native.map = Some(m);
            return Poll::Wait;
        }
        if self.mapped.get(&m.view.id).is_some_and(|w| w.view != m.view
            || Some(&w.process) != m.owner.as_ref() || w.applied.is_some() || w.ever_fullscreen)
        { return Poll::Stop; }
        // This is the original real new event, only completed by a measured
        // tree. Unlike reconnect discovery it cannot create an unrelated map.
        let why = self.event_inner(&serde_json::json!({"change":"new","container":target}), now, true);
        let expected = Reason::PromoteGameFullscreen { game: m.view };
        if why != Some(expected) || self.still_owned(m.view).map(|w| &w.process) != m.owner.as_ref() {
            return Poll::Stop;
        }
        self.late_native.map = Some(m);
        Poll::Ready(expected)
    }

    pub(in super::super) fn late_presentation(
        &self, tree: &Value, reason: Reason, now: Instant,
    ) -> Option<super::split::Presentation> {
        let m = self.late_native.map.as_ref()?;
        if now >= m.expires || reason != (Reason::PromoteGameFullscreen { game: m.view }) { return None; }
        let (_, target) = self.late_scene(tree, m, false)?;
        let owner = self.late_owner(m)??;
        let app = owner.scope.rsplit('/').next().and_then(|u| super::launch_unit_id(u, self.launcher))?;
        if super::steam_app_id(target) != Some(app) || m.label != Some(app) { return None; }
        let plan = self.presentation(tree, reason)?;
        (plan.home == Some(m.home) && plan.lower_siblings.is_empty()).then_some(plan)
    }
}
