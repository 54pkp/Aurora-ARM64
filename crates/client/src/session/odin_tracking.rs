//! Proof of a local launch is independent of the launcher's process group.
//! Unknown is intentionally different from an observed empty cgroup or tree.
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, time::{Duration, Instant}};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scope {
    Active,
    Empty,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Windows {
    Game,
    Other,
    Empty,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Leader {
    Live,
    Exited(Option<i32>),
    Unknown,
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExitEvidence {
    UserStopped,
    NoVerifiedWindow,
    Code(i32),
    Signal(i32),
    Unknown,
}

impl ExitEvidence {
    pub(super) fn observed(leader: Leader, signal: Option<i32>, cancelled: bool, window_verified: bool) -> Self {
        if cancelled {
            return Self::UserStopped;
        }
        match leader {
            Leader::Exited(Some(0)) if !window_verified => Self::NoVerifiedWindow,
            Leader::Exited(Some(code)) => Self::Code(code),
            Leader::Exited(None) => signal.map_or(Self::Unknown, Self::Signal),
            // A busy/failed poll is never evidence of a signal or a normal exit.
            Leader::Live | Leader::Unknown => Self::Unknown,
        }
    }
}

#[test]
fn w15_exit_evidence_separates_signal_stop_no_window_and_unknown() {
    for (leader, signal, cancelled, started, expected) in [
        (Leader::Exited(None), Some(15), false, false, ExitEvidence::Signal(15)),
        (Leader::Exited(None), None, false, false, ExitEvidence::Unknown),
        (Leader::Unknown, Some(15), false, false, ExitEvidence::Unknown),
        (Leader::Exited(Some(0)), None, false, false, ExitEvidence::NoVerifiedWindow),
        (Leader::Exited(Some(0)), None, false, true, ExitEvidence::Code(0)),
        (Leader::Exited(Some(137)), None, false, false, ExitEvidence::Code(137)),
        (Leader::Exited(Some(255)), Some(15), true, false, ExitEvidence::UserStopped),
    ] {
        assert_eq!(ExitEvidence::observed(leader, signal, cancelled, started), expected);
    }
}

/// Minimum observed active runtime before a clean exit (`code == Some(0)`)
/// without a verified game window is treated as a quiet exit rather than a
/// launch failure. An unobserved exit tail cannot satisfy this minimum;
/// immediate wrapper exits and any non-zero/signal exit still surface an error.
pub(super) const CLEAN_EXIT_MIN_RUNTIME: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Change {
    Started,
    Failed(Option<i32>),
    CleanExit,
    Stopped,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ActiveWitness {
    LiveLeader,
    DetachedScope,
}

#[derive(Default)]
pub(super) struct State {
    started: bool,
    done: bool,
    quiet: Option<Duration>,
    last_active: Option<(Duration, ActiveWitness)>,
    sampled_runtime: Duration,
}

impl State {
    pub(super) fn started(&self) -> bool {
        self.started
    }

    // An offered edge is not committed until the session takes the ticket.
    pub(super) fn retry_start(&mut self) {
        self.started = false;
    }

    fn active_runtime(&self) -> Duration {
        self.sampled_runtime
    }

    fn sample_runtime(&mut self, elapsed: Duration, leader: Leader, scope: Scope, cancelled: bool) {
        // Credit only adjacent positive observations with the same witness.
        // The first read of an exited leader is not an exit timestamp, even if
        // a detached member is now alive. Start a separate scope span there.
        // Unknown/empty evidence and cancellation break the previous span.
        let witness = match (cancelled, leader, scope) {
            (false, Leader::Live, _) => Some(ActiveWitness::LiveLeader),
            (false, Leader::Exited(_), Scope::Active) => Some(ActiveWitness::DetachedScope),
            _ => None,
        };
        if let Some(witness) = witness
            && let Some((previous, prior_witness)) = self.last_active
            && prior_witness == witness
        {
            self.sampled_runtime = self.sampled_runtime.saturating_add(elapsed.saturating_sub(previous));
        }
        self.last_active = witness.map(|witness| (elapsed, witness));
    }

    pub(super) fn observe(&mut self, elapsed: Duration, leader: Leader, scope: Scope, windows: Windows, cancelled: bool) -> Option<Change> {
        self.observe_scoped(elapsed, leader, scope, windows, cancelled, false)
    }

    // A cancellation is not a start. Only the private waiter's fresh direct
    // window + pinned stop scope can propose taking a cancelled launch back.
    pub(super) fn observe_scoped(&mut self, elapsed: Duration, leader: Leader, scope: Scope, windows: Windows,
        cancelled: bool, owned_peer: bool) -> Option<Change> {
        if self.done {
            return None;
        }
        self.sample_runtime(elapsed, leader, scope, cancelled);
        if !self.started && (!cancelled || owned_peer) && leader != Leader::Unknown && scope == Scope::Active && windows == Windows::Game {
            self.started = true;
            self.quiet = None;
            return Some(Change::Started);
        }
        let Leader::Exited(code) = leader else {
            self.quiet = None;
            return None;
        };
        if scope != Scope::Empty || windows != Windows::Empty {
            self.quiet = None;
            return None;
        }
        // A quiet interval absorbs asynchronous hand-offs. Time alone
        // can never prove a game started, or override uncertain ownership.
        let grace = if cancelled {
            Duration::ZERO
        } else if self.started {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(2)
        };
        if elapsed.saturating_sub(*self.quiet.get_or_insert(elapsed)) < grace {
            return None;
        }
        self.done = true;
        Some(if self.started {
            Change::Stopped
        } else if !cancelled && code == Some(0) && self.active_runtime() >= CLEAN_EXIT_MIN_RUNTIME {
            Change::CleanExit
        } else {
            Change::Failed(code)
        })
    }
}

pub(super) fn populated(text: &str) -> Scope {
    let mut rows = text.lines().filter(|s| s.split_ascii_whitespace().next() == Some("populated"));
    match (rows.next(), rows.next()) {
        (Some("populated 1"), None) => Scope::Active,
        (Some("populated 0"), None) => Scope::Empty,
        _ => Scope::Unknown,
    }
}

pub(super) fn owned_path<'a>(raw: &'a str, unit: &str) -> Option<&'a str> {
    // Same identity as launch::odin_scoped_command and the Sway focus guard.
    let mut rows = raw.lines().filter_map(|line| line.strip_prefix("0::/"));
    let path = rows.next()?;
    let (parent, leaf) = path.rsplit_once('/')?;
    (rows.next().is_none()
        && leaf == unit
        && path.len() <= 4096
        && parent.split('/').all(|s| !matches!(s, "" | "." | "..") && !s.ends_with(".scope")))
    .then_some(path)
}

type Key = (u64, u32);

#[derive(Clone, Copy, Eq, PartialEq)]
enum ProtonMatch {
    ExactApp,
    GenericProton,
}

fn box_size(rect: &Value) -> Option<(u64, u64)> {
    Some((rect["width"].as_u64()?, rect["height"].as_u64()?))
}

/// D04: suppress 1x1 (or degenerate <=1px) placeholder surfaces from counting
/// as verified game windows, even if Sway marked them fullscreen.
fn is_placeholder_surface(node: &Value) -> bool {
    if let Some((w, h)) = box_size(&node["rect"])
        && (w <= 1 || h <= 1)
    {
        return true;
    }
    if let Some((w, h)) = box_size(&node["geometry"])
        && (w > 0 || h > 0)
        && (w <= 1 || h <= 1)
    {
        return true;
    }
    false
}

fn has_surface_at_least(node: &Value, min_width: u64, min_height: u64) -> bool {
    for field in ["rect", "geometry"] {
        if let Some((w, h)) = box_size(&node[field])
            && w >= min_width
            && h >= min_height
        {
            return true;
        }
    }
    false
}

fn is_normal_xwayland(node: &Value) -> bool {
    let p = &node["window_properties"];
    p.is_object()
        && p["transient_for"].is_null()
        && (p["window_role"].is_null() || p["window_role"] == "")
        && (p["window_type"].is_null() || p["window_type"] == "normal")
}

fn xwayland_proton_match(node: &Value, app_id: u32) -> Option<ProtonMatch> {
    if app_id == 0 {
        return None;
    }
    let p = &node["window_properties"];
    let expected = format!("steam_app_{app_id}");
    let mut generic = false;
    for field in ["class", "instance"] {
        if let Some(value) = p[field].as_str() {
            if value.eq_ignore_ascii_case(&expected) {
                return Some(ProtonMatch::ExactApp);
            }
            if value.eq_ignore_ascii_case("steam_proton") {
                generic = true;
            }
        }
    }
    generic.then_some(ProtonMatch::GenericProton)
}

// A native toplevel may briefly float or be invisible during a layout change.
// Floating alone is not proof. Reject explicit secondary roles and never use titles.
fn native_toplevel(node: &Value) -> bool {
    if !matches!(node["type"].as_str(), Some("con" | "floating_con"))
        || node["dialog"] == true || node["popup"] == true || node["sticky"] == true
        || matches!(node["scratchpad_state"].as_str(), Some("fresh" | "changed"))
        || !node["transient_for"].is_null() || !node["window_properties"]["transient_for"].is_null()
    {
        return false;
    }
    // Apply the explicit secondary-role exclusions to direct scope members
    // as well as the fullscreen bridge. Missing metadata is still allowed;
    // titles and app labels never imply a splash or a prompt.
    const SECONDARY_ROLES: [&str; 12] = [
        "dialog", "splash", "popup", "pop-up", "utility", "notification",
        "popup_menu", "menu", "tooltip", "xdg_popup", "sticky", "prompt",
    ];
    [node, &node["window_properties"]].into_iter().all(|props| {
        props["override_redirect"] != true
            && props["override_redirect"].as_u64() != Some(1)
            && ["window_role", "window_type", "shell_role", "xdg_role"].into_iter().all(|field| {
                !props[field].as_str().is_some_and(|role| {
                    SECONDARY_ROLES.iter().any(|secondary| role.trim().eq_ignore_ascii_case(secondary))
                })
            })
    })
}

const NATIVE_HINT_TTL: Duration = Duration::from_millis(350);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_fullscreen_hint(node: &Value) -> Option<(u64, u32)> {
    if node["shell"] != "xdg_shell" || !native_toplevel(node)
        || node["visible"] == false || is_placeholder_surface(node)
        || !matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2))
    {
        return None;
    }
    Some((node["id"].as_u64().filter(|id| *id > 0)?,
        u32::try_from(node["pid"].as_u64()?).ok().filter(|pid| *pid > 1)?))
}

/// This buffer never proves a launch, it only bridges a transient fs 1 -> 0.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(super) struct FullscreenHints(std::collections::VecDeque<(Key, Instant)>);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl FullscreenHints {
    pub(super) fn record(&mut self, change: &str, node: &Value, now: Instant) {
        let Some(id) = node["id"].as_u64().filter(|id| *id != 0) else { return };
        if matches!(change, "close" | "new") {
            self.0.retain(|((old, _), _)| *old != id);
        }
        if matches!(change, "new" | "fullscreen_mode") && let Some(key) = native_fullscreen_hint(node) {
            self.0.retain(|((old, _), _)| *old != id);
            if self.0.len() == 16 { self.0.pop_front(); }
            self.0.push_back((key, now));
        }
    }

    pub(super) fn recent(&mut self, now: Instant) -> Vec<Key> {
        // GET_TREE may first see the predecessor or a 1x1 placeholder. An
        // unsuccessful read does not consume a hint or extend its lifetime.
        self.0.retain(|(_, at)| now.saturating_duration_since(*at) <= NATIVE_HINT_TTL);
        self.0.iter().map(|&(key, _)| key).collect()
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn eligible_window_comm(comm: &str) -> bool {
    let name = comm.trim_end();
    !name.is_empty() && !["conhost", "conhost.exe", "wineconsole", "wineconsole.exe",
        "wineboot", "wineboot.exe", "systemd-run"].iter().any(|known| name.eq_ignore_ascii_case(known))
}

#[derive(Default)]
pub(super) struct Views {
    known: BTreeSet<Key>,
    // Current snapshot only; never inferred from a class, a missing peer PID
    // or an old fullscreen hint. Used only for cancelled-launch recovery.
    pub(super) direct_games: BTreeSet<u32>,
    // A PID can own several views. Never choose one by ordering the set.
    direct_views: BTreeSet<Key>,
    // Only visible, verified native primary windows from the last good tree.
    // A hidden sample can consume the hint once but cannot perpetuate it.
    visible_native: BTreeMap<Key, Instant>,
}

impl Views {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn unique_direct_view(&self) -> Option<(u64, u32)> {
        if self.direct_views.len() != 1 { return None; }
        self.direct_views.first().copied()
    }

    pub(super) fn known(&self) -> bool {
        !self.known.is_empty()
    }

    #[cfg(test)]
    pub(super) fn inspect(&mut self, tree: &Value, members: &BTreeSet<u32>, is_main: impl Fn(u32) -> bool) -> Windows {
        self.inspect_for_app(0, tree, members, is_main)
    }

    #[cfg(test)]
    pub(super) fn inspect_for_app(&mut self, app_id: u32, tree: &Value, members: &BTreeSet<u32>, is_main: impl Fn(u32) -> bool) -> Windows {
        self.inspect_snapshot(app_id, tree, members, &[], is_main)
    }

    /// Confirm a game client belonging to this launch scope.
    /// A console helper, transient dialog, or D04 1x1 placeholder can keep the
    /// view alive but does not start accounting. Never inspect window titles.
    pub(super) fn inspect_snapshot(
        &mut self,
        app_id: u32,
        tree: &Value,
        members: &BTreeSet<u32>,
        flashes: &[(u64, u32)],
        is_main: impl Fn(u32) -> bool,
    ) -> Windows {
        self.direct_games.clear();
        self.direct_views.clear();
        if tree["type"] != "root" || !tree["nodes"].is_array() {
            return Windows::Unknown;
        }
        let mut stack = vec![(tree, false)];
        let mut seen = BTreeSet::new();
        let mut visible_native = BTreeMap::new();
        let now = Instant::now();
        let mut game = false;
        let mut scope_has_main: Option<bool> = None;
        while let Some((node, floating)) = stack.pop() {
            if !node["type"].is_string() {
                return Windows::Unknown;
            }
            for key in ["nodes", "floating_nodes"] {
                if let Some(list) = node.get(key) {
                    let Some(list) = list.as_array() else { return Windows::Unknown };
                    stack.extend(list.iter().map(|child| (child, floating || key == "floating_nodes")));
                }
            }
            let Some(id) = node["id"].as_u64().filter(|v| *v > 0) else {
                continue;
            };
            let pid = node["pid"].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 1);
            let fullscreen = !floating && node["type"] == "con" && matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2));
            let visible = node["visible"] != false;
            let placeholder = is_placeholder_surface(node);

            if let Some(pid) = pid
                && members.contains(&pid)
            {
                seen.insert((id, pid));
                if !placeholder && is_main(pid) {
                    game |= match node["shell"].as_str() {
                        Some("xdg_shell") if native_toplevel(node) => {
                            let key = (id, pid);
                            let prior = self.visible_native.get(&key).copied()
                                .filter(|&last| now.saturating_duration_since(last) <= NATIVE_HINT_TTL);
                            let recent = flashes.contains(&key) || prior.is_some();
                            let tiled = !floating && node["type"] == "con";
                            let named = node["app_id"].as_str().is_some_and(|s| !s.trim().is_empty());
                            let sized = has_surface_at_least(node, 320, 200);
                            if visible && (fullscreen || ((tiled || named) && sized)) {
                                self.direct_games.insert(pid);
                                self.direct_views.insert(key);
                                visible_native.insert(key, now);
                                true
                            } else {
                                // Never extend an old fullscreen edge just because
                                // this remapped view still has the same dimensions.
                                recent && sized
                            }
                        }
                        Some("xwayland") if visible && is_normal_xwayland(node) => {
                            let main = fullscreen || (matches!(node["type"].as_str(), Some("con" | "floating_con"))
                                && has_surface_at_least(node, 320, 200));
                            if main {
                                self.direct_games.insert(pid);
                                self.direct_views.insert((id, pid));
                            }
                            main
                        }
                        _ => false,
                    };
                }
                continue;
            }

            // Sway may lose the peer PID before unmapping its surface.
            match pid {
                None => seen.extend(self.known.iter().copied().filter(|&(con, _)| con == id)),
                Some(pid) if self.known.contains(&(id, pid)) => {
                    seen.insert((id, pid));
                }
                Some(_) => {}
            }

            // Under Proton/Wine + SteamLinuxRuntime (srt-bwrap), XWayland
            // _NET_WM_PID can be absent or container-namespaced while the host
            // cgroup still holds the live game process(es). Match Proton's
            // WM_CLASS only when our scope actively contains a main process.
            if !members.is_empty()
                && node["shell"] == "xwayland"
                && is_normal_xwayland(node)
                && let Some(matched) = xwayland_proton_match(node, app_id)
                && *scope_has_main.get_or_insert_with(|| members.iter().any(|&p| is_main(p)))
            {
                seen.insert((id, pid.unwrap_or(0)));
                let size_ok = match matched {
                    ProtonMatch::ExactApp => has_surface_at_least(node, 320, 200),
                    ProtonMatch::GenericProton => {
                        (pid.is_none() && has_surface_at_least(node, 320, 200))
                            || has_surface_at_least(node, 800, 600)
                    }
                };
                if !placeholder
                    && visible
                    && (fullscreen
                        || (matches!(node["type"].as_str(), Some("con" | "floating_con")) && size_ok))
                {
                    game = true;
                }
            }
        }
        self.known = seen;
        self.visible_native = visible_native;
        if game {
            Windows::Game
        } else if self.known() {
            Windows::Other
        } else {
            Windows::Empty
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{collections::BTreeSet, time::Duration};

    #[test]
    fn exit_127_without_a_game_surface_only_reports_failure() {
        let mut state = State::default();
        let read = |state: &mut State, ms| {
            state.observe(
                Duration::from_millis(ms),
                Leader::Exited(Some(127)),
                Scope::Empty,
                Windows::Empty,
                false,
            )
        };
        assert_eq!(read(&mut state, 0), None);
        assert_eq!(read(&mut state, 1999), None);
        assert_eq!(read(&mut state, 2000), Some(Change::Failed(Some(127))));
        assert_eq!(read(&mut state, 5000), None);
        assert!(!state.started());
    }

    #[test]
    fn evidence_never_comes_from_elapsed_time_or_a_launcher_status_alone() {
        for leader in [
            Leader::Live,
            Leader::Unknown,
            Leader::Exited(None),
            Leader::Exited(Some(0)),
            Leader::Exited(Some(127)),
        ] {
            for scope in [Scope::Unknown, Scope::Active, Scope::Empty] {
                for windows in [Windows::Empty, Windows::Unknown, Windows::Other, Windows::Game] {
                    let mut state = State::default();
                    let change = state.observe(Duration::from_secs(9999), leader, scope, windows, false);
                    assert_eq!(
                        change == Some(Change::Started),
                        leader != Leader::Unknown && scope == Scope::Active && windows == Windows::Game
                    );
                }
            }
        }
    }
    #[test]
    fn only_one_trusted_start_and_one_close_even_with_changing_group_and_duplicate_events() {
        let mut s = State::default();
        let leader = Leader::Exited(Some(1));
        assert_eq!(
            s.observe(Duration::ZERO, leader, Scope::Active, Windows::Game, false),
            Some(Change::Started)
        );
        assert!(s.started());
        for tick in 1..100 {
            assert_eq!(
                s.observe(Duration::from_secs(tick), leader, Scope::Active, Windows::Game, false),
                None
            );
        }
        assert_eq!(
            s.observe(Duration::from_secs(101), leader, Scope::Empty, Windows::Empty, false),
            None
        );
        assert_eq!(
            s.observe(Duration::from_secs(102), leader, Scope::Empty, Windows::Empty, false),
            Some(Change::Stopped)
        );
        assert_eq!(
            s.observe(Duration::from_secs(150), leader, Scope::Active, Windows::Game, false),
            None
        );
    }
    #[test]
    fn a_successful_wrapper_without_a_verified_surface_is_still_a_failed_launch() {
        let mut s = State::default();
        let leader = Leader::Exited(Some(0));
        assert_eq!(s.observe(Duration::ZERO, leader, Scope::Active, Windows::Other, false), None);
        assert_eq!(s.observe(Duration::from_secs(2), leader, Scope::Empty, Windows::Empty, false), None);
        assert_eq!(
            s.observe(Duration::from_secs(10), leader, Scope::Unknown, Windows::Unknown, false),
            None
        );
        assert_eq!(
            s.observe(Duration::from_secs(12), leader, Scope::Empty, Windows::Empty, false),
            None
        );
        assert_eq!(
            s.observe(Duration::from_secs(14), leader, Scope::Empty, Windows::Empty, false),
            Some(Change::Failed(Some(0)))
        );
        assert!(!s.started());
    }

    #[test]
    fn cancellation_cannot_forge_either_edge() {
        let mut s = State::default();
        let leader = Leader::Exited(None);
        assert_eq!(s.observe(Duration::ZERO, leader, Scope::Active, Windows::Game, true), None);
        assert_eq!(
            s.observe(Duration::from_secs(100), leader, Scope::Unknown, Windows::Empty, true),
            None
        );
        assert_eq!(
            s.observe(Duration::from_secs(200), Leader::Unknown, Scope::Empty, Windows::Empty, true),
            None
        );
        assert_eq!(
            s.observe(Duration::from_secs(300), leader, Scope::Empty, Windows::Empty, true),
            Some(Change::Failed(None))
        );
    }
    #[test]
    fn cancelled_launch_needs_new_owned_game_evidence_and_cannot_revive_a_terminal_ticket() {
        let mut s = State::default();
        let t = Duration::ZERO;
        assert_eq!(s.observe(t, Leader::Live, Scope::Active, Windows::Game, false), Some(Change::Started));
        s.retry_start(); // its pre-cancel offer lost the dequeue race
        for (scope, windows, peer) in [(Scope::Active, Windows::Game, false),
            (Scope::Unknown, Windows::Game, true), (Scope::Active, Windows::Other, true)] {
            assert_eq!(s.observe_scoped(t, Leader::Live, scope, windows, true, peer), None);
        }
        assert_eq!(s.observe_scoped(t, Leader::Exited(Some(0)), Scope::Active, Windows::Game, true, true), Some(Change::Started));
        assert_eq!(s.observe_scoped(t, Leader::Live, Scope::Active, Windows::Game, true, true), None);
        assert_eq!(s.observe(t, Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, true), Some(Change::Stopped));
        assert_eq!(s.observe_scoped(t, Leader::Live, Scope::Active, Windows::Game, true, true), None);

        let mut ended = State::default();
        assert_eq!(ended.observe(t, Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, true), Some(Change::Failed(Some(0))));
        assert_eq!(ended.observe_scoped(t, Leader::Live, Scope::Active, Windows::Game, true, true), None);
    }

    #[test]
    fn class_fallback_cannot_supply_a_direct_recovery_peer() {
        let mut views = Views::default();
        let members = BTreeSet::from([77]);
        let mut node = json!({"type":"con","id":8,"shell":"xwayland","pid":80,"visible":true,
            "window_properties":{"class":"steam_proton"},"rect":{"width":1920,"height":1080}});
        let tree = |node: &Value| json!({"type":"root","nodes":[node]});
        assert_eq!(views.inspect_for_app(42, &tree(&node), &members, |_| true), Windows::Game);
        assert!(views.direct_games.is_empty());
        node["pid"] = json!(77);
        assert_eq!(views.inspect_for_app(42, &tree(&node), &members, |_| true), Windows::Game);
        assert_eq!(views.direct_games, members);
        node["visible"] = json!(false);
        views.inspect_for_app(42, &tree(&node), &members, |_| true);
        assert!(views.direct_games.is_empty());
    }

    #[test]
    fn cgroup_v2_population_and_exact_launch_identity_are_required() {
        assert_eq!(populated("populated 1\nfrozen 0\n"), Scope::Active);
        assert_eq!(populated("frozen 1\npopulated 0\n"), Scope::Empty);
        for malformed in ["", "populated 7", "unpopulated 0", "populated 0\npopulated 1", "populated 0 errors"] {
            assert_eq!(populated(malformed), Scope::Unknown);
        }
        let unit = "app-aurora-game42-65.scope";
        assert_eq!(
            owned_path("0::/app.slice/app-aurora-game42-65.scope\n", unit),
            Some("app.slice/app-aurora-game42-65.scope")
        );
        for bad in [
            "",
            "0::/app.slice/app-aurora-game43-65.scope",
            "0::/app.slice/app-aurora-game42-651.scope",
            "0::/app.slice/app-aurora-game42-65.scope/child",
            "0::/a.scope/app-aurora-game42-65.scope",
            "0::/../app-aurora-game42-65.scope",
            "0:://app-aurora-game42-65.scope",
            "0::/app.slice/app-aurora-game42-65.scope\n0::/other",
        ] {
            assert_eq!(owned_path(bad, unit), None);
        }
    }
    #[test]
    fn hdr_never_grants_a_hint_or_one_of_two_views_for_the_same_pid() {
        let mut views = Views::default();
        let mut leaf = serde_json::json!({"type":"con","id":8,"pid":55,"shell":"xdg_shell",
            "visible":true,"fullscreen_mode":1,"rect":{"width":1920,"height":1080}});
        let members = BTreeSet::from([55]);
        let tree = |nodes| serde_json::json!({"type":"root","nodes":nodes});
        views.inspect(&tree(vec![leaf.clone()]), &members, |_| true);
        assert_eq!(views.unique_direct_view(), Some((8,55)));
        let first = leaf.clone();
        leaf["id"] = 9.into();
        views.inspect(&tree(vec![first, leaf.clone()]), &members, |_| true);
        assert_eq!(views.unique_direct_view(), None);
        leaf["visible"] = false.into();
        views.inspect(&tree(vec![leaf]), &members, |_| true);
        assert_eq!(views.unique_direct_view(), None);
    }

    fn view(shell: &str) -> Value {
        json!({"type":"con","id":55,"shell":shell,"pid":242,"fullscreen_mode":1,"visible":true,
               "window_properties":{"transient_for":null,"window_type":"normal"}})
    }
    fn tree(node: Value) -> Value {
        json!({"type":"root","nodes":[node]})
    }
    #[test]
    fn native_and_xwayland_keep_the_last_owned_view_through_delayed_unmap() {
        for protocol in ["xdg_shell", "xwayland"] {
            let mut views = Views::default();
            let t = tree(view(protocol));
            let members = BTreeSet::from([242, 901]);
            assert_eq!(views.inspect(&t, &members, |pid| pid == 242), Windows::Game);
            assert_eq!(views.inspect(&t, &BTreeSet::new(), |_| panic!()), Windows::Other);
            let mut lost_pid = t.clone();
            lost_pid["nodes"][0]["pid"] = Value::Null;
            assert_eq!(views.inspect(&lost_pid, &BTreeSet::new(), |_| panic!()), Windows::Other);
            assert_eq!(views.inspect(&Value::Null, &BTreeSet::new(), |_| panic!()), Windows::Unknown);
            assert!(views.known());
            assert_eq!(
                views.inspect(&json!({"type":"root","nodes":[]}), &BTreeSet::new(), |_| panic!()),
                Windows::Empty
            );
        }
    }
    #[test]
    fn dialogs_foreign_windows_and_console_helpers_are_not_start_evidence() {
        let mut views = Views::default();
        let members = BTreeSet::from([242]);
        let mut node = view("xwayland");
        assert_eq!(views.inspect(&tree(node.clone()), &BTreeSet::new(), |_| panic!()), Windows::Empty);
        assert_eq!(views.inspect(&tree(node.clone()), &members, |_| false), Windows::Other);
        node["window_properties"]["transient_for"] = json!(10);
        assert_eq!(views.inspect(&tree(node.clone()), &members, |_| true), Windows::Other);
        let floating = json!({"type":"root","nodes":[],"floating_nodes":[view("xdg_shell")]});
        assert_eq!(views.inspect(&floating, &members, |_| true), Windows::Other);
        for (key, value) in [
            ("visible", json!(false)),
            ("fullscreen_mode", json!(0)),
            ("shell", json!("unknown")),
        ] {
            let mut node = view("xdg_shell");
            node[key] = value;
            assert_eq!(views.inspect(&tree(node), &members, |_| true), Windows::Other);
        }
    }

    #[test]
    fn proton_xwayland_game_windows_verify_regardless_of_title_floating_or_namespaced_pid() {
        const TUNIC_APP_ID: u32 = 553420;
        let members = BTreeSet::from([18423, 18450]);

        // 1. Live TUNIC catch: host PID in scope, mismatched window title
        //    "Secret Legend", floating_con at 1920x1080 with fullscreen_mode 0
        //    and omitted transient_for / empty window_role.
        let mut views = Views::default();
        let floating_tunic = json!({
            "type": "root",
            "nodes": [],
            "floating_nodes": [{
                "type": "floating_con",
                "id": 91,
                "name": "Secret Legend",
                "shell": "xwayland",
                "pid": 18450,
                "fullscreen_mode": 0,
                "visible": true,
                "rect": {"width": 1920, "height": 1080},
                "geometry": {"width": 1920, "height": 1080},
                "window_properties": {
                    "title": "Secret Legend",
                    "class": "steam_app_553420",
                    "instance": "steam_app_553420",
                    "window_role": "",
                    "window_type": "normal"
                }
            }]
        });
        assert_eq!(
            views.inspect_for_app(TUNIC_APP_ID, &floating_tunic, &members, |pid| pid == 18450),
            Windows::Game
        );

        // 2. Non-fullscreen tiled XWayland window after D04 deferral.
        let mut views = Views::default();
        let tiled_non_fs = tree(json!({
            "type": "con",
            "id": 92,
            "name": "Secret Legend",
            "shell": "xwayland",
            "pid": 18450,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 1920, "height": 1056},
            "geometry": {"width": 1920, "height": 1056},
            "window_properties": {
                "title": "Secret Legend",
                "class": "steam_proton",
                "instance": "steam_proton",
                "transient_for": null,
                "window_type": "normal"
            }
        }));
        assert_eq!(
            views.inspect_for_app(TUNIC_APP_ID, &tiled_non_fs, &members, |pid| pid == 18450),
            Windows::Game
        );

        // 3. Container-namespaced _NET_WM_PID (e.g. srt-bwrap PID 42 != host
        //    cgroup PID 18450) matched via exact steam_app_<app_id>, plus
        //    delayed unmap retention once cgroup empties.
        let mut views = Views::default();
        let namespaced = tree(json!({
            "type": "con",
            "id": 93,
            "name": "Secret Legend",
            "shell": "xwayland",
            "pid": 42,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080},
            "window_properties": {
                "title": "Secret Legend",
                "class": "steam_app_553420",
                "instance": "steam_app_553420",
                "transient_for": null,
                "window_type": "normal"
            }
        }));
        assert_eq!(
            views.inspect_for_app(TUNIC_APP_ID, &namespaced, &members, |pid| pid == 18450),
            Windows::Game
        );
        // Wrong app_id does not match container-namespaced window.
        let mut other_views = Views::default();
        assert_eq!(
            other_views.inspect_for_app(999999, &namespaced, &members, |pid| pid == 18450),
            Windows::Empty
        );
        // Scope containing only console helpers never confirms via WM_CLASS.
        let mut helper_only = Views::default();
        assert_eq!(
            helper_only.inspect_for_app(TUNIC_APP_ID, &namespaced, &members, |_| false),
            Windows::Empty
        );
        // Retained during delayed unmap, then empty once unmapped.
        assert_eq!(
            views.inspect_for_app(TUNIC_APP_ID, &namespaced, &BTreeSet::new(), |_| panic!()),
            Windows::Other
        );
        assert_eq!(
            views.inspect_for_app(TUNIC_APP_ID, &json!({"type":"root","nodes":[]}), &BTreeSet::new(), |_| panic!()),
            Windows::Empty
        );

        // 4. Host-owned console helper with steam_app_<app_id> is still rejected
        //    (never falls through to WM_CLASS when PID is in members).
        let mut console_views = Views::default();
        let mut console_node = tiled_non_fs.clone();
        console_node["nodes"][0]["window_properties"]["class"] = json!("steam_app_553420");
        assert_eq!(
            console_views.inspect_for_app(TUNIC_APP_ID, &console_node, &members, |_| false),
            Windows::Other
        );

        // 5. Dialogs remain rejected even with steam_app_<app_id> and large size.
        let mut dialog_views = Views::default();
        let mut dialog = namespaced.clone();
        dialog["nodes"][0]["window_properties"]["window_type"] = json!("dialog");
        assert_eq!(
            dialog_views.inspect_for_app(TUNIC_APP_ID, &dialog, &members, |pid| pid == 18450),
            Windows::Empty
        );
    }

    #[test]
    fn d04_one_by_one_placeholder_is_suppressed_until_real_game_surface_maps() {
        const APP_ID: u32 = 553420;
        let members = BTreeSet::from([5001]);
        let mut views = Views::default();

        // 1x1 geometry placeholder is suppressed even if Sway marked it fullscreen.
        let placeholder_geom = tree(json!({
            "type": "con",
            "id": 101,
            "shell": "xwayland",
            "pid": 5001,
            "fullscreen_mode": 1,
            "visible": true,
            "rect": {"width": 1920, "height": 1080},
            "geometry": {"width": 1, "height": 1},
            "window_properties": {
                "class": "steam_app_553420",
                "transient_for": null,
                "window_type": "normal"
            }
        }));
        assert_eq!(
            views.inspect_for_app(APP_ID, &placeholder_geom, &members, |_| true),
            Windows::Other
        );

        // 1x1 rect placeholder is also suppressed.
        let placeholder_rect = tree(json!({
            "type": "con",
            "id": 101,
            "shell": "xwayland",
            "pid": 5001,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 1, "height": 1},
            "window_properties": {
                "class": "steam_app_553420",
                "transient_for": null,
                "window_type": "normal"
            }
        }));
        assert_eq!(
            views.inspect_for_app(APP_ID, &placeholder_rect, &members, |_| true),
            Windows::Other
        );

        // Once the window resizes to the real 1920x1080 surface, it verifies.
        let real_game = tree(json!({
            "type": "con",
            "id": 101,
            "shell": "xwayland",
            "pid": 5001,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080},
            "window_properties": {
                "class": "steam_app_553420",
                "transient_for": null,
                "window_type": "normal"
            }
        }));
        assert_eq!(
            views.inspect_for_app(APP_ID, &real_game, &members, |_| true),
            Windows::Game
        );

        // Native Wayland (xdg_shell) nodes often report 0x0 geometry with a
        // real 1920x1080 rect and must NOT be treated as 1x1 placeholders.
        let mut wayland_views = Views::default();
        let wayland_game = tree(json!({
            "type": "con",
            "id": 102,
            "shell": "xdg_shell",
            "pid": 5001,
            "fullscreen_mode": 1,
            "visible": true,
            "rect": {"width": 1920, "height": 1080},
            "geometry": {"width": 0, "height": 0}
        }));
        assert_eq!(
            wayland_views.inspect_for_app(APP_ID, &wayland_game, &members, |_| true),
            Windows::Game
        );
    }

    #[test]
    fn native_wayland_game_is_verified_even_when_transiently_non_fullscreen() {
        const VVVVVV_APP_ID: u32 = 70300;
        let members = BTreeSet::from([8123]);

        // Native Wayland game (e.g. VVVVVV) that briefly dropped fullscreen_mode
        // 1 -> 0 into a 960x1080 tiled split must still verify as Windows::Game
        // so --odin-menu-guard attaches reliably.
        let mut views = Views::default();
        let tiled_wayland = tree(json!({
            "type": "con",
            "id": 201,
            "shell": "xdg_shell",
            "app_id": "VVVVVV",
            "pid": 8123,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 960, "height": 1080},
            "geometry": {"width": 0, "height": 0}
        }));
        assert_eq!(
            views.inspect_for_app(VVVVVV_APP_ID, &tiled_wayland, &members, |pid| pid == 8123),
            Windows::Game
        );

        // Floating native Wayland dialogs remain rejected even if large.
        let mut floating_views = Views::default();
        let floating_dialog = json!({
            "type": "root",
            "nodes": [],
            "floating_nodes": [{
                "type": "floating_con",
                "id": 202,
                "shell": "xdg_shell",
                "pid": 8123,
                "fullscreen_mode": 0,
                "visible": true,
                "rect": {"width": 800, "height": 600}
            }]
        });
        assert_eq!(
            floating_views.inspect_for_app(VVVVVV_APP_ID, &floating_dialog, &members, |_| true),
            Windows::Other
        );

        // Small non-fullscreen native splash/helper (< 320x200) remains rejected.
        let mut small_views = Views::default();
        let small_wayland = tree(json!({
            "type": "con",
            "id": 203,
            "shell": "xdg_shell",
            "pid": 8123,
            "fullscreen_mode": 0,
            "visible": true,
            "rect": {"width": 200, "height": 150}
        }));
        assert_eq!(
            small_views.inspect_for_app(VVVVVV_APP_ID, &small_wayland, &members, |_| true),
            Windows::Other
        );
    }

    #[test]
    fn native_explicit_auxiliaries_never_seed_or_consume_game_evidence() {
        let now = Instant::now();
        let members = BTreeSet::from([242]);
        for fields in [
            json!({"window_role":"sPlAsH"}),
            json!({"window_properties":{"window_type":"UTILITY"}}),
            json!({"shell_role":"notification"}),
            json!({"sticky":true}),
            json!({"xdg_role":"prompt"}),
            json!({"window_type":"pop-up"}),
            json!({"transient_for":15}),
            json!({"scratchpad_state":"fresh"}),
            json!({"window_properties":{"override_redirect":1}}),
        ] {
            let mut node = view("xdg_shell");
            node["rect"] = json!({"width":960,"height":540});
            node["app_id"] = json!("steam_app_42");
            for (field, value) in fields.as_object().unwrap() {
                node[field.as_str()] = value.clone();
            }
            let mut hints = FullscreenHints::default();
            hints.record("new", &node, now);
            hints.record("fullscreen_mode", &node, now);
            assert!(hints.recent(now).is_empty(), "{fields}");

            let mut views = Views::default();
            let mut state = State::default();
            for (ms, visible) in [(0, true), (100, false)] {
                node["visible"] = json!(visible);
                if !visible {
                    node["fullscreen_mode"] = json!(0);
                }
                // Even a stale externally supplied hint for the same key
                // cannot authorize a currently explicit auxiliary.
                let windows = views.inspect_snapshot(42, &tree(node.clone()), &members, &[(55,242)], |pid| pid == 242);
                assert_eq!(windows, Windows::Other, "{fields}, visible={visible}");
                assert!(views.known());
                assert!(views.direct_games.is_empty());
                assert_eq!(views.unique_direct_view(), None);
                assert_eq!(state.observe(Duration::from_millis(ms), Leader::Live, Scope::Active, windows, false), None);
            }
            let windows = views.inspect(&json!({"type":"root","nodes":[]}), &BTreeSet::new(), |_| false);
            assert_eq!(windows, Windows::Empty);
            assert_eq!(state.observe(Duration::from_millis(200), Leader::Exited(Some(0)), Scope::Empty, windows, false), None);
            assert_eq!(state.observe(Duration::from_millis(2200), Leader::Exited(Some(0)), Scope::Empty, windows, false), Some(Change::Failed(Some(0))));
            assert!(!state.started());
        }
    }

    #[test]
    fn same_pid_native_splash_waits_for_main_and_cancel_requires_fresh_peer() {
        let members = BTreeSet::from([242]);
        let mut auxiliary = view("xdg_shell");
        auxiliary["window_type"] = json!("splash");
        auxiliary["rect"] = json!({"width":960,"height":540});
        let mut views = Views::default();
        let mut normal = State::default();
        let mut cancelled = State::default();
        let windows = views.inspect_for_app(42, &tree(auxiliary.clone()), &members, |pid| pid == 242);
        assert_eq!(windows, Windows::Other);
        assert_eq!(views.unique_direct_view(), None);
        assert_eq!(normal.observe(Duration::ZERO, Leader::Live, Scope::Active, windows, false), None);
        assert_eq!(cancelled.observe(Duration::ZERO, Leader::Live, Scope::Active, windows, false), None);
        assert_eq!(cancelled.observe_scoped(Duration::from_millis(100), Leader::Live, Scope::Active, windows, true, false), None);

        // The real non-fullscreen main window of the same process passes
        // ordinary tiled/size rules; its title is not role metadata.
        let mut main = view("xdg_shell");
        main["id"] = json!(56);
        main["name"] = json!("Splash Utility");
        main["fullscreen_mode"] = json!(0);
        main["rect"] = json!({"width":960,"height":540});
        main["sticky"] = json!(false);
        main["scratchpad_state"] = json!("none");
        let windows = views.inspect_for_app(42, &json!({"type":"root","nodes":[auxiliary,main]}), &members, |pid| pid == 242);
        assert_eq!(windows, Windows::Game);
        assert_eq!(views.direct_games, members);
        assert_eq!(views.unique_direct_view(), Some((56,242)));
        assert_eq!(normal.observe(Duration::from_millis(200), Leader::Live, Scope::Active, windows, false), Some(Change::Started));
        assert_eq!(normal.observe(Duration::from_millis(300), Leader::Live, Scope::Active, windows, false), None);
        assert_eq!(cancelled.observe_scoped(Duration::from_millis(200), Leader::Live, Scope::Active, windows, true, false), None);
        assert_eq!(cancelled.observe_scoped(Duration::from_millis(300), Leader::Live, Scope::Unknown, windows, true, true), None);
        assert_eq!(cancelled.observe_scoped(Duration::from_millis(400), Leader::Live, Scope::Active, windows, true, true), Some(Change::Started));
        assert_eq!(cancelled.observe(Duration::from_millis(500), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, true), Some(Change::Stopped));
        assert_eq!(cancelled.observe_scoped(Duration::from_millis(600), Leader::Live, Scope::Active, windows, true, true), None);
    }

    #[test]
    fn w35_native_flash_survives_early_reads_but_not_expiry_close_or_reuse() {
        let t0 = Instant::now();
        let mut hints = FullscreenHints::default();
        let mut node = view("xdg_shell");
        let key = (55, 242);
        hints.record("new", &node, t0);
        node["fullscreen_mode"] = json!(0);
        hints.record("fullscreen_mode", &node, t0 + Duration::from_millis(1));
        let members = BTreeSet::from([242]);
        let mut views = Views::default();
        node["type"] = json!("floating_con"); // unnamed, cannot start by size alone
        let tree = |n| json!({"type":"root","nodes":[],"floating_nodes":[n]});
        node["rect"] = json!({"width":1,"height":1});
        assert_eq!(views.inspect_snapshot(42, &tree(node.clone()), &members, &hints.recent(t0), |_| true), Windows::Other);
        node["rect"] = json!({"width":640,"height":480});
        let sample = hints.recent(t0 + Duration::from_millis(100));
        assert_eq!(sample, [key]);
        assert_eq!(views.inspect_snapshot(42, &tree(node.clone()), &members, &sample, |_| false), Windows::Other);
        assert_eq!(views.inspect_snapshot(42, &tree(node.clone()), &members, &sample, |_| true), Windows::Game);
        assert!(hints.recent(t0 + NATIVE_HINT_TTL + Duration::from_millis(1)).is_empty());
        assert_eq!(views.inspect_snapshot(42, &tree(node.clone()), &members, &[], |_| true), Windows::Other);
        node["fullscreen_mode"] = json!(1);
        hints.record("fullscreen_mode", &node, t0);
        hints.record("close", &json!({"id":55}), t0);
        assert!(hints.recent(t0).is_empty());
        hints.record("fullscreen_mode", &node, t0);
        hints.record("new", &json!({"id":55,"pid":243}), t0);
        assert!(hints.recent(t0).is_empty());
    }

    #[test]
    fn w35_console_helper_names_do_not_become_main_windows() {
        for name in ["conhost", "CONHOST.EXE\n", "WineConsole", "wineboot.exe", "systemd-run", ""] {
            assert!(!eligible_window_comm(name));
        }
        assert!(eligible_window_comm("my-conhost-game\n"));
    }

    #[test]
    fn clean_exit_after_real_runtime_never_reports_false_positive_failure() {
        // 1. Launcher stays live for 30s (e.g. Proton/reaper), then exits cleanly with 0.
        let mut s = State::default();
        assert_eq!(s.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Empty, false), None);
        assert_eq!(s.observe(Duration::from_secs(15), Leader::Live, Scope::Active, Windows::Other, false), None);
        assert_eq!(s.observe(Duration::from_secs(30), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false), None);
        assert_eq!(s.observe(Duration::from_secs(31), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false), None);
        assert_eq!(
            s.observe(Duration::from_secs(32), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false),
            Some(Change::CleanExit)
        );
        assert!(!s.started());
        assert_eq!(s.observe(Duration::from_secs(35), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false), None);

        assert_eq!(s.active_runtime(), Duration::from_secs(15));

        // 2. Detached Proton child: wrapper exits 0 at 1s, cgroup stays Active for 30s.
        let mut detached = State::default();
        assert_eq!(detached.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Empty, false), None);
        assert_eq!(detached.observe(Duration::from_secs(1), Leader::Exited(Some(0)), Scope::Active, Windows::Other, false), None);
        assert_eq!(detached.observe(Duration::from_secs(30), Leader::Exited(Some(0)), Scope::Active, Windows::Other, false), None);
        assert_eq!(detached.observe(Duration::from_secs(31), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false), None);
        assert_eq!(
            detached.observe(Duration::from_secs(33), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false),
            Some(Change::CleanExit)
        );
        assert_eq!(detached.active_runtime(), Duration::from_secs(29));
    }

    #[test]
    fn delayed_observed_exit_does_not_count_unseen_runtime_even_with_detached_member() {
        for has_detached_member in [false, true] {
            let mut state = State::default();
            let read = |state: &mut State, ms, leader, scope, windows| {
                state.observe(Duration::from_millis(ms), leader, scope, windows, false)
            };
            assert_eq!(read(&mut state, 0, Leader::Live, Scope::Active, Windows::Empty), None);
            assert_eq!(read(&mut state, 500, Leader::Live, Scope::Active, Windows::Other), None);
            let exit = Leader::Exited(Some(0));
            let (quiet_at, witnessed_ms) = if has_detached_member {
                assert_eq!(read(&mut state, 20000, exit, Scope::Active, Windows::Other), None);
                assert_eq!(read(&mut state, 20100, exit, Scope::Active, Windows::Other), None);
                (20200, 600)
            } else {
                (20000, 500)
            };
            assert_eq!(read(&mut state, quiet_at, exit, Scope::Empty, Windows::Empty), None);
            assert_eq!(state.active_runtime(), Duration::from_millis(witnessed_ms));
            assert_eq!(read(&mut state, quiet_at+1999, exit, Scope::Empty, Windows::Empty), None);
            assert_eq!(read(&mut state, quiet_at+2000, exit, Scope::Empty, Windows::Empty), Some(Change::Failed(Some(0))));
            assert!(!state.started());
        }
    }

    #[test]
    fn witness_handoff_and_unknown_read_break_active_spans() {
        let mut state = State::default();
        let exit = Leader::Exited(Some(0));
        for (ms, leader, scope, windows) in [
            (0, Leader::Live, Scope::Unknown, Windows::Empty),
            (1000, Leader::Live, Scope::Unknown, Windows::Other),
            (10000, exit, Scope::Active, Windows::Other),
            (11000, exit, Scope::Active, Windows::Other),
            (12000, exit, Scope::Unknown, Windows::Unknown),
            (25000, exit, Scope::Active, Windows::Other),
            (26000, exit, Scope::Active, Windows::Other),
            (27000, exit, Scope::Empty, Windows::Empty),
        ] {
            assert_eq!(state.observe(Duration::from_millis(ms), leader, scope, windows, false), None);
        }
        assert_eq!(state.active_runtime(), Duration::from_secs(3));
        assert_eq!(state.observe(Duration::from_secs(29), exit, Scope::Empty, Windows::Empty, false), Some(Change::Failed(Some(0))));
    }

    #[test]
    fn clean_exit_threshold_counts_positive_witness_only_once() {
        for (ms, expected) in [(7999, Change::Failed(Some(0))), (8000, Change::CleanExit)] {
            let mut state = State::default();
            let exit = Leader::Exited(Some(0));
            assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Empty, false), None);
            assert_eq!(state.observe(Duration::from_millis(ms), Leader::Live, Scope::Active, Windows::Other, false), None);
            assert_eq!(state.observe(Duration::from_secs(20), exit, Scope::Empty, Windows::Empty, false), None);
            assert_eq!(state.active_runtime(), Duration::from_millis(ms));
            assert_eq!(state.observe(Duration::from_secs(22), exit, Scope::Empty, Windows::Empty, false), Some(expected));
        }
    }

    #[test]
    fn immediate_exit_or_nonzero_crash_still_reports_failure() {
        // 1. Short clean exit (< CLEAN_EXIT_MIN_RUNTIME) without a game window still fails.
        let mut quick = State::default();
        assert_eq!(quick.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Empty, false), None);
        assert_eq!(quick.observe(Duration::from_secs(3), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false), None);
        assert_eq!(
            quick.observe(Duration::from_secs(5), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, false),
            Some(Change::Failed(Some(0)))
        );

        // 2. Non-zero exit or signal crash STILL fails even after 30s runtime.
        for code in [Some(1), Some(42), Some(126), Some(127), Some(255), None] {
            let mut crashed = State::default();
            assert_eq!(crashed.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Other, false), None);
            assert_eq!(crashed.observe(Duration::from_secs(15), Leader::Live, Scope::Active, Windows::Other, false), None);
            assert_eq!(crashed.observe(Duration::from_secs(30), Leader::Exited(code), Scope::Empty, Windows::Empty, false), None);
            assert_eq!(crashed.active_runtime(), Duration::from_secs(15));
            assert_eq!(
                crashed.observe(Duration::from_secs(32), Leader::Exited(code), Scope::Empty, Windows::Empty, false),
                Some(Change::Failed(code))
            );
        }

        // 3. User-cancelled launch with exit 0 after 30s reports Failed (cancelled), not CleanExit.
        let mut cancelled = State::default();
        assert_eq!(cancelled.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Other, false), None);
        assert_eq!(cancelled.observe(Duration::from_secs(30), Leader::Live, Scope::Active, Windows::Other, false), None);
        assert_eq!(
            cancelled.observe(Duration::from_secs(31), Leader::Exited(Some(0)), Scope::Empty, Windows::Empty, true),
            Some(Change::Failed(Some(0)))
        );
    }
}
