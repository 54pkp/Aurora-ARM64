//! Proof of a local launch is independent of the launcher's process group.
//! Unknown is intentionally different from an observed empty cgroup or tree.
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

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
pub(super) enum Change {
    Started,
    Failed(Option<i32>),
    Stopped,
}

#[derive(Default)]
pub(super) struct State {
    started: bool,
    done: bool,
    quiet: Option<Duration>,
}

impl State {
    pub(super) fn started(&self) -> bool {
        self.started
    }

    pub(super) fn observe(&mut self, elapsed: Duration, leader: Leader, scope: Scope, windows: Windows, cancelled: bool) -> Option<Change> {
        if self.done {
            return None;
        }
        if !self.started && !cancelled && leader != Leader::Unknown && scope == Scope::Active && windows == Windows::Game {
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
        Some(if self.started { Change::Stopped } else { Change::Failed(code) })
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

#[derive(Default)]
pub(super) struct Views(BTreeSet<Key>);

impl Views {
    pub(super) fn known(&self) -> bool {
        !self.0.is_empty()
    }

    /// Confirm a tiled fullscreen client with a stable, in-scope PID.
    /// A console, a transient and a launcher's dialog can keep the view
    /// alive but do not start accounting. Never inspect window titles.
    pub(super) fn inspect(&mut self, tree: &Value, members: &BTreeSet<u32>, is_main: impl Fn(u32) -> bool) -> Windows {
        if tree["type"] != "root" || !tree["nodes"].is_array() {
            return Windows::Unknown;
        }
        let mut stack = vec![(tree, false)];
        let mut seen = BTreeSet::new();
        let mut game = false;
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
            let Some(pid) = node["pid"].as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 1) else {
                // Sway may lose the peer PID before unmapping its surface.
                seen.extend(self.0.iter().copied().filter(|&(con, _)| con == id));
                continue;
            };
            if !members.contains(&pid) {
                if self.0.contains(&(id, pid)) {
                    seen.insert((id, pid));
                }
                continue;
            }
            seen.insert((id, pid));
            let shell = match node["shell"].as_str() {
                Some("xdg_shell") => true,
                Some("xwayland") => {
                    let p = &node["window_properties"];
                    p.get("transient_for").is_some_and(Value::is_null)
                        && p["window_role"].is_null()
                        && (p["window_type"].is_null() || p["window_type"] == "normal")
                }
                _ => false,
            };
            game |= !floating
                && shell
                && node["type"] == "con"
                && matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2))
                && node["visible"] != false
                && is_main(pid);
        }
        self.0 = seen;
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
}
