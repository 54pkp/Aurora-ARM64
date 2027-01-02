use super::*;
use serde_json::json;

const APP: u32 = 57;
const MAIN: View = View { id: 216, pid: 201 };
const AUX: View = View { id: 219, pid: 202 };

fn process(pid: u32) -> Option<Process> {
    Some(Process {
        scope: "app.slice/app-aurora-game42-57.scope".to_string(),
        started: pid as u64,
        console: pid == AUX.pid,
    })
}
fn event(change: &str, v: View, mode: u8) -> Value {
    json!({"change":change,"container":{"id":v.id,"pid":v.pid,"fullscreen_mode":mode}})
}

fn pair<F: Fn(u32) -> Option<Process>>(identify: F, at: Instant) -> (Watch<F>, Reason) {
    let mut watch = Watch::new(APP, identify);
    assert!(watch.event(&event("new", MAIN, 0), at).is_none());
    let why = watch.event(&event("new", AUX, 0), at).unwrap();
    (watch, why)
}

// Console sample on the Odin 3. Both X11 windows are normal, tiled,
// titled by Wine, and share the same steam_proton class and instance.
// The IPC rect reflects Sway's split, not the original client geometry.
fn tree() -> Value {
    let launcher = json!({"pid":APP,"id":7,"type":"con","app_id":"SteamInRust","shell":"xdg_shell",
        "focused":false,"visible":true,"fullscreen_mode":0});
    let client = |v: View, focused: bool, size: (u32, u32)| {
        json!({
            "pid":v.pid,"id":v.id,"type":"con","shell":"xwayland",
            "focused":focused,"visible":true,"fullscreen_mode":0,
            "window_properties":{"class":"steam_proton","instance":"steam_proton","transient_for":null,"window_type":"normal"},
            "rect":{"width":960,"height":1080},"geometry":{"width":size.0,"height":size.1},
        })
    };
    json!({"type":"workspace","output":"DSI-1","rect":{"width":1920,"height":1080},
        "nodes":[launcher,client(MAIN,false,(1920,1080)),client(AUX,true,(657,400))]})
}

#[test]
fn scope_is_exact_for_game_and_shortcut_ids() {
    assert!(
        launch_scope(
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-aurora-game4294967295-57.scope\n",
            APP
        )
        .is_some()
    );
    assert!(launch_scope("0::/app.slice/app-aurora-game42-57.scope", APP).is_some());
    for bad in [
        "1::/app.slice/app-aurora-game42-57.scope",
        "0::/app.slice/app-aurora-game0-57.scope",
        "0::/app.slice/app-aurora-game042-57.scope",
        "0::/app.slice/app-aurora-game4294967296-57.scope",
        "0::/app.slice/app-aurora-game42-570.scope",
        "0::/app.slice/app-aurora-game42-57.scope.old",
        "0::/app.slice/app-aurora-game42-57.scope/sub/app-aurora-game42-58.scope",
        "0::/app.slice/another.scope/app-aurora-game42-57.scope",
        "0::/app.slice/app-aurora-game42-57.scope\n0::/test",
        "0::/app.slice/../app-aurora-game42-57.scope",
    ] {
        assert!(launch_scope(bad, APP).is_none(), "{bad}")
    }
    assert!(is_console("conhost.exe\n") && is_console("WINECONSOLE.EXE"));
    assert!(!is_console("console") && !is_console("other-conhost.exe") && !is_console("wine"));
}

#[test]
fn console_is_corrected_only_once_and_never_by_title_or_focus() {
    let now = Instant::now();
    let (mut watch, why) = pair(process, now);
    let mut t = tree();
    assert_eq!(watch.select(&t, why, now), Some(MAIN));
    t["nodes"][1]["name"] = json!("conhost.exe");
    t["nodes"][2]["name"] = json!("A beautiful game");
    assert_eq!(watch.select(&t, why, now), Some(MAIN));
    for change in ["title", "focus", "urgent", "floating", "mark"] {
        assert!(watch.event(&event(change, AUX, 0), now).is_none());
    }
    assert_eq!(watch.select(&t, why, now + Duration::from_secs(3)), None);
    watch.consume(why);
    assert_eq!(watch.select(&t, why, now), None);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 0), now), None);
}

#[test]
fn fixed_size_wayland_windows_and_real_dialogs_are_left_to_sway() {
    let now = Instant::now();
    let (watch, why) = pair(process, now);
    let mut t = tree();
    for i in 1..=2 {
        t["nodes"][i]["shell"] = json!("xdg_shell");
        t["nodes"][i]["window_properties"] = Value::Null;
    }
    assert_eq!(watch.select(&t, why, now), Some(MAIN));
    t["nodes"][1]["type"] = json!("floating_con");
    assert_eq!(watch.select(&t, why, now), None);
    for field in ["transient_for", "window_type", "window_role"] {
        let mut t = tree();
        t["nodes"][2]["window_properties"][field] = if field == "transient_for" {
            json!(216)
        } else {
            json!("dialog")
        };
        assert_eq!(watch.select(&t, why, now), None);
    }
    let mut t = tree();
    t["floating_nodes"] = json!([{"type":"floating_con","pid":444,"focused":true}]);
    assert_eq!(watch.select(&t, why, now), None);
}

#[test]
fn ambiguous_scenes_preserve_the_focused_window() {
    let now = Instant::now();
    let (watch, why) = pair(process, now);
    for (pointer, value) in [
        ("/nodes/0/app_id", json!("Fake")),
        ("/nodes/0/pid", json!(APP + 1)),
        ("/nodes/1/id", json!("216;exit")),
        ("/nodes/1/geometry/width", json!(960)),
        ("/nodes/1/fullscreen_mode", json!(1)),
        ("/nodes/1/focused", json!(true)),
        ("/nodes/1/type", json!("floating_con")),
        ("/nodes/1/shell", json!("unrecognized")),
        ("/nodes/2/geometry/height", json!(1080)),
        ("/nodes/2/pid", json!(MAIN.pid)),
        ("/nodes/2/visible", json!(false)),
        ("/nodes/2/focused", json!(false)),
        ("/rect/width", json!(1080)),
        ("/output", json!("DP-1")),
    ] {
        let mut t = tree();
        *t.pointer_mut(pointer).unwrap() = value;
        assert_eq!(watch.select(&t, why, now), None, "{pointer}");
    }
    let mut t = tree();
    t["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"con","pid":201,"id":300}));
    assert_eq!(watch.select(&t, why, now), None);
    let mut t = tree();
    let moved = t["nodes"].as_array_mut().unwrap().pop().unwrap();
    let both = json!({"type":"root","nodes":[t,{"type":"workspace","nodes":[moved]}]});
    assert_eq!(watch.select(&both, why, now), None);
}

#[test]
fn fail_closed_for_distinct_launch_contexts_and_recycled_pids() {
    let now = Instant::now();
    for case in 0..4 {
        let mut watch = Watch::new(APP, |p| {
            let mut found = process(p)?;
            if p == AUX.pid {
                match case {
                    0 => return None,
                    1 => found.scope = "app.slice/app-aurora-game43-57.scope".into(),
                    2 => found.console = false,
                    _ => {}
                }
            } else if case == 3 {
                found.console = true;
            }
            Some(found)
        });
        for v in [MAIN, AUX] {
            assert!(watch.event(&event("new", v, 0), now).is_none());
        }
    }
    let recycled = std::cell::Cell::new(false);
    let (watch, why) = pair(
        |p| {
            let mut found = process(p)?;
            if p == MAIN.pid && recycled.get() {
                found.started += 1
            }
            Some(found)
        },
        now,
    );
    assert_eq!(watch.select(&tree(), why, now), Some(MAIN));
    recycled.set(true);
    assert_eq!(watch.select(&tree(), why, now), None);
}

#[test]
fn closing_a_companion_restores_only_an_already_focused_former_fullscreen_game() {
    let now = Instant::now();
    let (mut watch, _) = pair(process, now);
    assert_eq!(watch.event(&event("close", AUX, 0), now), None);
    let mut watch = Watch::new(APP, process);
    watch.event(&event("new", MAIN, 0), now);
    watch.event(&event("fullscreen_mode", MAIN, 1), now);
    watch.event(&event("new", AUX, 0), now);
    let why = watch.event(&event("close", AUX, 0), now).unwrap();
    let mut t = tree();
    t["nodes"].as_array_mut().unwrap().pop();
    t["nodes"][1]["focused"] = json!(true);
    assert_eq!(watch.select(&t, why, now), Some(MAIN));
    t["nodes"][1]["focused"] = json!(false);
    t["nodes"][0]["focused"] = json!(true);
    assert_eq!(watch.select(&t, why, now), None);
}

#[test]
fn a_recovered_game_can_leave_fullscreen_before_the_old_console_closes() {
    let now = Instant::now();
    let mut watch = Watch::new(APP, process);
    watch.event(&event("new", MAIN, 0), now);
    watch.event(&event("fullscreen_mode", MAIN, 1), now);
    let why = watch.event(&event("new", AUX, 0), now).unwrap();
    watch.event(&event("fullscreen_mode", MAIN, 0), now);
    watch.consume(why);
    watch.event(&event("fullscreen_mode", MAIN, 1), now);
    let later = now + Duration::from_secs(10);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 0), later), None);
    assert_eq!(watch.event(&event("close", AUX, 0), later), None);
    watch.event(&event("fullscreen_mode", MAIN, 1), later);
    assert!(watch.event(&event("new", AUX, 0), later).is_some());
}

#[test]
fn launcher_focus_revokes_the_queued_split_correction_without_scheduling_another() {
    let now = Instant::now();
    let (mut watch, why) = pair(process, now);
    let launcher = View { id: 7, pid: APP };
    assert_eq!(watch.event(&event("focus", launcher, 0), now), None);
    assert_eq!(watch.event(&event("focus", AUX, 0), now), None);
    assert_eq!(watch.select(&tree(), why, now), None);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 0), now), None);
}

#[test]
fn queued_return_expires_on_launcher_focus_or_game_recovery() {
    let now = Instant::now();
    let mut t = tree();
    t["nodes"].as_array_mut().unwrap().pop();
    t["nodes"][1]["focused"] = json!(true);
    for change in ["launcher", "game", "consumed"] {
        let mut watch = Watch::new(APP, process);
        watch.event(&event("new", MAIN, 0), now);
        watch.event(&event("fullscreen_mode", MAIN, 1), now);
        watch.event(&event("new", AUX, 0), now);
        watch.event(&event("fullscreen_mode", MAIN, 0), now);
        let why = watch.event(&event("close", AUX, 0), now).unwrap();
        assert_eq!(watch.select(&t, why, now), Some(MAIN));
        match change {
            "launcher" => {
                watch.event(&event("focus", View { id: 7, pid: APP }, 0), now);
                watch.event(&event("focus", MAIN, 0), now);
            }
            "game" => {
                watch.event(&event("fullscreen_mode", MAIN, 1), now);
                watch.event(&event("fullscreen_mode", MAIN, 0), now);
            }
            _ => watch.consume(why),
        }
        assert_eq!(watch.select(&t, why, now), None, "{change}");
    }
}

// The cgroup side is replaced with a lease whose populated state the test
// controls; every other step (events, GET_TREE, RUN_COMMAND, plan, move and
// fullscreen commands) is the production path. In-memory duplex streams make
// the whole flow runnable without a compositor, sockets or systemd.
mod parked_ipc {
    use super::super::super::ipc::Events;
    use super::super::split::Lease;
    use super::super::{Process, View, Watch};
    use serde_json::{Value, json};
    use std::sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    };
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        time::timeout,
    };

    const LAUNCHER: u32 = 99;
    const LAUNCHER_VIEW: View = View { id: 7, pid: 99 };
    const GAME: View = View { id: 8, pid: 313 };
    const DIALOG: View = View { id: 10, pid: 313 };
    const OTHER: View = View { id: 20, pid: 401 };
    const WINDOW: u32 = 0x80000003;
    const WORKSPACE: u32 = 0x80000000;
    const OUTPUT: u32 = 0x80000001;
    const RUN_COMMAND: u32 = 0;
    const GET_TREE: u32 = 4;
    const PARK_CMD: &str =
        r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#;
    const MOVE_CMD: &str =
        r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#;
    const FULL_CMD: &str = "[con_id=7 pid=99 tiling] fullscreen enable";

    fn identify(pid: u32) -> Option<Process> {
        (pid == GAME.pid).then(|| Process {
            scope: "app.slice/app-aurora-game42-99.scope".into(),
            started: 44,
            console: false,
        })
    }

    fn event(change: &str, view: View, mode: u8) -> Value {
        json!({"change":change,"container":{"id":view.id,"pid":view.pid,"fullscreen_mode":mode}})
    }

    fn packet(kind: u32, value: &Value) -> Vec<u8> {
        let raw = serde_json::to_vec(value).unwrap();
        [
            b"i3-ipc".as_slice(),
            &(raw.len() as u32).to_ne_bytes(),
            &kind.to_ne_bytes(),
            &raw,
        ]
        .concat()
    }

    async fn send(s: &mut DuplexStream, kind: u32, value: &Value) {
        s.write_all(&packet(kind, value)).await.unwrap();
    }

    async fn exchange(command: &mut DuplexStream, kind: u32, want: &str, response: &Value) {
        let mut header = [0u8; 14];
        timeout(Duration::from_secs(2), command.read_exact(&mut header))
            .await
            .expect("timed out waiting for Sway IPC")
            .unwrap();
        assert_eq!(&header[..6], b"i3-ipc");
        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, want.len());
        let mut body = vec![0u8; want.len()];
        command.read_exact(&mut body).await.unwrap();
        assert_eq!(body, want.as_bytes());
        command.write_all(&packet(kind, response)).await.unwrap();
    }

    async fn tree(command: &mut DuplexStream, value: &Value) {
        exchange(command, GET_TREE, "", value).await;
    }

    async fn command(command: &mut DuplexStream, want: &str) {
        exchange(command, RUN_COMMAND, want, &json!([{"success":true}])).await;
    }

    fn rect() -> Value {
        json!({"x":0,"y":0,"width":1920,"height":1080})
    }

    fn output(name: &str, current: &str, workspaces: Vec<Value>) -> Value {
        json!({"type":"output","name":name,"current_workspace":current,"active":true,"power":true,
            "scale":1.0,"transform":"90","rect":rect(),"nodes":workspaces,"floating_nodes":[]})
    }

    fn root(name: &str, current: &str, workspaces: Vec<Value>) -> Value {
        json!({"type":"root","nodes":[
            {"name":"__i3","type":"output","nodes":[
                {"name":"__i3_scratch","type":"workspace","nodes":[],"floating_nodes":[]}],
             "floating_nodes":[]},
            output(name, current, workspaces)
        ],"floating_nodes":[]})
    }

    fn view(id: u64, pid: u32, app_id: &str, focused: bool, visible: bool, x: i64, mode: u8) -> Value {
        json!({"id":id,"pid":pid,"shell":"xdg_shell","type":"con","app_id":app_id,
            "focused":focused,"visible":visible,
            "rect":{"x":x,"y":0,"width":960,"height":1080},
            "nodes":[],"floating_nodes":[],"fullscreen_mode":mode,"window":null})
    }

    fn floating(id: u64, pid: u32, focused: bool) -> Value {
        json!({"id":id,"pid":pid,"shell":"xdg_shell","type":"floating_con","app_id":"test",
            "focused":focused,"visible":true,"rect":{"x":100,"y":100,"width":400,"height":300},
            "nodes":[],"floating_nodes":[],"fullscreen_mode":0,"window":null})
    }

    fn workspace(id: u64, name: &str, out: &str, focused: bool, nodes: Vec<Value>, floating: Vec<Value>) -> Value {
        json!({"type":"workspace","name":name,"id":id,"layout":"splith","output":out,
            "urgent":false,"focused":focused,"rect":rect(),"nodes":nodes,"floating_nodes":floating})
    }

    fn split_tree(focus: View, floating: Vec<Value>) -> Value {
        let launcher = view(7, 99, "SteamInRust", focus == LAUNCHER_VIEW, true, 0, 0);
        let game = view(8, 313, "test", focus == GAME, true, 960, 0);
        let home = workspace(3, "1", "DSI-1", false, vec![launcher, game], floating);
        root("DSI-1", "1", vec![home])
    }

    fn parked_on(name: &str) -> Value {
        let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
        let home = workspace(3, "1", name, true, vec![], vec![]);
        let away = workspace(9, "9001", name, false, vec![launcher], vec![]);
        root(name, "1", vec![home, away])
    }

    fn moved_on(name: &str) -> Value {
        let mut launcher = view(7, 99, "SteamInRust", false, true, 0, 0);
        launcher["rect"] = rect();
        let home = workspace(3, "1", name, true, vec![launcher], vec![]);
        root(name, "1", vec![home])
    }

    fn shown_on(name: &str) -> Value {
        let mut launcher = view(7, 99, "SteamInRust", true, true, 0, 1);
        launcher["rect"] = rect();
        let home = workspace(3, "1", name, false, vec![launcher], vec![]);
        root(name, "1", vec![home])
    }

    fn busy_tree() -> Value {
        let other = view(20, 401, "Other", true, true, 0, 0);
        let home = workspace(3, "1", "DSI-1", false, vec![other], vec![]);
        let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, "9001", "DSI-1", false, vec![launcher], vec![]);
        root("DSI-1", "1", vec![home, away])
    }

    fn bg_tree() -> Value {
        let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
        let away = workspace(9, "9001", "DSI-1", false, vec![launcher], vec![]);
        let other = view(20, 401, "Other", true, true, 0, 0);
        let second = workspace(11, "2", "DSI-1", false, vec![other], vec![]);
        root("DSI-1", "2", vec![away, second])
    }

    fn bg_moved() -> Value {
        let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
        let home = workspace(3, "1", "DSI-1", false, vec![launcher], vec![]);
        let other = view(20, 401, "Other", true, true, 0, 0);
        let second = workspace(11, "2", "DSI-1", false, vec![other], vec![]);
        root("DSI-1", "2", vec![home, second])
    }

    fn bg_shown() -> Value {
        let mut launcher = view(7, 99, "SteamInRust", false, false, 0, 1);
        launcher["rect"] = rect();
        let home = workspace(3, "1", "DSI-1", false, vec![launcher], vec![]);
        let other = view(20, 401, "Other", true, true, 0, 0);
        let second = workspace(11, "2", "DSI-1", false, vec![other], vec![]);
        root("DSI-1", "2", vec![home, second])
    }

    struct Rig {
        compositor: DuplexStream,
        control: DuplexStream,
        populated: Arc<AtomicU8>,
    }

    fn rig() -> (Rig, Events<DuplexStream>, Watch<impl Fn(u32) -> Option<Process>>) {
        let (compositor, stream) = duplex(64 * 1024);
        let (control, commands) = duplex(64 * 1024);
        let events = Events::mock_connection(stream, commands);
        let populated = Arc::new(AtomicU8::new(1));
        let mut watch = Watch::new(LAUNCHER, identify);
        let state = populated.clone();
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, state.clone()))));
        (Rig { compositor, control, populated }, events, watch)
    }

    async fn park(rig: &mut Rig) {
        send(&mut rig.compositor, WINDOW, &event("new", GAME, 0)).await;
        send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 1)).await;
        send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 0)).await;
        tree(&mut rig.control, &split_tree(GAME, vec![])).await;
        tree(&mut rig.control, &split_tree(GAME, vec![])).await;
        command(&mut rig.control, PARK_CMD).await;
    }

    async fn restore_after(rig: &mut Rig, parked: &Value, name: &str) {
        tree(&mut rig.control, parked).await;
        tree(&mut rig.control, parked).await;
        command(&mut rig.control, MOVE_CMD).await;
        tree(&mut rig.control, &moved_on(name)).await;
        tree(&mut rig.control, &moved_on(name)).await;
        command(&mut rig.control, "[con_id=7 pid=99 tiling] focus, fullscreen enable").await;
        tree(&mut rig.control, &shown_on(name)).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn tiled_game_promotes_on_map_and_restores_home_but_floating_setup_only_reveals() {
        use super::super::{Reason, SurfaceRole, surface_role};
        use std::time::Instant;

        for (app, kind, floating, (width, height), (gw, gh), main) in [
            (70300, "con", "auto_off", (640, 480), (640, 480), true),
            (70300, "con", "user_off", (960, 1080), (640, 480), true),
            (70300, "con", "auto_off", (960, 1080), (960, 1080), true),
            (210970, "floating_con", "user_on", (344, 372), (344, 372), false),
            (210970, "con", "auto_on", (344, 372), (344, 372), false),
        ] {
            let identify = |pid| (pid == GAME.pid).then(|| Process {
                scope: format!("app.slice/app-aurora-game{app}-{LAUNCHER}.scope"),
                started: 44, console: false,
            });
            let home = view(7, LAUNCHER, "SteamInRust", true, true, 0, 1);
            let mut game = view(GAME.id, GAME.pid, &format!("steam_app_{app}"), false, false, 0, 0);
            game["type"] = json!(kind);
            game["floating"] = json!(floating);
            game["rect"] = json!({"width":width,"height":height});
            game["geometry"] = json!({"width":gw,"height":gh});
            let mapped = json!({"change":"new","container":game});
            let role = if main { SurfaceRole::Main } else { SurfaceRole::Launcher };
            let why = if main { Reason::PromoteGameFullscreen { game: GAME } }
                      else { Reason::RevealGameWindow { game: GAME } };
            assert_eq!(surface_role(&game), Some(role));
            assert_eq!(Watch::new(LAUNCHER, identify).event(&mapped, Instant::now()), Some(why));

            let scene = |home: &Value| if main {
                workspace(3, "1", "DSI-1", false, vec![home.clone(), game.clone()], vec![])
            } else {
                workspace(3, "1", "DSI-1", false, vec![home.clone()], vec![game.clone()])
            };
            let mut lowered = home.clone();
            lowered["fullscreen_mode"] = json!(0);
            let (mut compositor, stream) = duplex(64 * 1024);
            let (mut control, commands) = duplex(64 * 1024);
            let mut events = Events::mock_connection(stream, commands);
            let scenario = async {
                send(&mut compositor, WINDOW, &mapped).await;
                tree(&mut control, &scene(&home)).await;
                tree(&mut control, &scene(&home)).await;
                command(&mut control, if main { "[con_id=8 pid=313] border none, fullscreen enable" }
                                      else { "[con_id=8 pid=313] border none, focus" }).await;

                send(&mut compositor, WINDOW, &event("close", GAME, 0)).await;
                let sole = workspace(3, "1", "DSI-1", false, vec![lowered], vec![]);
                tree(&mut control, &sole).await;
                command(&mut control, FULL_CMD).await;
            };
            tokio::select! {
                state = events.run_with(LAUNCHER, Watch::new(LAUNCHER, identify), false) =>
                    panic!("observer ended early: {state:?}"),
                done = timeout(Duration::from_secs(4), scenario) => done.expect("map/close IPC timed out"),
            }
        }
    }


    #[tokio::test(flavor = "current_thread")]
    async fn w104_compact_owned_native_and_proton_float_promotes_behind_home_and_restores() {
        use super::super::{Reason, SurfaceRole, surface_role};

        // QA058-shaped tree; generic IDs and multiple native client sizes.
        // Test both actual XDG proton tag and XWayland type/class.
        for (shell, (w, h), tagged) in [
            ("xdg_shell", (648, 514), true),
            ("xdg_shell", (640, 480), false),
            ("xwayland", (800, 600), true),
        ] {
            let identify = |pid| (pid == GAME.pid).then(|| Process::test_game(
                &format!("app.slice/app-aurora-game999999-{LAUNCHER}.scope"), 44));
            let home = view(7, LAUNCHER, "SteamInRust", true, true, 0, 1);
            let mut game = view(GAME.id, GAME.pid, "steam_app_999999", false, false, 0, 0);
            game["type"] = json!("floating_con");
            game["shell"] = json!(shell);
            game["floating"] = json!("user_on");
            game["rect"] = json!({"x":420,"y":220,"width":w,"height":h});
            game["geometry"] = json!({"x":0,"y":0,"width":w,"height":h});
            if tagged { game["tag"] = json!("proton-game"); }
            if shell == "xwayland" {
                game["window"] = json!(12);
                game["app_id"] = Value::Null;
                game["window_properties"] = json!({"class":"steam_app_999999","window_type":"normal","transient_for":null});
            }
            assert_eq!(surface_role(&game), Some(SurfaceRole::Main));
            let mapped = json!({"change":"new","container":game});
            let why = Reason::PromoteGameFullscreen { game: GAME };
            let mut watch = Watch::new(LAUNCHER, identify);
            assert_eq!(watch.event(&mapped, std::time::Instant::now()), Some(why));
            let scene = |home: &Value| root("DSI-1", "1", vec![
                workspace(3, "1", "DSI-1", false, vec![home.clone()], vec![game.clone()])
            ]);
            let plan = watch.presentation(&scene(&home), why).unwrap();
            assert!(plan.lower_home);
            assert_eq!(plan.target, GAME);
            // Identity/mismatch/foreground checks are not relaxed.
            let mut foreign = Watch::new(LAUNCHER, |pid| (pid == GAME.pid).then(||
                Process::test_game("app.slice/app-aurora-game999998-99.scope", 44)));
            assert_eq!(foreign.event(&mapped, std::time::Instant::now()), None);
            assert!(foreign.presentation(&scene(&home), why).is_none());

            let mut lowered = home.clone();
            lowered["fullscreen_mode"] = json!(0);
            let (mut compositor, stream) = duplex(64 * 1024);
            let (mut control, commands) = duplex(64 * 1024);
            let mut events = Events::mock_connection(stream, commands);
            let scenario = async {
                send(&mut compositor, WINDOW, &mapped).await;
                tree(&mut control, &scene(&home)).await;
                tree(&mut control, &scene(&home)).await;
                command(&mut control, "[con_id=8 pid=313] border none, fullscreen enable").await;
                // After last real game closes native Home regains fullscreen.
                send(&mut compositor, WINDOW, &event("close", GAME, 0)).await;
                let sole = workspace(3, "1", "DSI-1", false, vec![lowered], vec![]);
                tree(&mut control, &sole).await;
                command(&mut control, FULL_CMD).await;
            };
            tokio::select! {
                state = events.run_with(LAUNCHER, Watch::new(LAUNCHER, identify), false) =>
                    panic!("observer ended early: {state:?}"),
                done = timeout(Duration::from_secs(4), scenario) => done.expect("compact map/close IPC timed out"),
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hidden_native_compact_main_retries_an_early_unmeasured_tree_without_new_event() {
        use super::super::{Reason, SurfaceRole, surface_role};
        let identify = |pid| (pid == GAME.pid).then(|| Process::test_game(
            "app.slice/app-aurora-game42-99.scope", 44));
        let home = view(7, LAUNCHER, "SteamInRust", true, true, 0, 1);
        let mut game = view(GAME.id, GAME.pid, "steam_app_42", false, false, 0, 0);
        game["type"] = json!("floating_con");
        game["floating"] = json!("user_on");
        game["window_properties"] = Value::Null;
        game["rect"] = json!({"x":636,"y":283,"width":648,"height":514});
        assert_eq!(surface_role(&game), Some(SurfaceRole::Main));
        let scene = |home: &Value, game: &Value| workspace(3, "1", "DSI-1", false,
            vec![home.clone()], vec![game.clone()]);
        let now = std::time::Instant::now();
        let why = Reason::PromoteGameFullscreen { game: GAME };
        let mapped = json!({"change":"new","container":game});
        let mut watch = Watch::new(LAUNCHER, identify);
        assert_eq!(watch.event(&mapped, now), Some(why));
        let plan = watch.presentation(&scene(&home, &game), why).unwrap();
        assert_eq!(plan.target, GAME);
        assert!(plan.lower_home);

        // A hidden tree can still precede the first real measured layout.
        let mut early = game.clone();
        early["rect"] = json!({"width":0,"height":0});
        assert!(watch.presentation(&scene(&home, &early), why).is_none());
        let mut lowered = home.clone();
        lowered["fullscreen_mode"] = json!(0);
        let (mut compositor, stream) = duplex(64 * 1024);
        let (mut control, commands) = duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let scenario = async {
            send(&mut compositor, WINDOW, &mapped).await;
            tree(&mut control, &scene(&home, &early)).await;
            // No title/floating/focus event follows the early readback.
            // The bounded retry alone discovers the actual compact Main.
            tree(&mut control, &scene(&home, &game)).await;
            tree(&mut control, &scene(&home, &game)).await;
            command(&mut control, "[con_id=8 pid=313] border none, fullscreen enable").await;
            assert!(timeout(Duration::from_millis(300), control.read_u8()).await.is_err());
            send(&mut compositor, WINDOW, &event("close", GAME, 0)).await;
            tree(&mut control, &workspace(3, "1", "DSI-1", false, vec![lowered], vec![])).await;
            command(&mut control, FULL_CMD).await;
        };
        tokio::select! {
            result = events.run_with(LAUNCHER, Watch::new(LAUNCHER, identify), false) =>
                panic!("observer ended early: {result:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("hidden native retry timed out"),
        }
    }

    #[test]
    fn native_initial_retry_is_scoped_bounded_and_can_upgrade_early_reveal() {
        use super::super::{Reason, SurfaceRole, surface_role};
        let generation = std::cell::Cell::new(44_u64);
        let identify = |pid| (pid == GAME.pid).then(|| Process::test_game(
            "app.slice/app-aurora-game42-99.scope", generation.get()));
        let home = view(7, LAUNCHER, "SteamInRust", true, true, 0, 1);
        let mut game = floating(GAME.id, GAME.pid, false);
        game["app_id"] = json!("steam_app_42");
        game["visible"] = json!(false);
        game["window_properties"] = Value::Null;
        game["rect"] = json!({"width":240,"height":180});
        assert_eq!(surface_role(&game), Some(SurfaceRole::Launcher));
        let now = std::time::Instant::now();
        let mut watch = Watch::new(LAUNCHER, identify);
        let reveal = watch.event(&json!({"change":"new","container":game}), now).unwrap();
        assert_eq!(reveal, Reason::RevealGameWindow { game: GAME });
        game["rect"] = json!({"width":648,"height":514});
        let scene = workspace(3, "1", "DSI-1", false, vec![home], vec![game.clone()]);
        let why = watch.initial_native_reason(reveal, &scene);
        assert_eq!(why, Reason::PromoteGameFullscreen { game: GAME });
        assert!(watch.presentation(&scene, why).is_some());
        for _ in 0..4 { assert!(watch.retry_initial_native(why, now)); }
        assert!(!watch.retry_initial_native(why, now));
        let mut watch = Watch::new(LAUNCHER, identify);
        assert_eq!(watch.event(&json!({"change":"new","container":game}), now), Some(why));
        generation.set(45);
        assert!(!watch.retry_initial_native(why, now));
        assert!(watch.presentation(&scene, why).is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w105_compact_main_hands_off_fullscreen_parent_then_restores_parent_and_home() {
        use super::super::{Reason, SurfaceRole, surface_role};
        for (shell, (w, h)) in [("xdg_shell", (640, 480)), ("xwayland", (800, 600))] {
            let identify = |pid| matches!(pid, 313 | 314).then(|| Process::test_game(
                "app.slice/app-aurora-game42-99.scope", u64::from(pid)));
            let home = view(7, LAUNCHER, "SteamInRust", false, false, 0, 0);
            let parent = view(8, 313, "steam_app_42", true, true, 0, 1);
            let mut child = view(12, 314, "steam_app_42", false, false, 0, 0);
            child["type"] = json!("floating_con");
            child["floating"] = json!("user_on");
            child["shell"] = json!(shell);
            child["rect"] = json!({"x":420,"y":220,"width":w,"height":h});
            child["geometry"] = child["rect"].clone();
            if shell == "xwayland" {
                child["app_id"] = Value::Null;
                child["window"] = json!(12);
                child["tag"] = json!("proton-game");
                child["window_properties"] = json!({"class":"steam_app_42","window_type":"normal","transient_for":null});
            }
            let cv = View::from(&child).unwrap();
            assert_eq!(surface_role(&child), Some(SurfaceRole::Main));
            let mapped = json!({"change":"new","container":child});
            let mut watch = Watch::new(LAUNCHER, identify);
            let now = std::time::Instant::now();
            assert_eq!(watch.event(&json!({"change":"new","container":parent}), now), None);
            let why = Reason::PromoteGameFullscreen { game: cv };
            let scene = |p: &Value| workspace(3, "1", "DSI-1", false,
                vec![home.clone(), p.clone()], vec![child.clone()]);
            // Even an invisible (occluded) compact Main is the new base window.
            assert_eq!(watch.event(&mapped, now), Some(why));
            let plan = watch.presentation(&scene(&parent), why).unwrap();
            assert_eq!(plan.lower_siblings, vec![GAME]);
            assert!(!plan.lower_home);
            assert_eq!(plan.target, cv);

            let mut lowered = parent.clone();
            lowered["fullscreen_mode"] = json!(0);
            let mut child_full = child.clone();
            child_full["fullscreen_mode"] = json!(1);
            child_full["visible"] = json!(true);
            child_full["focused"] = json!(true);
            let (mut compositor, stream) = duplex(64 * 1024);
            let (mut control, commands) = duplex(64 * 1024);
            let mut events = Events::mock_connection(stream, commands);
            // Use an independent, real event observer; test the actual command
            // order and readback across both hand-offs, not just a role enum.
            let scenario = async {
                send(&mut compositor, WINDOW, &json!({"change":"new","container":parent})).await;
                send(&mut compositor, WINDOW, &mapped).await;
                tree(&mut control, &scene(&parent)).await;
                tree(&mut control, &scene(&parent)).await;
                command(&mut control, "[con_id=12 pid=314] border none, fullscreen enable").await;
                // Sway replacing the old fullscreen must not spend a self-unset repair.
                send(&mut compositor, WINDOW, &json!({"change":"fullscreen_mode","container":lowered})).await;
                send(&mut compositor, WINDOW, &json!({"change":"fullscreen_mode","container":child_full})).await;
                send(&mut compositor, WINDOW, &event("close", cv, 1)).await;
                let remaining = workspace(3, "1", "DSI-1", false, vec![home.clone(), lowered], vec![]);
                // Close first checks whether Home can restore; the still-live
                // parent prevents that and then wins the fresh presentation.
                for _ in 0..3 { tree(&mut control, &remaining).await; }
                command(&mut control, "[con_id=8 pid=313] border none, fullscreen enable").await;
                send(&mut compositor, WINDOW, &event("close", GAME, 1)).await;
                let mut restored_home = home.clone();
                restored_home["focused"] = json!(true);
                restored_home["visible"] = json!(true);
                let sole = workspace(3, "1", "DSI-1", false, vec![restored_home], vec![]);
                tree(&mut control, &sole).await;
                command(&mut control, FULL_CMD).await;
            };
            tokio::select! {
                result = events.run_with(LAUNCHER, Watch::new(LAUNCHER, identify), false) =>
                    panic!("observer ended early: {result:?}"),
                done = timeout(Duration::from_secs(4), scenario) => done.expect("compact parent handoff timed out"),
            }
        }
    }

    #[test]
    fn w105_compact_handoff_keeps_fullscreen_for_non_main_and_stale_or_foreign_windows() {
        use super::super::{Reason, SurfaceRole, surface_role};
        let generation = std::cell::Cell::new(314_u64);
        let identify = |pid| match pid {
            313 => Some(Process::test_game("app.slice/app-aurora-game42-99.scope", 313)),
            314 => Some(Process::test_game("app.slice/app-aurora-game42-99.scope", generation.get())),
            401 => Some(Process::test_game("app.slice/app-aurora-game43-99.scope", 401)),
            _ => None,
        };
        let home = view(7, LAUNCHER, "SteamInRust", false, false, 0, 0);
        let parent = view(8, 313, "steam_app_42", true, true, 0, 1);
        let mut main = view(12, 314, "steam_app_42", false, false, 0, 0);
        main["type"] = json!("floating_con");
        main["floating"] = json!("user_on");
        main["tag"] = json!("proton-game");
        main["rect"] = json!({"width":640,"height":480});
        main["geometry"] = main["rect"].clone();
        let cv = View::from(&main).unwrap();
        let now = std::time::Instant::now();
        let watch_for_parent = || {
            let mut watch = Watch::new(LAUNCHER, identify);
            assert_eq!(watch.event(&json!({"change":"new","container":parent}), now), None);
            watch
        };
        let scene = |child: &Value| workspace(3, "1", "DSI-1", false,
            vec![home.clone(), parent.clone()], vec![child.clone()]);
        let why = Reason::PromoteGameFullscreen { game: cv };
        for (field, value) in [
            ("window_role", json!("dialog")), ("window_role", json!("splash")),
            ("window_role", json!("popup")), ("xdg_role", json!("xdg_popup")),
            ("transient_for", json!(GAME.id)), ("override_redirect", json!(true)),
            ("rect", json!({"width":1,"height":1})),
            ("window_properties", json!({"override_redirect":1})),
            ("window_properties", json!({"window_type":"dialog","transient_for":GAME.id})),
        ] {
            let mut secondary = main.clone();
            secondary[field] = value;
            assert_eq!(surface_role(&secondary), None, "{field}");
            let mut watch = watch_for_parent();
            assert_eq!(watch.event(&json!({"change":"new","container":secondary}), now), None, "{field}");
            assert!(watch.presentation(&scene(&secondary), why).is_none(), "{field}");
            // The admissible map can become a secondary before GET_TREE.
            let mut stale = watch_for_parent();
            assert_eq!(stale.event(&json!({"change":"new","container":main}), now), Some(why));
            assert!(stale.presentation(&scene(&secondary), why).is_none(), "fresh tree changed {field}");
        }

        let mut launcher = main.clone();
        launcher["rect"] = json!({"width":400,"height":600});
        launcher["geometry"] = launcher["rect"].clone();
        assert_eq!(surface_role(&launcher), Some(SurfaceRole::Launcher));
        let mut watch = watch_for_parent();
        let reveal = Reason::RevealGameWindow { game: cv };
        assert_eq!(watch.event(&json!({"change":"new","container":launcher}), now), Some(reveal));
        assert!(watch.presentation(&scene(&launcher), reveal).is_none());

        let mut foreign = main.clone();
        foreign["pid"] = json!(401);
        foreign["app_id"] = json!("steam_app_43");
        let fv = View::from(&foreign).unwrap();
        let mut watch = watch_for_parent();
        let foreign_hint = watch.event(&json!({"change":"new","container":foreign}), now).unwrap();
        assert_eq!(foreign_hint, Reason::PromoteGameFullscreen { game: fv });
        assert!(watch.presentation(&scene(&foreign), foreign_hint).is_none());

        let mut watch = watch_for_parent();
        assert_eq!(watch.event(&json!({"change":"new","container":main}), now), Some(why));
        assert!(watch.presentation(&scene(&main), why).is_some());
        generation.set(315);
        assert!(watch.presentation(&scene(&main), why).is_none(), "reused PID is not the mapped generation");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn late_native_self_unset_repromotes_twice_then_parks_and_restores_home() {
        use std::time::Instant;

        let (mut rig, mut events, mut watch) = rig();
        let scene = split_tree(GAME, vec![]);
        let tile = &scene["nodes"][1]["nodes"][0]["nodes"][1];
        let mut full = tile.clone();
        full["fullscreen_mode"] = json!(1);
        // Seed a real fullscreen mapping in the past; the rest is the production
        // event/debounce/command/lease path over in-memory Sway IPC.
        assert_eq!(watch.event(&json!({"change":"new","container":full}),
                               Instant::now() - Duration::from_secs(5)), None);
        let leave = json!({"change":"fullscreen_mode","container":tile});
        let enter = json!({"change":"fullscreen_mode","container":full});
        let scenario = async {
            for _ in 0..2 {
                send(&mut rig.compositor, WINDOW, &leave).await;
                tree(&mut rig.control, &scene).await;
                tree(&mut rig.control, &scene).await;
                command(&mut rig.control, "[con_id=8 pid=313] border none, fullscreen enable").await;
                send(&mut rig.compositor, WINDOW, &enter).await;
            }
            send(&mut rig.compositor, WINDOW, &leave).await;
            tree(&mut rig.control, &scene).await;
            tree(&mut rig.control, &scene).await;
            command(&mut rig.control, PARK_CMD).await;
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            restore_after(&mut rig, &parked_on("DSI-1"), "DSI-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("late park/restore timed out"),
        }
    }

    #[test]
    fn last_startup_edge_survives_debounce_but_not_a_return_to_fullscreen() {
        let now = std::time::Instant::now();
        let mut watch = Watch::new(LAUNCHER, identify);
        let scene = split_tree(GAME, vec![]);
        let tile = &scene["nodes"][1]["nodes"][0]["nodes"][1];
        let mut full = tile.clone();
        full["fullscreen_mode"] = json!(1);
        let leave = json!({"change":"fullscreen_mode","container":tile});
        let edge = now + super::super::STARTUP;
        watch.event(&json!({"change":"new","container":full}), now);
        assert_eq!(watch.split_trigger(&leave, edge), Some(GAME));
        watch.event_inner(&leave, edge, false);
        let dispatch = edge + Duration::from_millis(85);
        assert!(watch.split_pair(&scene, GAME, dispatch).is_some());
        watch.event(&json!({"change":"fullscreen_mode","container":full}), dispatch);
        watch.event_inner(&leave, dispatch, false);
        assert!(watch.split_pair(&scene, GAME, dispatch).is_none());
    }

    #[test]
    fn witness_floating_setup_never_reserves_a_park_even_on_exit_edge() {
        let now = std::time::Instant::now();
        let mut node = floating(GAME.id, GAME.pid, true);
        node["shell"] = json!("xwayland");
        node["floating"] = json!("user_on");
        node["rect"] = json!({"width":344,"height":372});
        node["window_properties"] = json!({"class":"steam_app_210970","window_type":"normal","transient_for":null});
        let mut watch = Watch::new(LAUNCHER, |pid| (pid == GAME.pid).then(||
            Process::test_game("app.slice/app-aurora-game210970-99.scope", 44)));
        node["fullscreen_mode"] = json!(1);
        watch.event(&json!({"change":"new","container":node}), now);
        node["fullscreen_mode"] = json!(0);
        let leave = json!({"change":"fullscreen_mode","container":node});
        for elapsed in [Duration::ZERO, Duration::from_secs(5)] {
            assert_eq!(watch.split_trigger(&leave, now + elapsed), None);
            assert!(!watch.mapped[&GAME.id].split_spent);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parked_launcher_survives_focus_dialog_output_changes_and_restores() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            park(&mut rig).await;
            // Temporary focus switches, an in-process dialog that maps and
            // closes, and an output layout change while parked.
            send(&mut rig.compositor, WINDOW, &event("focus", OTHER, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("focus", GAME, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("new", DIALOG, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("focus", DIALOG, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("close", DIALOG, 0)).await;
            send(&mut rig.compositor, OUTPUT, &json!({"change":"unspecified"})).await;
            send(&mut rig.compositor, WORKSPACE, &json!({"change":"focus"})).await;
            // The game exits and its launch scope becomes empty.
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            // The output moved under a new name before the restore.
            restore_after(&mut rig, &parked_on("DP-1"), "DP-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("park/restore timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w1a_g0603_readback_retries_tiled_game_only_once() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            for msg in [
                event("new", GAME, 1), event("focus", LAUNCHER_VIEW, 0),
                event("fullscreen_mode", GAME, 0), event("focus", GAME, 0),
            ] {
                send(&mut rig.compositor, WINDOW, &msg).await;
            }
            let tiled = split_tree(GAME, vec![]);
            for _ in 0..2 { tree(&mut rig.control, &tiled).await; }
            let repair = "[con_id=8 pid=313] border none, fullscreen enable";
            command(&mut rig.control, repair).await;
            // First valid ACK, but no fullscreen transition.
            tree(&mut rig.control, &tiled).await;
            command(&mut rig.control, repair).await;
            // Even if the second ACK has no effect, don't enter a repair loop.
            tree(&mut rig.control, &tiled).await;
            assert!(timeout(Duration::from_millis(100), rig.control.read_u8()).await.is_err());
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, false) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(3), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w1a_w1102_slow_scope_urgent_home_and_no_focused_node() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            park(&mut rig).await;
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            // The unique game window closed, but late Proton children keep
            // the launch alive past the old two-second limit. The scanout
            // watchdog emits one SEND_TICK at 2 s; no restore IPC is sent
            // until the cgroup eventually empties.
            exchange(&mut rig.control, 10, "aurora-repaint", &json!({"success": true})).await;
            assert!(timeout(Duration::from_millis(200), rig.control.read_u8()).await.is_err());
            rig.populated.store(0, Ordering::SeqCst);
            let mut stranded = parked_on("DSI-1");
            stranded["nodes"][1]["nodes"][0]["focused"] = json!(false);
            stranded["nodes"][1]["nodes"][1]["nodes"][0]["urgent"] = json!(true);
            restore_after(&mut rig, &stranded, "DSI-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(7), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_focused_window_on_home_is_never_replaced_or_restealed() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            park(&mut rig).await;
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            // The user is on another window on the home workspace: the first
            // restore attempt reads the tree and leaves everything alone.
            tree(&mut rig.control, &busy_tree()).await;
            tokio::time::sleep(Duration::from_millis(120)).await;
            // The user closes that window and is back on an empty workspace.
            send(&mut rig.compositor, WINDOW, &event("close", OTHER, 0)).await;
            restore_after(&mut rig, &parked_on("DSI-1"), "DSI-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("focus retention timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_live_dialog_holds_the_restore_until_the_scope_exits() {
        for urgent in [false, true] {
            let (mut rig, mut events, watch) = rig();
            let scenario = async {
                park(&mut rig).await;
                let mut urgency = event("urgent", LAUNCHER_VIEW, 0);
                urgency["container"]["urgent"] = json!(urgent);
                send(&mut rig.compositor, WINDOW, &urgency).await;
                send(&mut rig.compositor, WINDOW, &event("new", DIALOG, 0)).await;
                send(&mut rig.compositor, WINDOW, &event("focus", DIALOG, 0)).await;
                send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
                // An early GET_TREE would otherwise stay queued until we replied after exit.
                assert!(
                    timeout(Duration::from_millis(300), rig.control.read_u8()).await.is_err(),
                    "live dialog must prevent restore IPC (urgent={urgent})"
                );
                rig.populated.store(0, Ordering::SeqCst);
                send(&mut rig.compositor, WINDOW, &event("close", DIALOG, 0)).await;
                let mut parked = parked_on("DSI-1");
                let away = &mut parked["nodes"][1]["nodes"][1];
                away["urgent"] = json!(urgent);
                away["nodes"][0]["urgent"] = json!(urgent);
                restore_after(&mut rig, &parked, "DSI-1").await;
            };
            tokio::select! {
                state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
                done = timeout(Duration::from_secs(4), scenario) => done.expect("dialog wait timed out"),
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_user_on_another_workspace_gets_a_background_restore_without_a_focus_command() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            park(&mut rig).await;
            send(&mut rig.compositor, WINDOW, &event("focus", OTHER, 0)).await;
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            // The home workspace was destroyed while the user was on workspace
            // 2. Recreate it; only move + fullscreen (which does not focus a
            // non-active workspace) are issued.
            tree(&mut rig.control, &bg_tree()).await;
            tree(&mut rig.control, &bg_tree()).await;
            command(&mut rig.control, MOVE_CMD).await;
            tree(&mut rig.control, &bg_moved()).await;
            tree(&mut rig.control, &bg_moved()).await;
            command(&mut rig.control, FULL_CMD).await;
            tree(&mut rig.control, &bg_shown()).await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("background restore timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_dialog_focus_or_close_does_not_cancel_the_pending_park() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            send(&mut rig.compositor, WINDOW, &event("new", GAME, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 1)).await;
            send(&mut rig.compositor, WINDOW, &event("new", DIALOG, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("focus", DIALOG, 0)).await;
            // The dialog closes during the debounce window. Its Return
            // correction must not replace the structural park.
            send(&mut rig.compositor, WINDOW, &event("close", DIALOG, 0)).await;
            // The legacy close path reads the tree once before the park
            // timer fires; two views mean it neither restores nor fullscreens.
            tree(&mut rig.control, &split_tree(GAME, vec![])).await;
            tree(&mut rig.control, &split_tree(GAME, vec![])).await;
            tree(&mut rig.control, &split_tree(GAME, vec![])).await;
            command(&mut rig.control, PARK_CMD).await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("park with dialog timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_focused_dialog_is_kept_while_the_launcher_is_parked() {
        let (mut rig, mut events, watch) = rig();
        let scenario = async {
            send(&mut rig.compositor, WINDOW, &event("new", GAME, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 1)).await;
            send(&mut rig.compositor, WINDOW, &event("new", DIALOG, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("fullscreen_mode", GAME, 0)).await;
            send(&mut rig.compositor, WINDOW, &event("focus", DIALOG, 0)).await;
            let snapshot = split_tree(DIALOG, vec![floating(DIALOG.id, DIALOG.pid, true)]);
            tree(&mut rig.control, &snapshot).await;
            tree(&mut rig.control, &snapshot).await;
            command(&mut rig.control, PARK_CMD).await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(4), scenario) => done.expect("dialog park timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parked_lease_promotes_new_same_scope_child_and_rebinds_on_parent_close() {
        const CHILD: View = View { id: 12, pid: 314 };
        let (compositor, stream) = duplex(64 * 1024);
        let (control, commands) = duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let populated = Arc::new(AtomicU8::new(1));
        let mut watch = Watch::new(LAUNCHER, |pid| {
            matches!(pid, 313 | 314).then(|| Process {
                scope: "app.slice/app-aurora-game42-99.scope".into(),
                started: u64::from(pid),
                console: false,
            })
        });
        let state = populated.clone();
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, state.clone()))));
        let mut rig = Rig { compositor, control, populated };

        let parent_fs = json!({
            "id": GAME.id, "pid": GAME.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "parent-window", "focused": true, "visible": true,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 1, "window": null
        });
        let mut parent_lowered = parent_fs.clone();
        parent_lowered["fullscreen_mode"] = json!(0);
        parent_lowered["focused"] = json!(false);
        parent_lowered["visible"] = json!(false);

        let child_new = json!({
            "id": CHILD.id, "pid": CHILD.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "child-window", "focused": false, "visible": false,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null
        });
        let mut child_ready = child_new.clone();
        child_ready["visible"] = json!(true);
        child_ready["focused"] = json!(true);
        let mut child_fs = child_ready.clone();
        child_fs["fullscreen_mode"] = json!(1);

        let parked_ws = || {
            let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
            workspace(9, "9001", "DSI-1", false, vec![launcher], vec![])
        };
        let tree_with = |nodes: Vec<Value>| {
            let mut home_ws = workspace(3, "1", "DSI-1", false, nodes, vec![]);
            home_ws["layout"] = json!("stacked");
            root("DSI-1", "1", vec![home_ws, parked_ws()])
        };

        let scenario = async {
            // 1. Park Aurora Home onto workspace 9001 while parent window is active.
            park(&mut rig).await;
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_fs})).await;

            // 2. A real child window maps in the same launch scope while Home is parked.
            //    Watch lowers the fullscreen parent first, re-verifies GET_TREE, then promotes child.
            send(&mut rig.compositor, WINDOW, &json!({"change":"new","container":child_new})).await;
            let before_lower = tree_with(vec![parent_fs.clone(), child_new.clone()]);
            tree(&mut rig.control, &before_lower).await;
            tree(&mut rig.control, &before_lower).await;
            command(&mut rig.control, "[con_id=12 pid=314] border none, fullscreen enable").await;

            // Delayed fullscreen_mode=0 from the lowered parent must NOT trigger repromote or jitter.
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_lowered})).await;
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":child_fs})).await;

            // 3. Parent closes while child is still alive and fullscreen:
            //    Must rebind the parked lease to child (NOT restore Aurora Home!).
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            let child_only_fs = tree_with(vec![child_fs.clone()]);
            tree(&mut rig.control, &child_only_fs).await;
            assert!(
                timeout(Duration::from_millis(120), rig.control.read_u8()).await.is_err(),
                "closing parent while child is live must not restore Aurora Home"
            );

            // 4. Child closes and scope empties: Aurora Home restores cleanly from WS 9001.
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", CHILD, 0)).await;
            restore_after(&mut rig, &parked_on("DSI-1"), "DSI-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(5), scenario) => done.expect("parked child handoff timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn closing_promoted_child_returns_fullscreen_to_parent_then_aurora_on_last_exit() {
        const PARENT: View = View { id: 8, pid: 313 };
        const CHILD: View = View { id: 12, pid: 314 };
        let (mut compositor, stream) = duplex(64 * 1024);
        let (mut control, commands) = duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(LAUNCHER, |pid| {
            matches!(pid, 313 | 314).then(|| Process {
                scope: "app.slice/app-aurora-game42-99.scope".into(),
                started: u64::from(pid),
                console: false,
            })
        });

        let home_lowered = json!({
            "id": 7, "pid": LAUNCHER, "shell": "xdg_shell", "type": "con",
            "app_id": "SteamInRust", "focused": false, "visible": false,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null
        });
        let parent_fs = json!({
            "id": PARENT.id, "pid": PARENT.pid, "shell": "xwayland", "type": "con",
            "focused": true, "visible": true, "fullscreen_mode": 1, "window": 0x460001_u32,
            "window_properties": {"class": "steam_app_42", "window_type": "normal", "transient_for": null},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080}, "nodes": [], "floating_nodes": []
        });
        let mut parent_tiled = parent_fs.clone();
        parent_tiled["fullscreen_mode"] = json!(0);
        parent_tiled["focused"] = json!(false);
        parent_tiled["visible"] = json!(false);

        let child_new = json!({
            "id": CHILD.id, "pid": CHILD.pid, "shell": "xwayland", "type": "con",
            "focused": false, "visible": false, "fullscreen_mode": 0, "window": 0x460002_u32,
            "window_properties": {"class": "steam_app_42", "window_type": "normal", "transient_for": null},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080}, "nodes": [], "floating_nodes": []
        });
        let mut child_visible = child_new.clone();
        child_visible["visible"] = json!(true);
        child_visible["focused"] = json!(true);
        let mut child_fs = child_visible.clone();
        child_fs["fullscreen_mode"] = json!(1);

        let make_ws = |nodes: Vec<Value>| {
            let mut ws = workspace(3, "1", "DSI-1", false, nodes, vec![]);
            ws["layout"] = json!("stacked");
            ws
        };

        let scenario = async {
            // 1. Parent starts fullscreen.
            send(&mut compositor, WINDOW, &json!({"change":"new","container":parent_fs})).await;

            // 2. Same-scope child maps behind fullscreen parent: lowers parent, promotes child.
            send(&mut compositor, WINDOW, &json!({"change":"new","container":child_new})).await;
            let before_lower = make_ws(vec![home_lowered.clone(), parent_fs.clone(), child_new.clone()]);
            tree(&mut control, &before_lower).await;
            tree(&mut control, &before_lower).await;
            command(&mut control, "[con_id=12 pid=314] border none, fullscreen enable").await;

            // Delayed fullscreen_mode=0 from lowered parent causes zero ping-pong.
            send(&mut compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_tiled})).await;
            send(&mut compositor, WINDOW, &json!({"change":"fullscreen_mode","container":child_fs})).await;

            // 3. Child closes: parent smoothly returns to fullscreen; Home does NOT steal focus.
            send(&mut compositor, WINDOW, &event("close", CHILD, 0)).await;
            let mut parent_remaining = parent_tiled.clone();
            parent_remaining["visible"] = json!(true);
            parent_remaining["focused"] = json!(true);
            let after_child_close = make_ws(vec![home_lowered.clone(), parent_remaining]);
            // First GET_TREE is close-launcher-restore (sees parent still visible -> ineligible),
            // next two GET_TREEs are presentation double-check for promoting parent back.
            tree(&mut control, &after_child_close).await;
            tree(&mut control, &after_child_close).await;
            tree(&mut control, &after_child_close).await;
            command(&mut control, "[con_id=8 pid=313] border none, fullscreen enable").await;
            send(&mut compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_fs})).await;

            // 4. Parent (last real window in scope) closes: Aurora Home restores to fullscreen.
            send(&mut compositor, WINDOW, &event("close", PARENT, 0)).await;
            let mut home_only = home_lowered.clone();
            home_only["visible"] = json!(true);
            home_only["focused"] = json!(true);
            let sole_home = make_ws(vec![home_only]);
            tree(&mut control, &sole_home).await;
            command(&mut control, FULL_CMD).await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, false) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(5), scenario) => done.expect("multi-window close restore timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parked_lease_child_close_rebinds_and_restores_parent_then_final_parent_close_restores_home() {
        const CHILD: View = View { id: 12, pid: 314 };
        let (compositor, stream) = duplex(64 * 1024);
        let (control, commands) = duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let populated = Arc::new(AtomicU8::new(1));
        let mut watch = Watch::new(LAUNCHER, |pid| {
            matches!(pid, 313 | 314).then(|| Process {
                scope: "app.slice/app-aurora-game42-99.scope".into(),
                started: u64::from(pid),
                console: false,
            })
        });
        let state = populated.clone();
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, state.clone()))));
        let mut rig = Rig { compositor, control, populated };

        let parent_fs = json!({
            "id": GAME.id, "pid": GAME.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "parent-window", "focused": true, "visible": true,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 1, "window": null
        });
        let mut parent_lowered = parent_fs.clone();
        parent_lowered["fullscreen_mode"] = json!(0);
        parent_lowered["focused"] = json!(false);
        parent_lowered["visible"] = json!(false);

        // Late-size xdg_shell child maps with rect=null before Sway commits geometry.
        let child_unmeasured = json!({
            "id": CHILD.id, "pid": CHILD.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "child-window", "focused": false, "visible": false,
            "rect": null, "geometry": null,
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null
        });
        let mut child_measured = child_unmeasured.clone();
        child_measured["rect"] = json!({"x": 0, "y": 0, "width": 1920, "height": 1080});
        child_measured["geometry"] = json!({"width": 1920, "height": 1080});
        let mut child_ready = child_measured.clone();
        child_ready["visible"] = json!(true);
        child_ready["focused"] = json!(true);
        let mut child_fs = child_ready.clone();
        child_fs["fullscreen_mode"] = json!(1);

        let parked_ws = || {
            let launcher = view(7, 99, "SteamInRust", false, false, 0, 0);
            workspace(9, "9001", "DSI-1", false, vec![launcher], vec![])
        };
        let tree_with = |nodes: Vec<Value>| {
            let mut home_ws = workspace(3, "1", "DSI-1", false, nodes, vec![]);
            home_ws["layout"] = json!("stacked");
            root("DSI-1", "1", vec![home_ws, parked_ws()])
        };

        let scenario = async {
            // 1. Park Aurora Home on WS 9001 with parent W1 active.
            park(&mut rig).await;
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_fs})).await;

            // 2. Late-size xdg_shell child W2 maps with rect=null while Home is parked on WS 9001.
            //    Lowers fullscreen parent W1, double-checks GET_TREE, promotes W2, rebinds lease to W2.
            send(&mut rig.compositor, WINDOW, &json!({"change":"new","container":child_unmeasured})).await;
            let before_lower = tree_with(vec![parent_fs.clone(), child_measured.clone()]);
            tree(&mut rig.control, &before_lower).await;
            tree(&mut rig.control, &before_lower).await;
            command(&mut rig.control, "[con_id=12 pid=314] border none, fullscreen enable").await;

            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_lowered})).await;
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":child_fs})).await;

            // 3. Child W2 (now lease.pair.game()) closes while parent W1 is still alive:
            //    MUST rebind lease back to W1 and restore W1 fullscreen WITHOUT returning to Home!
            send(&mut rig.compositor, WINDOW, &event("close", CHILD, 0)).await;
            let mut parent_waiting = parent_lowered.clone();
            parent_waiting["visible"] = json!(true);
            parent_waiting["focused"] = json!(true);
            let after_child_close = tree_with(vec![parent_waiting]);
            tree(&mut rig.control, &after_child_close).await;
            tree(&mut rig.control, &after_child_close).await;
            command(&mut rig.control, "[con_id=8 pid=313] border none, fullscreen enable").await;
            send(&mut rig.compositor, WINDOW, &json!({"change":"fullscreen_mode","container":parent_fs})).await;

            // Ensure Home was NOT moved back while W1 is still running.
            assert!(
                timeout(Duration::from_millis(120), rig.control.read_u8()).await.is_err(),
                "closing child W2 while parent W1 remains must keep Home parked on WS 9001"
            );

            // 4. Final parent W1 closes and scope empties: Aurora Home restores cleanly from WS 9001.
            rig.populated.store(0, Ordering::SeqCst);
            send(&mut rig.compositor, WINDOW, &event("close", GAME, 0)).await;
            restore_after(&mut rig, &parked_on("DSI-1"), "DSI-1").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, true) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(5), scenario) => done.expect("parked child->parent->home handoff timed out"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn xdg_shell_late_size_zero_rect_promotes_on_first_measured_focus_ipc() {
        const PARENT: View = View { id: 8, pid: 313 };
        const CHILD: View = View { id: 12, pid: 314 };
        let (mut compositor, stream) = duplex(64 * 1024);
        let (mut control, commands) = duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(LAUNCHER, |pid| {
            matches!(pid, 313 | 314).then(|| Process {
                scope: "app.slice/app-aurora-game42-99.scope".into(),
                started: u64::from(pid),
                console: false,
            })
        });

        let home_lowered = json!({
            "id": 7, "pid": LAUNCHER, "shell": "xdg_shell", "type": "con",
            "app_id": "SteamInRust", "focused": false, "visible": false,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null
        });
        let parent_fs = json!({
            "id": PARENT.id, "pid": PARENT.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "parent-window", "focused": true, "visible": true, "fullscreen_mode": 1,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": [], "window": null
        });

        let child_zero = json!({
            "id": CHILD.id, "pid": CHILD.pid, "shell": "xdg_shell", "type": "con",
            "app_id": "child-window", "focused": false, "visible": false, "fullscreen_mode": 0,
            "rect": {"x": 0, "y": 0, "width": 0, "height": 0},
            "geometry": {"width": 0, "height": 0},
            "nodes": [], "floating_nodes": [], "window": null
        });
        let mut child_measured = child_zero.clone();
        child_measured["focused"] = json!(true);
        child_measured["rect"] = json!({"x": 0, "y": 0, "width": 1920, "height": 1080});
        child_measured["geometry"] = json!({"width": 1920, "height": 1080});

        let make_ws = |nodes: Vec<Value>| {
            let mut ws = workspace(3, "1", "DSI-1", false, nodes, vec![]);
            ws["layout"] = json!("stacked");
            ws
        };

        let scenario = async {
            send(&mut compositor, WINDOW, &json!({"change":"new","container":parent_fs})).await;

            // 1. xdg_shell child maps with 0x0 geometry; first GET_TREE is still 0x0 -> safely no-op.
            send(&mut compositor, WINDOW, &json!({"change":"new","container":child_zero})).await;
            let still_zero = make_ws(vec![home_lowered.clone(), parent_fs.clone(), child_zero.clone()]);
            tree(&mut control, &still_zero).await;

            // 2. Client commits buffer and Sway delivers measured geometry on focus:
            //    pending_size fires sized_event(), lowers parent, double-checks tree, promotes child!
            send(&mut compositor, WINDOW, &json!({"change":"focus","container":child_measured})).await;
            let mut parent_unfocused_fs = parent_fs.clone();
            parent_unfocused_fs["focused"] = json!(false);
            let before_lower = make_ws(vec![home_lowered.clone(), parent_unfocused_fs, child_measured.clone()]);
            tree(&mut control, &before_lower).await;
            tree(&mut control, &before_lower).await;
            command(&mut control, "[con_id=12 pid=314] border none, fullscreen enable").await;
        };
        tokio::select! {
            state = events.run_with(LAUNCHER, watch, false) => panic!("observer ended early: {state:?}"),
            done = timeout(Duration::from_secs(5), scenario) => done.expect("xdg_shell late-size IPC timed out"),
        }
    }
}

#[test]
fn a_late_console_does_not_change_an_intentionally_windowed_game() {
    let now = Instant::now();
    let mut watch = Watch::new(APP, process);
    watch.event(&event("new", MAIN, 0), now);
    watch.event(&event("fullscreen_mode", MAIN, 1), now);
    watch.event(&event("fullscreen_mode", MAIN, 0), now);
    let later = now + Duration::from_secs(70);
    assert_eq!(watch.event(&event("new", AUX, 0), later), None);
    assert_eq!(watch.event(&event("close", AUX, 0), later), None);
    watch.event(&event("fullscreen_mode", MAIN, 1), later);
    // A subsequent console affecting an actually fullscreen window is
    // a new interruption and may be repaired once.
    assert!(watch.event(&event("new", AUX, 0), later).is_some());
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn split_ipc_reads_survive_a_timer_and_a_late_dialog_cancels_the_switch() {
    use super::super::ipc::Events;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
        time::timeout,
    };
    fn packet(kind: u32, v: Value) -> Vec<u8> {
        let raw = serde_json::to_vec(&v).unwrap();
        [
            b"i3-ipc".as_slice(),
            &(raw.len() as u32).to_ne_bytes(),
            &kind.to_ne_bytes(),
            &raw,
        ]
        .concat()
    }
    async fn exchange(command: &mut UnixStream, kind: u32, want: &str, response: Value) {
        let mut header = [0u8; 14];
        command.read_exact(&mut header).await.unwrap();
        assert_eq!(&header[..6], b"i3-ipc");
        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, want.len());
        let mut body = vec![0u8; want.len()];
        command.read_exact(&mut body).await.unwrap();
        assert_eq!(body, want.as_bytes());
        command.write_all(&packet(kind, response)).await.unwrap();
    }
    const WINDOW: u32 = 0x80000003;
    for dialog in [false, true] {
        let (mut compositor, stream) = UnixStream::pair().unwrap();
        let (mut control, commands) = UnixStream::pair().unwrap();
        let mut events = Events::mock_connection(stream, commands);
        let scenario = async {
            for view in [MAIN, AUX] {
                compositor.write_all(&packet(WINDOW, event("new", view, 0))).await.unwrap();
            }
            let next = packet(WINDOW, event("title", AUX, 0));
            compositor.write_all(&next[..5]).await.unwrap();
            exchange(&mut control, 4, "", tree()).await;
            let mut snapshot = tree();
            if dialog {
                snapshot["floating_nodes"] = json!([{"pid":MAIN.pid,"type":"floating_con"}]);
            }
            exchange(&mut control, 4, "", snapshot).await;
            if !dialog {
                exchange(
                    &mut control,
                    0,
                    "[con_id=216 pid=201 tiling] fullscreen enable",
                    json!([{"success":true}]),
                )
                .await;
            }
            compositor.write_all(&next[5..]).await.unwrap();
            compositor.write_all(&packet(WINDOW, event("close", MAIN, 0))).await.unwrap();
            let mut sole = tree();
            sole["nodes"].as_array_mut().unwrap().truncate(1);
            sole["nodes"][0]["focused"] = json!(true);
            exchange(&mut control, 4, "", sole).await;
            exchange(
                &mut control,
                0,
                "[con_id=7 pid=57 tiling] fullscreen enable",
                json!([{"success":true}]),
            )
            .await;
        };
        tokio::select! {
            state=events.run_with(APP,Watch::new(APP,process),false)=>panic!("observer ended early: {state:?}"),
            done=timeout(Duration::from_secs(2),scenario)=>done.unwrap(),
        };
    }
}

#[test]
fn xwayland_proton_game_window_promotes_once_while_preserving_d04_and_multiwindow_launchers() {
    let now = Instant::now();
    let xw_event = |change: &str, v: View, mode: u8| {
        json!({"change":change,"container":{"id":v.id,"pid":v.pid,"shell":"xwayland","fullscreen_mode":mode}})
    };
    let launcher_node = json!({
        "pid": APP, "id": 7, "type": "con", "app_id": "SteamInRust",
        "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0
    });
    let game_node = |kind: &str, rect: (u32, u32), geom: (u32, u32)| {
        json!({
            "pid": MAIN.pid, "id": MAIN.id, "type": kind, "name": "Secret Legend",
            "shell": "xwayland", "focused": true, "visible": true, "fullscreen_mode": 0,
            "window_properties": {
                "title": "Secret Legend",
                "class": "steam_app_42",
                "instance": "steam_app_42",
                "transient_for": null,
                "window_role": "",
                "window_type": "normal"
            },
            "rect": {"width": rect.0, "height": rect.1},
            "geometry": {"width": geom.0, "height": geom.1}
        })
    };

    // 1. Fixed-size floating_con 1920x1080 Wine/Unity window promotes once.
    let mut watch = Watch::new(APP, process);
    let why = watch.event(&xw_event("new", MAIN, 0), now).unwrap();
    assert_eq!(why, Reason::PromoteGameFullscreen { game: MAIN });
    let floating_tree = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [launcher_node.clone()],
        "floating_nodes": [game_node("floating_con", (1920, 1080), (1920, 1080))]
    });
    assert_eq!(watch.select(&floating_tree, why, now), Some(MAIN));

    // Tiled window with a ~24px titlebar (1920x1056) also qualifies.
    let titled_tree = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [launcher_node.clone(), game_node("con", (1920, 1056), (1920, 1056))],
        "floating_nodes": []
    });
    assert_eq!(watch.select(&titled_tree, why, now), Some(MAIN));

    // D04: 1x1 placeholder is NEVER promoted even with 1920x1080 rect.
    let d04_placeholder = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [launcher_node.clone(), game_node("con", (1920, 1080), (1, 1))],
        "floating_nodes": []
    });
    assert_eq!(watch.select(&d04_placeholder, why, now), None);

    // Small launcher window (800x600) is NEVER promoted.
    let small_launcher = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [launcher_node.clone()],
        "floating_nodes": [game_node("floating_con", (800, 600), (800, 600))]
    });
    assert_eq!(watch.select(&small_launcher, why, now), None);

    // Multi-window launcher (extra dialog / second window) is NEVER promoted.
    let multi_window = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [launcher_node.clone(), game_node("con", (1920, 1080), (1920, 1080))],
        "floating_nodes": [{"pid": MAIN.pid, "id": 300, "type": "floating_con", "focused": false}]
    });
    assert_eq!(watch.select(&multi_window, why, now), None);

    // Consuming promotion prevents re-promotion on subsequent floating events.
    watch.consume(why);
    assert_eq!(watch.select(&floating_tree, why, now), None);
    assert_eq!(watch.event(&xw_event("floating", MAIN, 0), now), None);

    // Console helper (conhost.exe) never triggers XwaylandGame promotion.
    let mut console_watch = Watch::new(APP, process);
    assert_eq!(console_watch.event(&xw_event("new", AUX, 0), now), None);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn xwayland_game_ipc_issues_border_none_and_fullscreen_enable() {
    use super::super::ipc::Events;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
        time::timeout,
    };
    fn packet(kind: u32, v: Value) -> Vec<u8> {
        let raw = serde_json::to_vec(&v).unwrap();
        [
            b"i3-ipc".as_slice(),
            &(raw.len() as u32).to_ne_bytes(),
            &kind.to_ne_bytes(),
            &raw,
        ]
        .concat()
    }
    async fn exchange(command: &mut UnixStream, kind: u32, want: &str, response: Value) {
        let mut header = [0u8; 14];
        command.read_exact(&mut header).await.unwrap();
        assert_eq!(&header[..6], b"i3-ipc");
        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, want.len());
        let mut body = vec![0u8; want.len()];
        command.read_exact(&mut body).await.unwrap();
        assert_eq!(body, want.as_bytes());
        command.write_all(&packet(kind, response)).await.unwrap();
    }
    const WINDOW: u32 = 0x80000003;
    let (mut compositor, stream) = UnixStream::pair().unwrap();
    let (mut control, commands) = UnixStream::pair().unwrap();
    let mut events = Events::mock_connection(stream, commands);
    let floating_tree = json!({
        "type": "workspace", "output": "DSI-1", "rect": {"width": 1920, "height": 1080},
        "nodes": [{
            "pid": APP, "id": 7, "type": "con", "app_id": "SteamInRust",
            "shell": "xdg_shell", "focused": false, "visible": true, "fullscreen_mode": 0
        }],
        "floating_nodes": [{
            "pid": MAIN.pid, "id": MAIN.id, "type": "floating_con", "name": "Secret Legend",
            "shell": "xwayland", "focused": true, "visible": true, "fullscreen_mode": 0,
            "window_properties": {
                "title": "Secret Legend",
                "class": "steam_app_42",
                "instance": "steam_app_42",
                "transient_for": null,
                "window_type": "normal"
            },
            "rect": {"width": 1920, "height": 1080},
            "geometry": {"width": 1920, "height": 1080}
        }]
    });
    let scenario = async {
        compositor
            .write_all(&packet(
                WINDOW,
                json!({"change":"new","container":{"id":MAIN.id,"pid":MAIN.pid,"shell":"xwayland","fullscreen_mode":0}}),
            ))
            .await
            .unwrap();
        exchange(&mut control, 4, "", floating_tree.clone()).await;
        exchange(&mut control, 4, "", floating_tree).await;
        exchange(
            &mut control,
            0,
            "[con_id=216 pid=201] border none, fullscreen enable",
            json!([{"success":true}]),
        )
        .await;
    };
    tokio::select! {
        state = events.run_with(APP, Watch::new(APP, process), false) => panic!("observer ended early: {state:?}"),
        done = timeout(Duration::from_secs(2), scenario) => done.unwrap(),
    }
}

#[test]
fn w1a_g0603_reconnect_preserves_verified_half_screen_game_with_normal_x11_role() {
    let now = Instant::now();
    let generation = std::cell::Cell::new(44u64);
    let mut watch = Watch::new(APP, |pid| {
        (pid == MAIN.pid).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", generation.get()))
    });
    let mut game_ws = tree();
    game_ws["nodes"].as_array_mut().unwrap().pop();
    game_ws["nodes"][1]["focused"] = json!(true);
    game_ws["nodes"][1]["window_properties"]["window_role"] = json!("main-game-window");
    game_ws["nodes"][1]["fullscreen_mode"] = json!(1);
    let foreign = json!({"type":"workspace","output":"DSI-1","nodes":[
        {"type":"con","id":400,"pid":600,"shell":"xdg_shell"},
        {"type":"con","id":401,"pid":601,"shell":"xdg_shell"},
        {"type":"con","id":402,"pid":602,"shell":"xdg_shell"},
        {"type":"con","id":403,"pid":603,"shell":"xdg_shell"}
    ]});
    let mut scene = json!({"type":"root", "nodes":[foreign, game_ws]});
    watch.seed_reconnect(&scene, now);
    assert!(watch.mapped[&MAIN.id].ever_fullscreen);
    scene["nodes"][1]["nodes"][1]["fullscreen_mode"] = json!(0);
    scene["nodes"][1]["nodes"][1]["focused"] = json!(false);
    scene["nodes"][1]["nodes"][0]["fullscreen_mode"] = json!(1);
    scene["nodes"][1]["nodes"][0]["focused"] = json!(true);
    // Reconnect while tiled: don't erase real history for the very same owner.
    watch.seed_reconnect(&scene, now);
    let why = watch.event(&event("focus", MAIN, 0), now).unwrap();
    scene["nodes"][1]["nodes"][0]["focused"] = json!(false);
    scene["nodes"][1]["nodes"][1]["focused"] = json!(true);
    assert_eq!(watch.select(&scene, why, now), Some(MAIN));

    scene["nodes"][1]["nodes"][1]["window_properties"]["transient_for"] = json!(77);
    assert_eq!(watch.select(&scene, why, now), None);
    scene["nodes"][1]["nodes"][1]["window_properties"]["transient_for"] = Value::Null;
    generation.set(45); // reused PID/container must not inherit old fullscreen
    watch.seed_reconnect(&scene, now);
    assert!(!watch.mapped[&MAIN.id].ever_fullscreen);
    assert_eq!(watch.select(&scene, why, now), None);
}

#[test]
fn refocusing_a_previously_fullscreen_game_from_aurora_restores_fullscreen() {
    let now = Instant::now();
    let launcher = View { id: 7, pid: APP };
    let mut watch = Watch::new(APP, process);
    watch.event(&event("new", MAIN, 0), now);
    watch.event(&event("fullscreen_mode", MAIN, 1), now);

    // User switches focus to Aurora; Sway exits fullscreen and tiles both half-screen.
    assert_eq!(watch.event(&event("focus", launcher, 0), now), None);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 0), now), None);

    // User switches focus back to the game: RefocusGame must trigger.
    let why = watch.event(&event("focus", MAIN, 0), now).unwrap();
    assert_eq!(why, Reason::RefocusGame { game: MAIN });

    // Half-screen tiled tree (960x1080 each) qualifies for fullscreen restore.
    let mut half_screen = tree();
    half_screen["nodes"].as_array_mut().unwrap().pop(); // remove AUX
    half_screen["nodes"][1]["focused"] = json!(true);
    half_screen["nodes"][1]["geometry"] = json!({"width": 960, "height": 1080});
    half_screen["nodes"][1]["rect"] = json!({"width": 960, "height": 1080});
    assert_eq!(watch.select(&half_screen, why, now), Some(MAIN));

    // Works for native Wayland games as well as XWayland games.
    let mut wayland_half = half_screen.clone();
    wayland_half["nodes"][1]["shell"] = json!("xdg_shell");
    wayland_half["nodes"][1]["window_properties"] = Value::Null;
    assert_eq!(watch.select(&wayland_half, why, now), Some(MAIN));

    // Never promotes when focus is still on Aurora or game is already fullscreen.
    let mut launcher_focused = half_screen.clone();
    launcher_focused["nodes"][0]["focused"] = json!(true);
    launcher_focused["nodes"][1]["focused"] = json!(false);
    assert_eq!(watch.select(&launcher_focused, why, now), None);

    let mut already_fs = half_screen.clone();
    already_fs["nodes"][1]["fullscreen_mode"] = json!(1);
    assert_eq!(watch.select(&already_fs, why, now), None);

    // A game that was never fullscreen does not auto-fullscreen on focus switch.
    let mut windowed = Watch::new(APP, process);
    windowed.event(&event("new", MAIN, 0), now);
    windowed.event(&event("focus", launcher, 0), now);
    assert_eq!(windowed.event(&event("focus", MAIN, 0), now), None);
}

#[test]
fn w9a_owned_native_and_xwayland_launchers_grow_or_give_way_to_a_main() {
    use SurfaceRole::{Launcher, Main};
    const HOME: u32 = 1_384_591;
    const GAME: u32 = 1_479_192;
    for (app, shell, label) in [(210970, "xdg_shell", "The Witness"),
                                (551730, "xwayland", "Toukiden 2"), (590380, "xdg_shell", "Into the Breach")] {
        let unit = format!("app.slice/app-aurora-game{app}-{HOME}.scope");
        let group = format!("0::/{unit}/pressure-vessel/bwrap/Proton");
        assert_eq!(launch_scope(&group, HOME), Some(unit.as_str()));
        assert!(launch_scope(&group, HOME + 1).is_none());
        let generation = std::cell::Cell::new(10);
        let mut watch = Watch::new(HOME, |pid| (pid == GAME || pid == GAME + 1).then(||
            Process { scope: launch_scope(&group, HOME).unwrap().into(), started: generation.get(),
                      console: pid == GAME + 1 }));
        let home = json!({"id":5,"pid":HOME,"type":"con","app_id":"SteamInRust","shell":"xdg_shell",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let mut small = json!({"id":9,"pid":GAME,"type":"floating_con","name":label,"shell":shell,
            "app_id":null,"floating":"user_on","marks":["proton-game"],"fullscreen_mode":0,
            "focused":false,"visible":false,"rect":{"x":788,"y":354,"width":344,"height":372}});
        if shell == "xdg_shell" {
            small["app_id"] = if app == 590380 { json!("FEX") } else { json!(format!("steam_app_{app}")) };
        } else {
            small["window_properties"] = json!({"class":format!("steam_app_{app}"),"window_type":"normal"});
        }
        let small_v = View::from(&small).unwrap();
        let mut main = small.clone();
        main["id"] = json!(10);
        main["rect"] = json!({"x":0,"y":0,"width":1920,"height":1080});
        main["floating"] = json!("auto_on");
        let main_v = View::from(&main).unwrap();
        let mut placeholder = small.clone();
        placeholder["id"] = json!(20);
        placeholder["rect"] = json!({"width":1,"height":1});
        let mut console = small.clone();
        console["id"] = json!(21);
        console["pid"] = json!(GAME+1);
        let event = |change: &str, node: &Value| json!({"change":change,"container":node});
        let ws = |nodes: Vec<Value>| json!({"type":"workspace","output":"DSI-1",
            "nodes":[home.clone()],"floating_nodes":nodes});
        let now = Instant::now();
        for ignored in [&placeholder, &console] {
            assert_eq!(watch.event(&event("new", ignored), now), None);
        }
        let reveal = watch.event(&event("new", &small), now).unwrap();
        assert_eq!(reveal, Launcher.reason(small_v));
        let mut inert = placeholder.clone();
        inert["pid"] = json!(401);
        inert["id"] = json!(22);
        let tree = ws(vec![placeholder.clone(), small.clone(), console.clone(), inert]);
        let plan = watch.presentation(&tree, reveal).unwrap();
        assert_eq!(plan.home, Some(View { id: 5, pid: HOME }));
        assert!(plan.lower_home);
        assert!(plan.lower_siblings.is_empty());
        generation.set(11);
        assert!(watch.presentation(&tree, reveal).is_none()); // same PID, recycled process
        generation.set(10);
        watch.consume(reveal);
        assert_eq!(watch.event(&event("title", &small), now), None);
        let promote = watch.event(&event("new", &main), now).unwrap();
        let scene = ws(vec![small.clone(), placeholder.clone(), main.clone(), console.clone()]);
        assert_eq!(promote, Main.reason(main_v));
        assert_eq!(watch.select(&scene, promote, now), Some(main_v));
        watch.consume(promote);
        let back = watch.event(&event("close", &main), now).unwrap();
        assert_eq!(back, Launcher.reason(small_v));
        assert_eq!(watch.select(&tree, back, now), Some(small_v));
        watch.consume(back);
        let mut grown = main.clone();
        grown["id"] = json!(9);
        grown["geometry"] = small["rect"].clone(); // delayed client geometry
        assert_eq!(watch.event(&event("floating", &grown), now), Some(Main.reason(small_v)));
        assert_eq!(watch.event(&event("close", &grown), now), None);
        assert!(watch.ignorable_companion(&console) && watch.ignorable_companion(&placeholder));
        assert!(!watch.has_real_game_windows());
    }
}

#[test]
fn w9a_same_label_never_authorizes_a_foreign_or_mismatched_launch() {
    let native = json!({"type":"floating_con","shell":"xdg_shell","app_id":"steam_app_210970",
        "id":9,"pid":201,"fullscreen_mode":0,"rect":{"width":400,"height":400}});
    let event = json!({"change":"new","container":native});
    let now = Instant::now();
    for scope in ["", "app.slice/app-aurora-game210970-58.scope", "app.slice/app-aurora-game551730-57.scope"] {
        let mut watch = Watch::new(APP, |_| Some(Process::test_game(scope, 11)));
        assert!(watch.event(&event, now).is_none());
    }
    assert_eq!(steam_app_id(&native), Some(210970));
    assert_eq!(steam_app_id(&json!({"shell":"xwayland","window_properties":{"class":"steam_app_551730"}})), Some(551730));
    assert_eq!(steam_app_id(&json!({"shell":"xdg_shell","app_id":"steam_app_4294967296"})), None);
}

// Reproduce a client-initiated exit rather than a user returning from Home.
// Time advances in the synthetic event stream; these tests do not sleep.
mod self_unset {
    use super::*;

    fn tracked(now: Instant) -> (Watch<impl Fn(u32) -> Option<Process>>, Value) {
        let mut watch = Watch::new(APP, |pid| (pid == MAIN.pid).then(|| Process {
            scope: format!("app.slice/app-aurora-game70300-{APP}.scope"),
            started: 9,
            console: false,
        }));
        let tile = json!({"id":MAIN.id,"pid":MAIN.pid,"shell":"xwayland","type":"con",
            "window_properties":{"class":"steam_app_70300","window_type":"normal","transient_for":null},
            "floating":"auto_off","focused":true,"visible":true,"fullscreen_mode":0,
            "rect":{"x":960,"y":0,"width":960,"height":1080},
            "geometry":{"width":1920,"height":1080}});
        let first = watch.event(&json!({"change":"new","container":tile}), now).unwrap();
        assert_eq!(first, Reason::PromoteGameFullscreen { game: MAIN });
        watch.consume(first);
        set_fullscreen(&mut watch, &tile, now);
        (watch, tile)
    }

    fn set_fullscreen<F: Fn(u32) -> Option<Process>>(w: &mut Watch<F>, tile: &Value, now: Instant) {
        let mut full = tile.clone();
        full["fullscreen_mode"] = json!(1);
        assert_eq!(w.event(&json!({"change":"fullscreen_mode","container":full}), now), None);
    }

    fn leave(tile: &Value) -> Value {
        json!({"change":"fullscreen_mode","container":tile})
    }

    fn split(tile: &Value) -> Value {
        let home = json!({"id":7,"pid":APP,"shell":"xdg_shell","app_id":"SteamInRust","type":"con",
            "focused":false,"visible":true,"fullscreen_mode":0,"rect":{"x":0,"y":0,"width":960,"height":1080}});
        json!({"type":"workspace","output":"DSI-1","rect":{"width":1920,"height":1080},
            "nodes":[home,tile],"floating_nodes":[]})
    }

    #[test]
    fn vvvvvv_five_seconds_after_first_fullscreen_repromotes_a_focused_half_screen_tile() {
        let now = Instant::now();
        let (mut w, tile) = tracked(now);
        let later = now + Duration::from_secs(5);
        let why = w.event(&leave(&tile), later).unwrap();
        assert_eq!(why, Reason::PromoteGameFullscreen { game: MAIN });
        assert_eq!(w.select(&split(&tile), why, later), Some(MAIN));
        assert_eq!(w.event(&leave(&tile), later), None, "duplicate zero is not another edge");
        assert_eq!(w.mapped[&MAIN.id].repromote_count, 1);
        for changed in [
            ("type", json!("floating_con")), ("floating", json!("auto_on")),
            ("floating", json!("user_on")), ("focused", json!(false))
        ] {
            let mut changed_tile = tile.clone();
            changed_tile[changed.0] = changed.1;
            assert_eq!(w.select(&split(&changed_tile), why, later), None, "{}", changed.0);
        }
    }

    #[test]
    fn self_unset_budget_survives_acknowledgments_and_event_socket_reconnect() {
        let now = Instant::now();
        let (mut w, tile) = tracked(now);
        for n in 1..=MAX_SELF_UNSET_REPROMOTES {
            let why = w.event(&leave(&tile), now).unwrap();
            assert_eq!(w.select(&split(&tile), why, now), Some(MAIN));
            w.consume(why);
            set_fullscreen(&mut w, &tile, now);
            assert_eq!(w.mapped[&MAIN.id].repromote_count, n);
        }
        let mut full = tile.clone();
        full["fullscreen_mode"] = json!(1);
        w.seed_reconnect(&split(&full), now);
        assert_eq!(w.event(&leave(&tile), now), None);
        assert_eq!(w.mapped[&MAIN.id].repromote_count, MAX_SELF_UNSET_REPROMOTES);
    }

    #[test]
    fn restore_home_revokes_a_pending_self_unset_and_never_repromotes() {
        let now = Instant::now();
        let (mut w, tile) = tracked(now);
        let stale = w.event(&leave(&tile), now).unwrap();
        let home = event("focus", View { id: 7, pid: APP }, 0);
        w.event(&home, now);
        assert_eq!(w.select(&split(&tile), stale, now), None);

        let (mut w, tile) = tracked(now);
        w.event(&home, now);
        assert_eq!(w.event(&leave(&tile), now), None);
        assert_eq!(w.mapped[&MAIN.id].repromote_count, 0);
    }

    #[test]
    fn floating_windows_never_spend_the_self_unset_budget() {
        let now = Instant::now();
        for (kind, floating, wh) in [
            ("floating_con", "user_on", (344, 372)), // The Witness setup-window shape
            ("floating_con", "auto_off", (1920, 1080)),
            ("con", "auto_on", (1920, 1080)),
            ("con", "user_on", (1920, 1080)),
        ] {
            let (mut w, mut tile) = tracked(now);
            tile["type"] = json!(kind);
            tile["floating"] = json!(floating);
            tile["rect"] = json!({"width":wh.0,"height":wh.1});
            tile["geometry"] = tile["rect"].clone();
            assert_ne!(w.event(&leave(&tile), now), Some(Reason::PromoteGameFullscreen { game: MAIN }));
            assert_eq!(w.mapped[&MAIN.id].repromote_count, 0);
        }
    }
}

mod multi_window_promotion {
    use super::*;

    const HOME: View = View { id: 7, pid: APP };
    const PARENT: View = View { id: 216, pid: 201 };
    const CHILD: View = View { id: 220, pid: 202 };
    const SIBLING_DIALOG: View = View { id: 221, pid: 202 };
    const FOREIGN: View = View { id: 900, pid: 901 };

    fn same_scope_process(pid: u32) -> Option<Process> {
        match pid {
            201 | 202 => Some(Process {
                scope: format!("app.slice/app-aurora-game42-{APP}.scope"),
                started: u64::from(pid) * 10,
                console: false,
            }),
            203 => Some(Process {
                scope: format!("app.slice/app-aurora-game42-{APP}.scope"),
                started: 2030,
                console: true,
            }),
            901 => Some(Process {
                scope: format!("app.slice/app-aurora-game99-{APP}.scope"),
                started: 9010,
                console: false,
            }),
            _ => None,
        }
    }

    fn home_node(fs: u8, focused: bool) -> Value {
        json!({
            "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
            "app_id": "SteamInRust", "focused": focused, "visible": !focused || fs == 1,
            "fullscreen_mode": fs, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
        })
    }

    fn win(v: View, shell: &str, kind: &str, fs: u8, focused: bool, visible: bool, wh: (u32, u32)) -> Value {
        let mut node = json!({
            "id": v.id, "pid": v.pid, "type": kind, "shell": shell,
            "focused": focused, "visible": visible, "fullscreen_mode": fs,
            "rect": {"x": 0, "y": 0, "width": wh.0, "height": wh.1},
            "geometry": {"width": wh.0, "height": wh.1}
        });
        if shell == "xwayland" {
            node["window"] = json!(0x460000_u32 + v.id as u32);
            node["window_properties"] = json!({
                "class": "steam_app_42", "window_type": "normal", "transient_for": null
            });
        } else {
            node["app_id"] = json!("generic-surface");
        }
        node
    }

    #[test]
    fn same_scope_child_window_lowers_fullscreen_parent_and_promotes_fullscreen() {
        let now = Instant::now();
        for shell in ["xdg_shell", "xwayland"] {
            let mut watch = Watch::new(APP, same_scope_process);
            let parent_fs = win(PARENT, shell, "con", 1, true, true, (1920, 1080));
            assert_eq!(watch.event(&json!({"change": "new", "container": parent_fs}), now), None);

            // Unmeasured child (rect=null or 0x0) tracks pending_size identically for
            // BOTH xdg_shell and xwayland: emits tentative PromoteGameFullscreen on
            // new (verified against fresh GET_TREE) AND promotes on first real geometry
            // if the initial tree was still unmeasured.
            for empty_rect in [Value::Null, json!({"width": 0, "height": 0})] {
                let mut w = Watch::new(APP, same_scope_process);
                assert_eq!(w.event(&json!({"change": "new", "container": parent_fs}), now), None);
                let mut unmeasured = win(CHILD, shell, "con", 0, false, false, (1920, 1080));
                unmeasured["rect"] = empty_rect.clone();
                unmeasured["geometry"] = empty_rect.clone();
                let on_new = w.event(&json!({"change": "new", "container": unmeasured}), now);
                assert_eq!(
                    on_new,
                    Some(Reason::PromoteGameFullscreen { game: CHILD }),
                    "both xdg_shell and xwayland must track pending_size identically ({shell})"
                );
                // Unmeasured tree must NOT pass presentation yet.
                let unmeasured_tree = json!({
                    "type": "workspace", "output": "DSI-1", "layout": "stacked",
                    "rect": {"width": 1920, "height": 1080},
                    "nodes": [home_node(0, false), parent_fs.clone(), unmeasured.clone()],
                    "floating_nodes": []
                });
                assert_eq!(w.presentation(&unmeasured_tree, on_new.unwrap()), None, "{shell}");

                // Late measured geometry on focus clears pending_size and promotes cleanly.
                let measured = win(CHILD, shell, "con", 0, true, false, (1920, 1080));
                let promoted = w.event(&json!({"change": "focus", "container": measured}), now);
                assert_eq!(promoted, Some(Reason::PromoteGameFullscreen { game: CHILD }), "{shell}");

                // Even when child is temporarily invisible behind fullscreen parent,
                // presentation succeeds and schedules lowering the fullscreen parent first.
                let mut parent_unfocused_fs = parent_fs.clone();
                parent_unfocused_fs["focused"] = json!(false);
                let tree = json!({
                    "type": "workspace", "output": "DSI-1", "layout": "stacked",
                    "rect": {"width": 1920, "height": 1080},
                    "nodes": [home_node(0, false), parent_unfocused_fs.clone(), measured.clone()],
                    "floating_nodes": []
                });
                let plan = w.presentation(&tree, promoted.unwrap()).expect(shell);
                assert_eq!(plan.home, Some(HOME));
                assert!(!plan.lower_home);
                assert_eq!(plan.lower_siblings, vec![PARENT]);
                assert_eq!(plan.target, CHILD);

                // Also succeeds when Aurora Home is parked on another workspace (home = None).
                let parked_tree = json!({
                    "type": "workspace", "output": "DSI-1", "layout": "stacked",
                    "rect": {"width": 1920, "height": 1080},
                    "nodes": [parent_unfocused_fs, measured],
                    "floating_nodes": []
                });
                let parked_plan = w.presentation(&parked_tree, promoted.unwrap()).expect(shell);
                assert_eq!(parked_plan.home, None);
                assert!(!parked_plan.lower_home);
                assert_eq!(parked_plan.lower_siblings, vec![PARENT]);
                assert_eq!(parked_plan.target, CHILD);
            }

            // Direct measured map also promotes immediately and marks parent for lowering.
            let child_measured = win(CHILD, shell, "con", 0, false, false, (1920, 1080));
            let reason = watch.event(&json!({"change": "new", "container": child_measured}), now).unwrap();
            assert_eq!(reason, Reason::PromoteGameFullscreen { game: CHILD });
            let tree = json!({
                "type": "workspace", "output": "DSI-1", "layout": "stacked",
                "rect": {"width": 1920, "height": 1080},
                "nodes": [home_node(0, false), parent_fs, child_measured],
                "floating_nodes": []
            });
            let plan = watch.presentation(&tree, reason).expect(shell);
            assert_eq!(plan.lower_siblings, vec![PARENT]);
            assert_eq!(plan.target, CHILD);
        }
    }

    #[test]
    fn same_scope_dialog_companion_does_not_veto_child_promotion() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, same_scope_process);
        let parent_tiled = win(PARENT, "xwayland", "con", 0, false, true, (1920, 1080));
        assert_eq!(
            watch.event(&json!({"change": "new", "container": parent_tiled}), now),
            Some(Reason::PromoteGameFullscreen { game: PARENT })
        );
        watch.consume(Reason::PromoteGameFullscreen { game: PARENT });

        // Same-scope transient dialog, splash, <44px helper, and console companion.
        let mut dialog = win(SIBLING_DIALOG, "xwayland", "floating_con", 0, false, true, (420, 260));
        dialog["window_properties"]["window_type"] = json!("dialog");
        dialog["window_properties"]["transient_for"] = json!(PARENT.id);
        let mut tiny_helper = win(View { id: 222, pid: 202 }, "xwayland", "floating_con", 0, false, true, (32, 32));
        tiny_helper["floating"] = json!("user_on");
        let console = win(View { id: 223, pid: 203 }, "xwayland", "con", 0, false, false, (640, 400));

        assert_eq!(watch.event(&json!({"change": "new", "container": dialog}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": tiny_helper}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": console}), now), None);

        // Child window maps as Main alongside dialog + helper + console + parent: MUST promote!
        let child = win(CHILD, "xwayland", "con", 0, true, true, (1920, 1080));
        let why = watch.event(&json!({"change": "new", "container": child}), now).unwrap();
        assert_eq!(why, Reason::PromoteGameFullscreen { game: CHILD });
        let scene = json!({
            "type": "workspace", "output": "DSI-1", "layout": "stacked",
            "rect": {"width": 1920, "height": 1080},
            "nodes": [home_node(0, false), parent_tiled.clone(), console.clone(), child.clone()],
            "floating_nodes": [dialog.clone(), tiny_helper.clone()]
        });
        assert_eq!(watch.presentation(&scene, why).map(|p| p.target), Some(CHILD));

        // Even a small floating same-scope Launcher co-resident alongside a Main parent is NOT vetoed.
        let mut small_launcher = win(View { id: 224, pid: 202 }, "xdg_shell", "floating_con", 0, true, true, (400, 320));
        small_launcher["floating"] = json!("user_on");
        let reveal = watch.event(&json!({"change": "new", "container": small_launcher}), now).unwrap();
        assert_eq!(reveal, Reason::RevealGameWindow { game: View { id: 224, pid: 202 } });
        let with_launcher = json!({
            "type": "workspace", "output": "DSI-1", "layout": "stacked",
            "rect": {"width": 1920, "height": 1080},
            "nodes": [home_node(0, false), parent_tiled.clone()],
            "floating_nodes": [small_launcher, dialog]
        });
        assert_eq!(watch.presentation(&with_launcher, reveal).map(|p| p.target), Some(View { id: 224, pid: 202 }));

        // A foreign-scope co-resident MUST STILL veto promotion!
        let foreign = win(FOREIGN, "xdg_shell", "con", 0, false, true, (1920, 1080));
        let mut with_foreign = scene.clone();
        with_foreign["nodes"].as_array_mut().unwrap().push(foreign);
        assert_eq!(watch.presentation(&with_foreign, why), None);

        // RefocusGame from Home back to child tolerates same-scope tiled Main parent sibling.
        let mut fs_child = child.clone();
        fs_child["fullscreen_mode"] = json!(1);
        watch.event(&json!({"change": "fullscreen_mode", "container": fs_child}), now);
        watch.event(&json!({"change": "focus", "container": home_node(0, true)}), now);
        let refocus = watch.event(&json!({"change": "focus", "container": child}), now).unwrap();
        assert_eq!(refocus, Reason::RefocusGame { game: CHILD });
        let refocus_scene = json!({
            "type": "workspace", "output": "DSI-1", "layout": "stacked",
            "rect": {"width": 1920, "height": 1080},
            "nodes": [home_node(0, false), parent_tiled, child],
            "floating_nodes": []
        });
        assert_eq!(watch.select(&refocus_scene, refocus, now), Some(CHILD));
    }

    #[test]
    fn focus_jitter_and_popup_dialogs_stay_bounded_and_unfullscreened() {
        let now = Instant::now();
        let mut watch = Watch::new(APP, same_scope_process);
        let parent_fs = win(PARENT, "xdg_shell", "con", 1, true, true, (1920, 1080));
        assert_eq!(watch.event(&json!({"change": "new", "container": parent_fs}), now), None);

        // 1. Transient popups, dialogs, splashes, utilities, notifications, 1x1, <44px,
        //    small floating (<960x540 or portrait), console, and foreign scopes NEVER fullscreen.
        let mut transient = win(View { id: 301, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1280, 720));
        transient["window_properties"]["transient_for"] = json!(PARENT.id);
        let mut dialog = win(View { id: 302, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1280, 720));
        dialog["window_properties"]["window_type"] = json!("dialog");
        let mut splash = win(View { id: 303, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1280, 720));
        splash["window_properties"]["window_type"] = json!("splash");
        let mut utility = win(View { id: 304, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1280, 720));
        utility["window_properties"]["window_type"] = json!("utility");
        let mut notif = win(View { id: 305, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1280, 720));
        notif["window_properties"]["window_type"] = json!("notification");
        let one_by_one = win(View { id: 306, pid: 202 }, "xwayland", "floating_con", 0, true, true, (1, 1));
        let tiny = win(View { id: 307, pid: 202 }, "xdg_shell", "floating_con", 0, true, true, (40, 40));
        let console = win(View { id: 308, pid: 203 }, "xwayland", "con", 0, true, true, (640, 400));

        for rejected in [&transient, &dialog, &splash, &utility, &notif, &one_by_one, &tiny, &console] {
            assert_eq!(watch.event(&json!({"change": "new", "container": rejected}), now), None, "{rejected}");
            assert_eq!(watch.event(&json!({"change": "focus", "container": rejected}), now), None, "{rejected}");
        }

        // Small floating / portrait windows only reveal (NEVER fullscreen).
        let small_float = win(View { id: 309, pid: 202 }, "xdg_shell", "floating_con", 0, true, true, (800, 500));
        let portrait_float = win(View { id: 310, pid: 202 }, "xdg_shell", "floating_con", 0, true, true, (600, 900));
        for small in [&small_float, &portrait_float] {
            let why = watch.event(&json!({"change": "new", "container": small}), now).unwrap();
            assert!(matches!(why, Reason::RevealGameWindow { .. }), "must not fullscreen small/portrait: {why:?}");
        }

        // 2. Focus transfer between parent and child promotes, but is strictly bounded
        //    by 250ms cooldown AND MAX_FOCUS_PROMOTE_ATTEMPTS (2), and ignores duplicate focus.
        let mut w = Watch::new(APP, same_scope_process);
        let parent_tiled = win(PARENT, "xdg_shell", "con", 0, true, true, (1920, 1080));
        let child_tiled = win(CHILD, "xdg_shell", "con", 0, true, true, (1920, 1080));
        let p_new = w.event(&json!({"change": "new", "container": parent_tiled}), now).unwrap();
        w.consume(p_new);
        let c_new = w.event(&json!({"change": "new", "container": child_tiled}), now).unwrap();
        w.consume(c_new);

        // Initial focus on parent -> promotes (attempt 1).
        assert_eq!(
            w.event(&json!({"change": "focus", "container": parent_tiled}), now),
            Some(Reason::PromoteGameFullscreen { game: PARENT })
        );
        // Immediate duplicate focus on parent -> ignored (not a transfer + within cooldown).
        assert_eq!(w.event(&json!({"change": "focus", "container": parent_tiled}), now), None);

        // Rapid ping-pong back to parent within 250ms -> blocked by cooldown!
        assert_eq!(
            w.event(&json!({"change": "focus", "container": child_tiled}), now + Duration::from_millis(50)),
            Some(Reason::PromoteGameFullscreen { game: CHILD })
        );
        assert_eq!(
            w.event(&json!({"change": "focus", "container": parent_tiled}), now + Duration::from_millis(100)),
            None,
            "must respect 250ms cooldown on parent"
        );

        // After >= 250ms, second focus-triggered promotion succeeds (attempt 2).
        let t2 = now + Duration::from_millis(300);
        assert_eq!(
            w.event(&json!({"change": "focus", "container": child_tiled}), t2),
            Some(Reason::PromoteGameFullscreen { game: CHILD })
        );
        assert_eq!(
            w.event(&json!({"change": "focus", "container": parent_tiled}), t2 + Duration::from_millis(10)),
            Some(Reason::PromoteGameFullscreen { game: PARENT })
        );

        // Third focus-triggered promotion is permanently capped at MAX_FOCUS_PROMOTE_ATTEMPTS (2).
        let t3 = now + Duration::from_secs(2);
        assert_eq!(w.event(&json!({"change": "focus", "container": child_tiled}), t3), None);
        assert_eq!(w.event(&json!({"change": "focus", "container": parent_tiled}), t3 + Duration::from_millis(10)), None);

        // 3. Focusing Aurora Home during debounce revokes pending focus promotion.
        let mut w_home = Watch::new(APP, same_scope_process);
        let p_init = w_home.event(&json!({"change": "new", "container": parent_tiled}), now).unwrap();
        w_home.consume(p_init);
        let c_init = w_home.event(&json!({"change": "new", "container": child_tiled}), now).unwrap();
        w_home.consume(c_init);
        let pending = w_home.event(&json!({"change": "focus", "container": child_tiled}), now).unwrap();
        assert_eq!(pending, Reason::PromoteGameFullscreen { game: CHILD });
        let mut parent_unfocused = parent_tiled.clone();
        parent_unfocused["focused"] = json!(false);
        let scene = json!({
            "type": "workspace", "output": "DSI-1", "layout": "stacked",
            "rect": {"width": 1920, "height": 1080},
            "nodes": [home_node(0, false), parent_unfocused, child_tiled],
            "floating_nodes": []
        });
        assert!(w_home.presentation(&scene, pending).is_some());
        w_home.event(&json!({"change": "focus", "container": home_node(0, true)}), now);
        assert_eq!(w_home.presentation(&scene, pending), None);
    }

    #[test]
    fn refocus_and_scope_stack_tolerate_many_same_scope_companions_and_reject_foreign_and_non_main() {
        let now = Instant::now();
        let scope = format!("app.slice/app-aurora-game42-{APP}.scope");
        let mut watch = Watch::new(APP, same_scope_process);

        let parent_fs = win(PARENT, "xdg_shell", "con", 1, true, true, (1920, 1080));
        let child_fs = win(CHILD, "xwayland", "con", 1, true, true, (1920, 1080));
        let mut dialog = win(SIBLING_DIALOG, "xwayland", "floating_con", 0, false, true, (420, 260));
        dialog["window_properties"]["window_type"] = json!("dialog");
        dialog["window_properties"]["transient_for"] = json!(CHILD.id);
        let console = win(View { id: 223, pid: 203 }, "xwayland", "con", 0, false, false, (640, 400));
        let placeholder = win(View { id: 224, pid: 202 }, "xwayland", "floating_con", 0, false, false, (1, 1));

        assert_eq!(watch.event(&json!({"change": "new", "container": parent_fs}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": child_fs}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": dialog}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": console}), now), None);
        assert_eq!(watch.event(&json!({"change": "new", "container": placeholder}), now), None);
        assert!(watch.scope_has_real_windows(&scope));

        // Return from Aurora Home to focused child Main alongside parent Main +
        // dialog + console + 1x1 placeholder (6 total views on workspace).
        let mut parent_tiled = parent_fs.clone();
        parent_tiled["fullscreen_mode"] = json!(0);
        parent_tiled["focused"] = json!(false);
        let mut child_tiled = child_fs.clone();
        child_tiled["fullscreen_mode"] = json!(0);
        child_tiled["focused"] = json!(true);

        assert_eq!(watch.event(&json!({"change": "focus", "container": home_node(0, true)}), now), None);
        let refocus = watch.event(&json!({"change": "focus", "container": child_tiled}), now).unwrap();
        assert_eq!(refocus, Reason::RefocusGame { game: CHILD });

        let rich_scene = json!({
            "type": "workspace", "output": "DSI-1", "layout": "stacked",
            "rect": {"width": 1920, "height": 1080},
            "nodes": [home_node(0, false), parent_tiled.clone(), console.clone(), child_tiled.clone()],
            "floating_nodes": [dialog.clone(), placeholder.clone()]
        });
        assert_eq!(watch.select(&rich_scene, refocus, now), Some(CHILD));

        // Adding a foreign-scope window MUST veto refocus.
        let mut with_foreign = rich_scene.clone();
        with_foreign["nodes"].as_array_mut().unwrap().push(win(FOREIGN, "xdg_shell", "con", 0, false, true, (1920, 1080)));
        assert_eq!(watch.select(&with_foreign, refocus, now), None);

        // Refocusing a <44px or small floating surface MUST be rejected.
        let mut tiny_target = rich_scene.clone();
        tiny_target["nodes"][3]["rect"] = json!({"width": 32, "height": 32});
        tiny_target["nodes"][3]["geometry"] = json!({"width": 32, "height": 32});
        assert_eq!(watch.select(&tiny_target, refocus, now), None);

        let mut small_float_target = rich_scene;
        small_float_target["nodes"][3]["type"] = json!("floating_con");
        small_float_target["nodes"][3]["floating"] = json!("user_on");
        small_float_target["nodes"][3]["rect"] = json!({"width": 640, "height": 400});
        small_float_target["nodes"][3]["geometry"] = json!({"width": 640, "height": 400});
        assert_eq!(watch.select(&small_float_target, refocus, now), None);

        // Closing child keeps scope_has_real_windows=true (parent still alive),
        // then closing parent drops scope_has_real_windows to false even with dialog/console/1x1 open.
        assert_eq!(
            watch.event(&json!({"change": "close", "container": child_tiled}), now),
            Some(Reason::PromoteGameFullscreen { game: PARENT })
        );
        assert!(watch.scope_has_real_windows(&scope));
        assert_eq!(watch.event(&json!({"change": "close", "container": parent_tiled}), now), None);
        assert!(!watch.scope_has_real_windows(&scope));
    }
}

#[test]
fn native_menu_handoff_ignores_withdrawn_surface_packets_after_replacement() {
    let now = Instant::now();
    let mut watch = Watch::new(APP, process);
    let next = View { id: MAIN.id + 1, pid: MAIN.pid };
    let home = View { id: 7, pid: APP };
    let node = |v: View, focused: bool, mode: u8| {
        json!({"id":v.id,"pid":v.pid,"type":"con","shell":"xdg_shell","app_id":"steam_app_42",
            "visible":focused,"focused":focused,"fullscreen_mode":mode,
            "rect":{"x":0,"y":0,"width":1920,"height":1080}})
    };
    let packet = |change: &str, container: Value| json!({"change":change,"container":container});
    assert_eq!(watch.event(&packet("new", node(MAIN, true, 1)), now), None);
    assert_eq!(watch.event(&event("focus", home, 0), now), None);
    assert_eq!(watch.event(&packet("close", node(MAIN, false, 0)), now), None);
    // The same game process creates a *different* toplevel while Home has focus.
    let reason = watch.event(&packet("new", node(next, false, 0)), now).unwrap();
    let scene = json!({"type":"workspace","output":"DSI-1","nodes":[
        {"id":home.id,"pid":APP,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
         "visible":true,"focused":true,"fullscreen_mode":1}, node(next,false,0)]});
    let plan = watch.presentation(&scene, reason).unwrap();
    assert_eq!((plan.target, plan.home, plan.lower_home), (next, Some(home), true));
    assert!(plan.lower_siblings.is_empty());
    watch.consume(reason);
    assert_eq!(watch.event(&packet("fullscreen_mode", node(next, true, 1)), now), None);

    // Labels and process birth still match; neither can resurrect the withdrawn ID.
    for change in ["title", "floating", "fullscreen_mode", "focus"] {
        assert_eq!(watch.event(&packet(change, node(MAIN, true, 0)), now), None, "{change}");
        assert!(!watch.mapped.contains_key(&MAIN.id), "{change} recreated the old mapping");
    }
    assert_eq!(watch.next_real_window_in_scope("app.slice/app-aurora-game42-57.scope").unwrap().1, next);
}

#[test]
fn revoked_native_birth_cannot_be_bypassed_by_a_measured_title() {
    let now = Instant::now();
    let owned = std::cell::Cell::new(false);
    let mut watch = Watch::new(APP, |pid| if owned.get() { process(pid) } else { None });
    watch.enable_late_native(|pid, _| Some(u64::from(pid)));
    let home = View { id: 7, pid: APP };
    watch.event(&event("focus", home, 1), now);
    let early = json!({"change":"new","container":{"id":MAIN.id,"pid":MAIN.pid,"type":"con",
        "shell":"xdg_shell","focused":false,"visible":false,"fullscreen_mode":0}});
    watch.reserve_late_native(&early, now);
    assert_eq!(watch.late_native_target(), Some(MAIN));
    assert_eq!(watch.event(&early, now), None);
    // A new sibling revokes the original reservation before its cgroup and rect arrive.
    let sibling = event("new", View { id: MAIN.id+1, pid: MAIN.pid }, 0);
    assert!(watch.revoke_late_native_on_event(&sibling));
    assert_eq!(watch.event(&sibling, now), None);
    owned.set(true);
    let mut mature = early;
    mature["change"] = json!("title");
    mature["container"]["app_id"] = json!("steam_app_42");
    mature["container"]["rect"] = json!({"width":1920,"height":1080});
    assert_eq!(watch.event(&mature, now), None);
    assert_eq!(watch.late_native_target(), None);
    assert!(!watch.mapped.contains_key(&MAIN.id));

    // A new, independently witnessed native birth can still mature behind the same Home.
    let mut fresh = mature;
    fresh["change"] = json!("new");
    fresh["container"]["id"] = json!(MAIN.id + 2);
    fresh["container"]["app_id"] = Value::Null;
    let view = View::from(&fresh["container"]).unwrap();
    owned.set(false);
    watch.reserve_late_native(&fresh, now);
    assert_eq!(watch.event(&fresh, now), None);
    assert_eq!(watch.late_native_target(), Some(view));
    owned.set(true);
    fresh["change"] = json!("title");
    fresh["container"]["app_id"] = json!("steam_app_42");
    assert!(!watch.revoke_late_native_on_event(&fresh));
    assert_eq!(watch.event(&fresh, now), None, "metadata is not a second birth");
    let scene = json!({"id":4,"type":"workspace","output":"DSI-1","nodes":[
        {"id":home.id,"pid":APP,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
         "fullscreen_mode":1,"focused":true,"visible":true},fresh["container"]]});
    let late::Poll::Ready(reason) = watch.poll_late_native(&scene, now) else {
        panic!("the original bounded reservation should mature")
    };
    assert_eq!(watch.late_presentation(&scene, reason, now).unwrap().target, view);
    watch.consume(reason);
    assert!(matches!(watch.poll_late_native(&scene, now), late::Poll::Stop));
}

#[tokio::test(flavor = "current_thread")]
async fn m29d_rapid_native_switch_blocks_delayed_previous_game_focus_and_preserves_new_foreground() {
    use super::super::ipc::Events;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        time::timeout,
    };

    const HOME: View = View { id: 7, pid: APP };
    const GAME_A: View = View { id: 216, pid: 201 };
    const GAME_A_CHILD: View = View { id: 217, pid: 201 };
    const GAME_B: View = View { id: 220, pid: 202 };
    const WINDOW: u32 = 0x80000003;
    const RUN_COMMAND: u32 = 0;
    const GET_TREE: u32 = 4;

    let identify = |pid: u32| match pid {
        201 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", 201)),
        202 => Some(Process::test_game("app.slice/app-aurora-game99-57.scope", 202)),
        _ => None,
    };
    let home_node = |fs: u8, focused: bool| {
        json!({
            "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
            "app_id": "SteamInRust", "focused": focused, "visible": focused || fs == 1,
            "fullscreen_mode": fs, "border": "none", "deco_rect": {"height": 0},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": []
        })
    };
    let game_node = |v: View, app: u32, fs: u8, focused: bool, visible: bool| {
        json!({
            "id": v.id, "pid": v.pid, "type": "con", "shell": "xdg_shell",
            "app_id": format!("steam_app_{app}"), "focused": focused, "visible": visible,
            "fullscreen_mode": fs, "border": "none", "deco_rect": {"height": 0},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": []
        })
    };
    let pkt = |change: &str, container: Value| json!({"change": change, "container": container});

    // Part 1: Direct Watch state machine checks across rapid game switch.
    let now = Instant::now();
    let mut watch = Watch::new(APP, identify);
    watch.enable_original_home();
    assert_eq!(watch.event(&pkt("focus", home_node(1, true)), now), None);
    let a_new = watch.event(&pkt("new", game_node(GAME_A, 42, 0, false, false)), now).unwrap();
    assert_eq!(a_new, Reason::PromoteGameFullscreen { game: GAME_A });
    let ws_a = json!({
        "type": "root", "nodes": [{
            "type": "output", "name": "DSI-1", "active": true, "current_workspace": "1",
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [{
                "type": "workspace", "id": 4, "name": "1", "output": "DSI-1", "layout": "stacked",
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": [home_node(1, true), game_node(GAME_A, 42, 0, false, false)],
                "floating_nodes": []
            }]
        }]
    });
    let orig_a = watch.original_home_witness(&ws_a, GAME_A, HOME).unwrap();
    watch.remember_original_home(Some(orig_a));
    watch.consume(a_new);
    assert_eq!(watch.event(&pkt("fullscreen_mode", game_node(GAME_A, 42, 1, true, true)), now), None);
    assert_eq!(watch.event(&pkt("new", game_node(GAME_A_CHILD, 42, 0, false, false)), now),
        Some(Reason::PromoteGameFullscreen { game: GAME_A_CHILD }));
    watch.consume(Reason::PromoteGameFullscreen { game: GAME_A_CHILD });

    // Direct rapid launch of Game B (even without an intervening Home focus)
    // invalidates Game A's deferred OriginalHome witness.
    let mut watch_direct = Watch::new(APP, identify);
    watch_direct.enable_original_home();
    assert_eq!(watch_direct.event(&pkt("focus", home_node(1, true)), now), None);
    let a_direct = watch_direct.event(&pkt("new", game_node(GAME_A, 42, 0, false, false)), now).unwrap();
    let orig_direct = watch_direct.original_home_witness(&ws_a, GAME_A, HOME).unwrap();
    watch_direct.remember_original_home(Some(orig_direct));
    watch_direct.consume(a_direct);
    assert_eq!(watch_direct.event(&pkt("new", game_node(GAME_B, 99, 0, false, false)), now),
        Some(Reason::PromoteGameFullscreen { game: GAME_B }));
    assert!(watch_direct.original_home_on_close(&pkt("close", game_node(GAME_A, 42, 0, false, false))).is_none());

    // Return to Home and rapidly launch Game B before Game A finishes closing.
    assert_eq!(watch.event(&pkt("focus", home_node(1, true)), now), None);
    let b_new = watch.event(&pkt("new", game_node(GAME_B, 99, 0, false, false)), now).unwrap();
    assert_eq!(b_new, Reason::PromoteGameFullscreen { game: GAME_B });

    // Delayed focus, stacking_drop, self-unset, title/floating, and sibling close
    // from previous Game A MUST NOT steal foreground or wipe launcher_focused.
    assert!(watch.stacking_drop(&pkt("fullscreen_mode", game_node(GAME_A, 42, 0, false, true))).is_none());
    assert_eq!(watch.event(&pkt("focus", game_node(GAME_A, 42, 0, true, true)), now), None);
    assert_eq!(watch.event(&pkt("fullscreen_mode", game_node(GAME_A, 42, 0, true, true)), now), None);
    assert_eq!(watch.event(&pkt("title", game_node(GAME_A, 42, 0, false, true)), now), None);
    assert_eq!(watch.event(&pkt("close", game_node(GAME_A_CHILD, 42, 0, false, false)), now), None);
    assert!(watch.original_home_on_close(&pkt("close", game_node(GAME_A, 42, 0, false, false))).is_none());

    // Even a stale RefocusGame reason for Game A is rejected while Game B is active.
    let stale_scene_a = json!({
        "type": "workspace", "output": "DSI-1", "layout": "stacked",
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "nodes": [home_node(0, false), game_node(GAME_A, 42, 0, true, true)],
        "floating_nodes": []
    });
    assert_eq!(watch.select(&stale_scene_a, Reason::RefocusGame { game: GAME_A }, now), None);

    // Close Game A; a delayed focus packet for withdrawn Game A must NOT wipe
    // Home focus or corrupt last_focused.
    assert_eq!(watch.event(&pkt("close", game_node(GAME_A, 42, 0, false, false)), now), None);
    assert!(watch.launcher_focused);
    assert_eq!(watch.last_focused, Some(HOME));
    assert_eq!(watch.event(&pkt("focus", game_node(GAME_A, 42, 0, true, true)), now), None);
    assert!(watch.launcher_focused);
    assert_eq!(watch.last_focused, Some(HOME));

    // Game B finishes promotion and later exits cleanly, resetting active_scope.
    watch.consume(b_new);
    assert_eq!(watch.event(&pkt("fullscreen_mode", game_node(GAME_B, 99, 1, true, true)), now), None);
    assert_eq!(watch.event(&pkt("close", game_node(GAME_B, 99, 0, false, false)), now), None);
    assert!(!watch.has_real_game_windows());

    // Part 2: End-to-end in-memory Sway IPC observer verifies that a delayed
    // focus event from Game A during Game B's debounce window never cancels or
    // replaces Game B's borderless fullscreen promotion.
    fn ipc_packet(kind: u32, value: &Value) -> Vec<u8> {
        let raw = serde_json::to_vec(value).unwrap();
        [b"i3-ipc".as_slice(), &(raw.len() as u32).to_ne_bytes(), &kind.to_ne_bytes(), &raw].concat()
    }
    async fn exchange(command: &mut DuplexStream, kind: u32, want: &str, response: &Value) {
        let mut header = [0u8; 14];
        timeout(Duration::from_secs(2), command.read_exact(&mut header)).await.unwrap().unwrap();
        assert_eq!(&header[..6], b"i3-ipc");
        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), kind);
        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize, want.len());
        let mut body = vec![0u8; want.len()];
        command.read_exact(&mut body).await.unwrap();
        assert_eq!(body, want.as_bytes());
        command.write_all(&ipc_packet(kind, response)).await.unwrap();
    }

    let (mut compositor, stream) = duplex(64 * 1024);
    let (mut control, commands) = duplex(64 * 1024);
    let mut events = Events::mock_connection(stream, commands);
    let ws_b = json!({
        "type": "workspace", "id": 4, "name": "1", "output": "DSI-1", "layout": "stacked",
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "nodes": [home_node(1, true), game_node(GAME_B, 99, 0, false, false)],
        "floating_nodes": []
    });
    let scenario = async {
        compositor.write_all(&ipc_packet(WINDOW, &pkt("new", game_node(GAME_A, 42, 1, true, true)))).await.unwrap();
        compositor.write_all(&ipc_packet(WINDOW, &pkt("focus", home_node(1, true)))).await.unwrap();
        compositor.write_all(&ipc_packet(WINDOW, &pkt("new", game_node(GAME_B, 99, 0, false, false)))).await.unwrap();
        // Delayed focus from previous Game A arrives during Game B's debounce window!
        compositor.write_all(&ipc_packet(WINDOW, &pkt("focus", game_node(GAME_A, 42, 0, true, true)))).await.unwrap();
        // Game B still gets promoted; zero commands ever target Game A.
        exchange(&mut control, GET_TREE, "", &ws_b).await;
        exchange(&mut control, GET_TREE, "", &ws_b).await;
        exchange(&mut control, RUN_COMMAND, "[con_id=220 pid=202] border none, fullscreen enable", &json!([{"success": true}])).await;
        assert!(timeout(Duration::from_millis(120), control.read_u8()).await.is_err());
    };
    tokio::select! {
        state = events.run_with(APP, Watch::new(APP, identify), false) => panic!("observer ended early: {state:?}"),
        done = timeout(Duration::from_secs(4), scenario) => done.expect("rapid switch IPC timed out"),
    }
}

#[test]
fn m29d_popup_and_previous_game_close_order_keeps_late_native_birth_intact() {
    const HOME: View = View { id: 7, pid: APP };
    const GAME_A: View = View { id: 216, pid: 201 };
    const GAME_B: View = View { id: 220, pid: 202 };
    const POPUP: View = View { id: 301, pid: APP };
    const IME_PANEL: View = View { id: 302, pid: 500 };

    let now = Instant::now();
    let b_owned = std::cell::Cell::new(false);
    let mut watch = Watch::new(APP, |pid| match pid {
        201 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", 201)),
        202 if b_owned.get() => Some(Process::test_game("app.slice/app-aurora-game99-57.scope", 202)),
        _ => None,
    });
    watch.enable_late_native(|pid, launcher| (launcher == APP && pid == 202).then_some(202));

    let home = json!({
        "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
        "app_id": "SteamInRust", "fullscreen_mode": 1, "focused": true, "visible": true,
        "border": "none", "deco_rect": {"height": 0},
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
    });
    let game_a = json!({
        "id": GAME_A.id, "pid": GAME_A.pid, "type": "con", "shell": "xdg_shell",
        "app_id": "steam_app_42", "fullscreen_mode": 1, "focused": true, "visible": true,
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
    });
    let early_b = json!({
        "id": GAME_B.id, "pid": GAME_B.pid, "type": "con", "shell": "xdg_shell",
        "app_id": null, "fullscreen_mode": 0, "focused": false, "visible": false,
        "rect": {"width": 1, "height": 1}
    });

    // Game A was running; user returned to fullscreen Home and started Game B.
    assert_eq!(watch.event(&json!({"change": "new", "container": game_a}), now), None);
    assert_eq!(watch.event(&json!({"change": "focus", "container": home}), now), None);
    let new_b = json!({"change": "new", "container": early_b});
    watch.reserve_late_native(&new_b, now);
    assert_eq!(watch.late_native_target(), Some(GAME_B));
    assert_eq!(watch.event(&new_b, now), None);

    // Out-of-order popup/IME card close, redundant fullscreen Home focus,
    // previous Game A delayed focus & close, and post-close withdrawn focus
    // MUST NOT revoke Game B's late_native reservation or wipe Home focus.
    let popup = json!({
        "id": POPUP.id, "pid": POPUP.pid, "type": "floating_con", "shell": "xdg_shell",
        "xdg_role": "xdg_popup", "popup": true, "fullscreen_mode": 0, "focused": true
    });
    let ime = json!({
        "id": IME_PANEL.id, "pid": IME_PANEL.pid, "type": "floating_con", "shell": "xdg_shell",
        "shell_role": "input_panel", "fullscreen_mode": 0, "focused": true
    });
    for benign in [
        json!({"change": "focus", "container": popup}),
        json!({"change": "close", "container": popup}),
        json!({"change": "focus", "container": ime}),
        json!({"change": "close", "container": ime}),
        json!({"change": "focus", "container": home}),
        json!({"change": "focus", "container": {"id": GAME_A.id, "pid": GAME_A.pid, "type": "con", "shell": "xdg_shell", "fullscreen_mode": 0, "rect": {"width": 1920, "height": 1080}}}),
        json!({"change": "close", "container": game_a}),
        json!({"change": "focus", "container": {"id": GAME_A.id, "pid": GAME_A.pid, "type": "con", "shell": "xdg_shell", "fullscreen_mode": 0, "rect": {"width": 1920, "height": 1080}}}),
    ] {
        assert!(!watch.revoke_late_native_on_event(&benign), "must keep late_native across {benign}");
        assert_eq!(watch.event(&benign, now), None, "must not steal focus on {benign}");
    }
    assert_eq!(watch.late_native_target(), Some(GAME_B));
    assert!(watch.launcher_focused);
    assert_eq!(watch.last_focused, Some(HOME));

    // Game B matures with scope + label + full size and promotes cleanly.
    b_owned.set(true);
    let mut mature_b = early_b.clone();
    mature_b["app_id"] = json!("steam_app_99");
    mature_b["rect"] = json!({"x": 0, "y": 0, "width": 1920, "height": 1080});
    let scene = json!({
        "id": 4, "type": "workspace", "name": "1", "output": "DSI-1", "layout": "stacked",
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "nodes": [home.clone(), mature_b]
    });
    let late::Poll::Ready(reason) = watch.poll_late_native(&scene, now) else {
        panic!("expected Game B to mature cleanly after popup/previous-game teardown")
    };
    assert_eq!(reason, Reason::PromoteGameFullscreen { game: GAME_B });
    assert_eq!(watch.late_presentation(&scene, reason, now).unwrap().target, GAME_B);
    watch.consume(reason);

    // Real invalidations still revoke immediately, and an expired reservation
    // never blocks a subsequent native birth.
    let mut watch2 = Watch::new(APP, |_| None);
    watch2.enable_late_native(|pid, launcher| (launcher == APP && pid == 202).then_some(202));
    watch2.event(&json!({"change": "focus", "container": home}), now);
    watch2.reserve_late_native(&new_b, now);
    assert_eq!(watch2.late_native_target(), Some(GAME_B));
    let mut home_unfs = home.clone();
    home_unfs["fullscreen_mode"] = json!(0);
    assert!(watch2.revoke_late_native_on_event(&json!({"change": "focus", "container": home_unfs})));
    assert_eq!(watch2.late_native_target(), None);

    // Expired reservation clears cleanly so a newer container can reserve.
    let mut b2 = early_b;
    b2["id"] = json!(221);
    let mut b3 = b2.clone();
    b3["id"] = json!(222);
    watch2.reserve_late_native(&json!({"change": "new", "container": b2}), now);
    assert_eq!(watch2.late_native_target(), Some(View { id: 221, pid: 202 }));
    watch2.reserve_late_native(&json!({"change": "new", "container": b3}), now + Duration::from_secs(5));
    assert_eq!(watch2.late_native_target(), Some(View { id: 222, pid: 202 }));
}

#[test]
fn m29d_multiple_focus_tokens_and_qam_reopen_return_only_to_live_window_without_seat_switch() {
    const HOME_ID: u64 = 11;
    const GAME_ID: u64 = 201;
    const GAME_PID: u32 = 8123;
    const APP_ID: u32 = 70300;

    let identify = |pid| {
        (pid == GAME_PID).then(|| Process::test_game("app.slice/app-aurora-game70300-57.scope", 77))
    };
    let make_tree = |home_focused: bool, game_focused: bool, active_out: bool, cur_ws: &str, extra: Option<Value>| {
        let mut nodes = vec![
            json!({
                "id": HOME_ID, "pid": APP, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": home_focused, "visible": true,
                "fullscreen_mode": 0, "border": "none", "deco_rect": {"height": 0},
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
            }),
            json!({
                "id": GAME_ID, "pid": GAME_PID, "type": "con", "shell": "xdg_shell",
                "app_id": "steam_app_70300", "focused": game_focused, "visible": true,
                "fullscreen_mode": 0, "border": "none", "deco_rect": {"height": 0},
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
            }),
        ];
        if let Some(node) = extra {
            nodes.push(node);
        }
        json!({
            "type": "root",
            "nodes": [{
                "type": "output", "name": "DSI-1", "active": active_out,
                "current_workspace": cur_ws,
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": [{
                    "type": "workspace", "id": 10, "name": "1", "output": "DSI-1",
                    "layout": "stacked", "visible": true,
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": nodes, "floating_nodes": []
                }]
            }]
        })
    };

    let home_tree = make_tree(true, false, true, "1", None);
    let seat_home = json!([{"name": "seat0", "focus": HOME_ID}]);
    let seat_game = json!([{"name": "seat0", "focus": GAME_ID}]);

    // 1. Multiple focus tokens: minting token_2 supersedes token_1 immediately.
    //    token_1 emits ZERO Sway IPC commands; token_2 commits once and cannot replay.
    let gate = FocusTokenGate::new();
    let token_1 = gate.issue();
    let token_2 = gate.issue();
    let mut trace_1 = Vec::new();
    assert!(!restore_game_focus_with_token(&gate, token_1, APP, Some(APP_ID), true, identify, |k, _| {
        trace_1.push(k);
        None
    }));
    assert!(trace_1.is_empty(), "superseded focus token must abort before IPC");

    let mut trace_2 = Vec::new();
    assert!(restore_game_focus_with_token(&gate, token_2, APP, Some(APP_ID), true, identify, |kind, payload| {
        trace_2.push((kind, String::from_utf8(payload.to_vec()).unwrap()));
        match kind {
            FOCUS_GET_SEATS => Some(seat_home.clone()),
            FOCUS_GET_TREE => Some(home_tree.clone()),
            FOCUS_RUN_COMMAND => Some(json!([{"success": true}])),
            _ => panic!("unexpected packet {kind}"),
        }
    }));
    assert_eq!(trace_2, [
        (FOCUS_GET_SEATS, String::new()),
        (FOCUS_GET_TREE, String::new()),
        (FOCUS_GET_TREE, String::new()),
        (FOCUS_GET_SEATS, String::new()),
        (FOCUS_RUN_COMMAND, format!("[con_id={GAME_ID} pid={GAME_PID}] focus")),
    ]);
    // Replaying token_2 after consumption emits ZERO commands.
    let mut replay_trace = Vec::new();
    assert!(!restore_game_focus_with_token(&gate, token_2, APP, Some(APP_ID), true, identify, |k, _| {
        replay_trace.push(k);
        None
    }));
    assert!(replay_trace.is_empty());

    // 2. Closing then reopening QAM mid-flight revokes the in-flight token before RUN_COMMAND.
    let token_qam = gate.issue();
    let mut qam_trace = Vec::new();
    let mut tree_reads = 0;
    assert!(!restore_game_focus_with_token(&gate, token_qam, APP, Some(APP_ID), true, identify, |kind, _| {
        qam_trace.push(kind);
        match kind {
            FOCUS_GET_SEATS => Some(seat_home.clone()),
            FOCUS_GET_TREE => {
                tree_reads += 1;
                if tree_reads == 1 {
                    // QAM reopens while first close-return is in flight.
                    gate.revoke();
                }
                Some(home_tree.clone())
            }
            FOCUS_RUN_COMMAND => panic!("revoked token must never issue RUN_COMMAND"),
            _ => panic!("unexpected packet {kind}"),
        }
    }));
    assert!(!qam_trace.contains(&FOCUS_RUN_COMMAND));

    // 3. Already-focused live native game returns true with ZERO RUN_COMMAND
    //    so active IME / text-input focus is preserved without re-entering seat.
    let already_game = make_tree(false, true, true, "1", None);
    let token_ime = gate.issue();
    let mut ime_trace = Vec::new();
    assert!(restore_game_focus_with_token(&gate, token_ime, APP, Some(APP_ID), true, identify, |kind, _| {
        ime_trace.push(kind);
        match kind {
            FOCUS_GET_SEATS => Some(seat_game.clone()),
            FOCUS_GET_TREE => Some(already_game.clone()),
            FOCUS_RUN_COMMAND => panic!("already-focused game must preserve IME focus without RUN_COMMAND"),
            _ => panic!("unexpected packet {kind}"),
        }
    }));
    assert_eq!(ime_trace, [FOCUS_GET_SEATS, FOCUS_GET_TREE]);

    // 4. Multi-seat, seat switch, exclusive layer (seat.focus=0), focused IME popup,
    //    inactive output, and background workspace all refuse with ZERO RUN_COMMAND.
    let ime_focused_tree = make_tree(false, false, true, "1", Some(json!({
        "id": 401, "pid": 900, "type": "floating_con", "shell": "xdg_shell",
        "shell_role": "input_panel", "focused": true, "visible": true,
        "rect": {"x": 0, "y": 700, "width": 1920, "height": 380}
    })));
    for (label, seats_1, seats_2, tree) in [
        ("multi_seat", json!([{"name": "seat0", "focus": HOME_ID}, {"name": "seat1", "focus": 99}]), seat_home.clone(), home_tree.clone()),
        ("seat_switched", seat_home.clone(), json!([{"name": "seat1", "focus": HOME_ID}]), home_tree.clone()),
        ("exclusive_layer", json!([{"name": "seat0", "focus": 0}]), seat_home.clone(), home_tree.clone()),
        ("focused_ime_panel", json!([{"name": "seat0", "focus": 401}]), seat_home.clone(), ime_focused_tree),
        ("inactive_output", seat_home.clone(), seat_home.clone(), make_tree(true, false, false, "1", None)),
        ("background_workspace", seat_home.clone(), seat_home.clone(), make_tree(true, false, true, "2", None)),
    ] {
        let token = gate.issue();
        let mut seat_calls = 0;
        let mut calls = Vec::new();
        assert!(!restore_game_focus_with_token(&gate, token, APP, Some(APP_ID), true, identify, |kind, _| {
            calls.push(kind);
            match kind {
                FOCUS_GET_SEATS => {
                    seat_calls += 1;
                    Some(if seat_calls == 1 { seats_1.clone() } else { seats_2.clone() })
                }
                FOCUS_GET_TREE => Some(tree.clone()),
                FOCUS_RUN_COMMAND => panic!("{label}: must never emit RUN_COMMAND"),
                _ => panic!("unexpected packet {kind}"),
            }
        }), "{label}");
        assert!(!calls.contains(&FOCUS_RUN_COMMAND), "{label}");
    }

    // 5. XWayland game must not steal focus from a focused IME panel or another
    //    live game, and preserves focus without RUN_COMMAND when already focused.
    let xw_identify = |pid| match pid {
        GAME_PID => Some(Process::test_game("app.slice/app-aurora-game70300-57.scope", 77)),
        9001 => Some(Process::test_game("app.slice/app-aurora-game99-57.scope", 99)),
        _ => None,
    };
    let xw_game = |focused: bool| json!({
        "id": GAME_ID, "pid": GAME_PID, "type": "con", "shell": "xwayland",
        "window_properties": {"class": "steam_app_70300", "window_type": "normal", "transient_for": null},
        "focused": focused, "visible": true, "fullscreen_mode": 0,
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
    });
    let xw_ws = |nodes: Vec<Value>| json!({
        "type": "root",
        "nodes": [{
            "type": "output", "name": "DSI-1", "active": true, "current_workspace": "1",
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [{
                "type": "workspace", "id": 10, "name": "1", "output": "DSI-1",
                "layout": "stacked", "visible": true,
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": nodes, "floating_nodes": []
            }]
        }]
    });
    let xw_already = xw_ws(vec![xw_game(true)]);
    let tok_xw_ok = gate.issue();
    assert!(restore_game_focus_with_token(&gate, tok_xw_ok, APP, Some(APP_ID), true, xw_identify, |kind, _| match kind {
        FOCUS_GET_SEATS => Some(seat_game.clone()),
        FOCUS_GET_TREE => Some(xw_already.clone()),
        FOCUS_RUN_COMMAND => panic!("already-focused XWayland game must not re-issue focus"),
        _ => panic!("unexpected packet {kind}"),
    }));
    let xw_with_other_game = xw_ws(vec![
        xw_game(false),
        json!({
            "id": 900, "pid": 9001, "type": "con", "shell": "xdg_shell",
            "app_id": "steam_app_99", "focused": true, "visible": true, "fullscreen_mode": 1,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
        }),
    ]);
    let xw_with_ime = xw_ws(vec![
        xw_game(false),
        json!({
            "id": 401, "pid": 900, "type": "floating_con", "shell": "xdg_shell",
            "shell_role": "input_panel", "focused": true, "visible": true,
            "rect": {"x": 0, "y": 700, "width": 1920, "height": 380}
        }),
    ]);
    for (label, tree, seat_id) in [
        ("xw_other_game_focused", xw_with_other_game, 900_u64),
        ("xw_ime_focused", xw_with_ime, 401_u64),
    ] {
        let tok = gate.issue();
        assert!(!restore_game_focus_with_token(&gate, tok, APP, Some(APP_ID), true, xw_identify, |kind, _| match kind {
            FOCUS_GET_SEATS => Some(json!([{"name": "seat0", "focus": seat_id}])),
            FOCUS_GET_TREE => Some(tree.clone()),
            FOCUS_RUN_COMMAND => panic!("{label}: must not steal focus"),
            _ => panic!("unexpected packet {kind}"),
        }), "{label}");
    }
}

#[test]
fn m29d_qam_close_reopen_titleless_stacking_rejects_half_screen_and_titlebar_and_preserves_ime() {
    let identify = |pid| (pid == 201).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17));
    let titleless_tree = |full: u64, exclusive: bool, wrapper_layout: &str, border: &str, deco_h: u64, width: u64| {
        let home = json!({
            "id": 1218, "pid": APP, "type": "con", "shell": "xdg_shell", "app_id": "SteamInRust",
            "fullscreen_mode": 0, "focused": false, "visible": false,
            "border": "none", "deco_rect": {"height": 0},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}
        });
        let game = json!({
            "id": 1225, "pid": 201, "type": "con", "shell": "xdg_shell", "app_id": "steam_app_42",
            "fullscreen_mode": full, "focused": !exclusive, "visible": true,
            "border": border, "deco_rect": {"height": deco_h},
            "rect": {"x": 0, "y": 0, "width": width, "height": 1080}
        });
        json!({
            "id": 1, "type": "root", "focus": [2],
            "nodes": [{
                "id": 2, "type": "output", "name": "DSI-1",
                "active": true, "current_workspace": "1", "focus": [4],
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": [{
                    "id": 4, "type": "workspace", "name": "1", "output": "DSI-1",
                    "layout": "stacked", "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "focus": [1219],
                    "nodes": [{
                        "id": 1219, "type": "con", "layout": wrapper_layout,
                        "focus": [1225, 1218], "nodes": [home, game], "floating_nodes": []
                    }],
                    "floating_nodes": []
                }]
            }]
        })
    };

    // Titleless stacking full lifecycle: Before (fs=1) -> Exclusive (fs=0, no titlebar) -> Returned (fs=0, focused).
    let before = titleless_tree(1, false, "stacked", "none", 0, 1920);
    let exclusive = titleless_tree(0, true, "stacked", "none", 0, 1920);
    let returned = titleless_tree(0, false, "stacked", "none", 0, 1920);

    // Opening QAM revokes any outstanding process-wide focus-return token.
    let stale_global_token = FOCUS_RETURN_GATE.issue();
    let original = managed_menu_scene(&before, APP, None, MenuPhase::Before, identify)
        .expect("Before phase on fullscreen native game");
    assert!(!FOCUS_RETURN_GATE.is_current(stale_global_token), "QAM open must revoke older focus token");
    assert!(managed_menu_scene(&exclusive, APP, Some(&original), MenuPhase::Exclusive, identify).is_some());
    assert!(managed_menu_scene(&returned, APP, Some(&original), MenuPhase::Returned, identify).is_some());
    assert!(managed_menu_scene(&returned, APP, None, MenuPhase::Before, identify).is_none());

    // Half-screen, nested splith wrapper, and titled/bordered full-rect scenes are rejected.
    for (label, bad) in [
        ("half_screen", titleless_tree(0, false, "stacked", "none", 0, 960)),
        ("nested_splith", titleless_tree(0, false, "splith", "none", 0, 1920)),
        ("bordered_normal", titleless_tree(0, false, "stacked", "normal", 0, 1920)),
        ("nonzero_titlebar", titleless_tree(0, false, "stacked", "none", 27, 1920)),
    ] {
        assert!(managed_menu_scene(&bad, APP, Some(&original), MenuPhase::Returned, identify).is_none(), "{label}");
    }

    // IME / input-method / launcher popup surfaces never clobber Home focus or OriginalHome.
    for ime_node in [
        json!({"id": 410, "pid": 201, "type": "floating_con", "shell": "xdg_shell", "shell_role": "input_panel"}),
        json!({"id": 411, "pid": 201, "type": "floating_con", "shell": "xdg_shell", "xdg_role": "input_method"}),
        json!({"id": 412, "pid": 201, "type": "floating_con", "shell": "xdg_shell", "window_role": "ime"}),
        json!({"id": 413, "pid": 201, "type": "floating_con", "shell": "xdg_shell", "ime": true}),
        json!({"id": 414, "pid": 201, "type": "floating_con", "shell": "xwayland", "window_properties": {"window_type": "dropdown_menu"}}),
        json!({"id": 415, "pid": 201, "type": "floating_con", "shell": "xwayland", "window_properties": {"window_type": "combo"}}),
    ] {
        assert!(is_transient_or_placeholder_focus(&ime_node), "{ime_node}");
    }

    let now = Instant::now();
    let mut watch = Watch::new(APP, identify);
    let home = json!({"id": 7, "pid": APP, "type": "con", "shell": "xdg_shell", "app_id": "SteamInRust", "fullscreen_mode": 1});
    let launcher_popup = json!({"id": 77, "pid": APP, "type": "floating_con", "shell": "xdg_shell", "xdg_role": "xdg_popup", "popup": true});
    let game_ime = json!({"id": 88, "pid": 201, "type": "floating_con", "shell": "xdg_shell", "shell_role": "input_panel"});
    watch.event(&json!({"change": "focus", "container": home}), now);
    assert!(watch.launcher_focused);
    assert_eq!(watch.last_focused, Some(View { id: 7, pid: APP }));
    assert_eq!(watch.event(&json!({"change": "focus", "container": launcher_popup}), now), None);
    assert_eq!(watch.event(&json!({"change": "focus", "container": game_ime}), now), None);
    assert!(watch.launcher_focused);
    assert_eq!(watch.last_focused, Some(View { id: 7, pid: APP }));
}

#[test]
fn m31r_managed_focus_output_whitelist_matches_physical_and_headless_policy() {
    for physical in [
        "DSI-1", "eDP-1", "DP-1", "DP-2", "DP-1.1", "HDMI-A-1", "HDMI-A-2", "DVI-D-1", "VGA-1",
    ] {
        assert!(is_managed_physical_output(physical), "{physical}");
        assert!(is_managed_focus_output(physical), "{physical}");
    }
    assert!(!is_managed_physical_output("HEADLESS-1"));
    assert!(is_managed_focus_output("HEADLESS-1"));

    let overlong = format!("DP-{}", "1".repeat(126));
    assert_eq!(overlong.len(), 129);
    for rejected in [
        "",
        "WL-1",
        "WL-2",
        "X11-1",
        "HEADLESS-2",
        "VIRTUAL-1",
        "UNKNOWN-1",
        "__i3",
        "DSI-",
        "DP-",
        "HDMI-",
        "DP-.",
        "DP--1",
        "dp-1",
        "DP-1;exit",
        "DP-1 ",
        "DP-1\n",
        overlong.as_str(),
    ] {
        assert!(!is_managed_physical_output(rejected), "{rejected:?}");
        assert!(!is_managed_focus_output(rejected), "{rejected:?}");
    }
}

#[test]
fn m31r_external_output_presentation_promotes_and_rejects_wl_foreign_and_cross_output() {
    const HOME: View = View { id: 7, pid: APP };
    const LAUNCHER_WIN: View = View { id: 217, pid: 201 };
    const FOREIGN: View = View { id: 900, pid: 901 };
    let now = Instant::now();
    let generation = std::cell::Cell::new(44_u64);
    let identify = |pid: u32| match pid {
        201 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", generation.get())),
        901 => Some(Process::test_game("app.slice/app-aurora-game99-57.scope", 901)),
        _ => None,
    };
    let ev = |change: &str, node: &Value| json!({"change": change, "container": node});

    let make_home = |w: u32, h: u32, fs: u8, focused: bool| {
        json!({
            "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
            "app_id": "SteamInRust", "focused": focused, "visible": true,
            "fullscreen_mode": fs, "rect": {"x": 0, "y": 0, "width": w, "height": h}
        })
    };
    let make_game = |shell: &str, kind: &str, w: u32, h: u32| {
        let mut node = json!({
            "id": MAIN.id, "pid": MAIN.pid, "type": kind, "shell": shell,
            "focused": false, "visible": false, "fullscreen_mode": 0,
            "rect": {"x": 0, "y": 0, "width": w, "height": h},
            "geometry": {"width": w, "height": h}
        });
        if shell == "xwayland" {
            node["window"] = json!(0x460001_u32);
            node["window_properties"] = json!({
                "class": "steam_app_42", "window_type": "normal", "transient_for": null
            });
        } else {
            node["app_id"] = json!("steam_app_42");
        }
        node
    };
    let wrap_root = |output: &str, w: u32, h: u32, nodes: Vec<Value>, floats: Vec<Value>| {
        json!({
            "type": "root",
            "nodes": [{
                "type": "output", "name": output, "active": true, "current_workspace": "1",
                "rect": {"x": 0, "y": 0, "width": w, "height": h},
                "nodes": [{
                    "type": "workspace", "id": 4, "name": "1", "output": output,
                    "layout": "stacked", "visible": true,
                    "rect": {"x": 0, "y": 0, "width": w, "height": h},
                    "nodes": nodes, "floating_nodes": floats
                }]
            }]
        })
    };

    for (output, (w, h)) in [
        ("DP-1", (1920, 1080)),
        ("DP-1", (2560, 1440)),
        ("DP-1", (3840, 2160)),
        ("HDMI-A-1", (1920, 1080)),
        ("HDMI-A-1", (2560, 1440)),
        ("HDMI-A-1", (3840, 2160)),
    ] {
        for (shell, kind) in [("xdg_shell", "con"), ("xwayland", "floating_con")] {
            let mut watch = Watch::new(APP, &identify);
            let home = make_home(w, h, 1, true);
            assert_eq!(watch.event(&ev("focus", &home), now), None);

            let game = make_game(shell, kind, w, h);
            let why = watch
                .event(&ev("new", &game), now)
                .expect("owned game on external output must emit promote reason");
            assert_eq!(why, Reason::PromoteGameFullscreen { game: MAIN });

            let scene = if kind == "con" {
                wrap_root(output, w, h, vec![home.clone(), game.clone()], vec![])
            } else {
                wrap_root(output, w, h, vec![home.clone()], vec![game.clone()])
            };
            let plan = watch
                .presentation(&scene, why)
                .unwrap_or_else(|| panic!("presentation should succeed on {output} {w}x{h} ({shell}/{kind})"));
            assert_eq!(plan.home, Some(HOME));
            assert!(plan.lower_home);
            assert!(plan.lower_siblings.is_empty());
            assert_eq!(plan.target, MAIN);
            assert_eq!(watch.select(&scene, why, now), Some(MAIN));
        }

        // Small floating setup launcher still reveals (not fullscreens) on external outputs.
        let mut reveal_watch = Watch::new(APP, &identify);
        let home = make_home(w, h, 1, true);
        assert_eq!(reveal_watch.event(&ev("focus", &home), now), None);
        let small = json!({
            "id": LAUNCHER_WIN.id, "pid": LAUNCHER_WIN.pid, "type": "floating_con",
            "floating": "user_on", "shell": "xdg_shell", "app_id": "FEX",
            "focused": false, "visible": false, "fullscreen_mode": 0,
            "rect": {"x": 120, "y": 120, "width": 344, "height": 372},
            "geometry": {"width": 344, "height": 372}
        });
        let reveal = reveal_watch
            .event(&ev("new", &small), now)
            .expect("small floating launcher should emit reveal reason");
        assert_eq!(reveal, Reason::RevealGameWindow { game: LAUNCHER_WIN });
        let reveal_scene = wrap_root(output, w, h, vec![home], vec![small]);
        let plan = reveal_watch
            .presentation(&reveal_scene, reveal)
            .expect("reveal on external output");
        assert_eq!(plan.target, LAUNCHER_WIN);
        assert!(plan.lower_home);
    }

    // Reject WL-1 / X11-1 / unknown / empty outputs, foreign co-residents,
    // recycled PID generation, and cross-output focus ownership.
    let mut watch = Watch::new(APP, &identify);
    let home = make_home(2560, 1440, 1, true);
    let game = make_game("xdg_shell", "con", 2560, 1440);
    assert_eq!(watch.event(&ev("focus", &home), now), None);
    let why = watch.event(&ev("new", &game), now).unwrap();

    for bad_out in ["WL-1", "X11-1", "HEADLESS-2", "UNKNOWN-1", ""] {
        let bad_scene = wrap_root(bad_out, 2560, 1440, vec![home.clone(), game.clone()], vec![]);
        assert_eq!(watch.presentation(&bad_scene, why), None, "{bad_out:?}");
    }

    let foreign_scoped = json!({
        "id": FOREIGN.id, "pid": FOREIGN.pid, "type": "con", "shell": "xdg_shell",
        "app_id": "steam_app_99", "focused": false, "visible": false, "fullscreen_mode": 0,
        "rect": {"x": 0, "y": 0, "width": 2560, "height": 1440}
    });
    let foreign_unowned = json!({
        "id": 902, "pid": 999, "type": "con", "shell": "xdg_shell",
        "app_id": "foreign-app", "focused": false, "visible": false, "fullscreen_mode": 0,
        "rect": {"x": 0, "y": 0, "width": 2560, "height": 1440}
    });
    for foreign in [foreign_scoped, foreign_unowned] {
        let scene = wrap_root("DP-1", 2560, 1440, vec![home.clone(), game.clone(), foreign], vec![]);
        assert_eq!(watch.presentation(&scene, why), None);
    }

    // Cross-output focus on DSI-1 must veto promoting an unfocused game on DP-1.
    let dual_output = json!({
        "type": "root",
        "nodes": [
            {
                "type": "output", "name": "DSI-1", "active": true, "current_workspace": "1",
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": [{
                    "type": "workspace", "id": 3, "name": "1", "output": "DSI-1",
                    "layout": "stacked", "visible": true,
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [make_home(1920, 1080, 1, true)], "floating_nodes": []
                }]
            },
            {
                "type": "output", "name": "DP-1", "active": true, "current_workspace": "2",
                "rect": {"x": 1920, "y": 0, "width": 2560, "height": 1440},
                "nodes": [{
                    "type": "workspace", "id": 4, "name": "2", "output": "DP-1",
                    "layout": "stacked", "visible": true,
                    "rect": {"x": 1920, "y": 0, "width": 2560, "height": 1440},
                    "nodes": [game.clone()], "floating_nodes": []
                }]
            }
        ]
    });
    assert_eq!(watch.presentation(&dual_output, why), None);

    // Recycled PID generation must fail closed even on DP-1.
    let valid_dp = wrap_root("DP-1", 2560, 1440, vec![home, game], vec![]);
    assert!(watch.presentation(&valid_dp, why).is_some());
    let mut unplugged = valid_dp.clone();
    unplugged["nodes"][0]["active"] = json!(false);
    assert_eq!(watch.presentation(&unplugged, why), None);
    generation.set(45);
    assert_eq!(watch.presentation(&valid_dp, why), None);
}

#[test]
fn m31r_external_output_late_presentation_promotes_native_wayland_and_rejects_wl_or_foreign() {
    const HOME: View = View { id: 7, pid: APP };
    let now = Instant::now();
    let ev = |change: &str, node: &Value| json!({"change": change, "container": node});

    let make_scene = |output: &str, w: u32, h: u32, home: &Value, game: &Value, extra: Option<Value>| {
        let mut nodes = vec![home.clone(), game.clone()];
        if let Some(node) = extra {
            nodes.push(node);
        }
        json!({
            "type": "root",
            "nodes": [{
                "type": "output", "name": output, "active": true, "current_workspace": "1",
                "rect": {"x": 0, "y": 0, "width": w, "height": h},
                "nodes": [{
                    "id": 4, "type": "workspace", "name": "1", "output": output,
                    "layout": "stacked", "visible": true,
                    "rect": {"x": 0, "y": 0, "width": w, "height": h},
                    "nodes": nodes, "floating_nodes": []
                }]
            }]
        })
    };

    for (output, (w, h)) in [
        ("DP-1", (1920, 1080)),
        ("DP-1", (2560, 1440)),
        ("DP-1", (3840, 2160)),
        ("HDMI-A-1", (1920, 1080)),
        ("HDMI-A-1", (2560, 1440)),
        ("HDMI-A-1", (3840, 2160)),
    ] {
        let owned = std::cell::Cell::new(false);
        let mut watch = Watch::new(APP, |pid| {
            (owned.get() && pid == MAIN.pid)
                .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", u64::from(pid)))
        });
        watch.enable_late_native(|pid, launcher| {
            (launcher == APP && pid == MAIN.pid).then_some(u64::from(pid))
        });

        let home = json!({
            "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
            "app_id": "SteamInRust", "fullscreen_mode": 1, "focused": true, "visible": true,
            "rect": {"x": 0, "y": 0, "width": w, "height": h}
        });
        let early = json!({
            "id": MAIN.id, "pid": MAIN.pid, "type": "con", "shell": "xdg_shell",
            "app_id": null, "fullscreen_mode": 0, "focused": false, "visible": false,
            "rect": {"width": 1, "height": 1}
        });

        assert_eq!(watch.event(&ev("focus", &home), now), None);
        let new_ev = ev("new", &early);
        watch.reserve_late_native(&new_ev, now);
        assert_eq!(watch.late_native_target(), Some(MAIN));
        assert_eq!(watch.event(&new_ev, now), None);

        // Before cgroup/label/geometry arrive, poll waits cleanly on the external output.
        let early_scene = make_scene(output, w, h, &home, &early, None);
        assert!(
            matches!(watch.poll_late_native(&early_scene, now), late::Poll::Wait),
            "expected Wait before ownership settles on {output} {w}x{h}"
        );

        // Once cgroup, Steam app_id, and full geometry settle, late_presentation promotes.
        owned.set(true);
        let mut mature = early.clone();
        mature["app_id"] = json!("steam_app_42");
        mature["rect"] = json!({"x": 0, "y": 0, "width": w, "height": h});
        let mature_scene = make_scene(output, w, h, &home, &mature, None);
        let late::Poll::Ready(reason) = watch.poll_late_native(&mature_scene, now) else {
            panic!("expected late native birth to mature on {output} {w}x{h}");
        };
        assert_eq!(reason, Reason::PromoteGameFullscreen { game: MAIN });
        let plan = watch
            .late_presentation(&mature_scene, reason, now)
            .unwrap_or_else(|| panic!("late_presentation should succeed on {output} {w}x{h}"));
        assert_eq!(plan.home, Some(HOME));
        assert!(plan.lower_home);
        assert!(plan.lower_siblings.is_empty());
        assert_eq!(plan.target, MAIN);
        watch.consume(reason);
    }

    // Reject WL-1 / X11-1 / unknown / empty outputs, foreign scopes, and foreign co-residents.
    let home = json!({
        "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
        "app_id": "SteamInRust", "fullscreen_mode": 1, "focused": true, "visible": true,
        "rect": {"x": 0, "y": 0, "width": 2560, "height": 1440}
    });
    let early = json!({
        "id": MAIN.id, "pid": MAIN.pid, "type": "con", "shell": "xdg_shell",
        "app_id": null, "fullscreen_mode": 0, "focused": false, "visible": false,
        "rect": {"width": 1, "height": 1}
    });
    let mut mature = early.clone();
    mature["app_id"] = json!("steam_app_42");
    mature["rect"] = json!({"x": 0, "y": 0, "width": 2560, "height": 1440});

    for bad_out in ["WL-1", "X11-1", "HEADLESS-2", "UNKNOWN-1", ""] {
        let mut watch = Watch::new(APP, |pid| {
            (pid == MAIN.pid)
                .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", u64::from(pid)))
        });
        watch.enable_late_native(|pid, launcher| {
            (launcher == APP && pid == MAIN.pid).then_some(u64::from(pid))
        });
        assert_eq!(watch.event(&ev("focus", &home), now), None);
        watch.reserve_late_native(&ev("new", &early), now);
        assert_eq!(watch.late_native_target(), Some(MAIN));
        let bad_scene = make_scene(bad_out, 2560, 1440, &home, &mature, None);
        assert!(
            matches!(watch.poll_late_native(&bad_scene, now), late::Poll::Stop),
            "late poll must reject output {bad_out:?}"
        );
        assert_eq!(
            watch.late_presentation(&bad_scene, Reason::PromoteGameFullscreen { game: MAIN }, now),
            None,
            "late_presentation must reject output {bad_out:?}"
        );
    }

    // Foreign process scope (game99 vs steam_app_42) on DP-1 is rejected.
    let mut foreign_scope_watch = Watch::new(APP, |pid| {
        (pid == MAIN.pid)
            .then(|| Process::test_game("app.slice/app-aurora-game99-57.scope", u64::from(pid)))
    });
    foreign_scope_watch.enable_late_native(|pid, launcher| {
        (launcher == APP && pid == MAIN.pid).then_some(u64::from(pid))
    });
    assert_eq!(foreign_scope_watch.event(&ev("focus", &home), now), None);
    foreign_scope_watch.reserve_late_native(&ev("new", &early), now);
    let dp_scene = make_scene("DP-1", 2560, 1440, &home, &mature, None);
    assert!(matches!(foreign_scope_watch.poll_late_native(&dp_scene, now), late::Poll::Stop));
    assert_eq!(
        foreign_scope_watch.late_presentation(&dp_scene, Reason::PromoteGameFullscreen { game: MAIN }, now),
        None
    );

    // Foreign co-resident window on DP-1 is rejected.
    let mut coresident_watch = Watch::new(APP, |pid| {
        (pid == MAIN.pid)
            .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", u64::from(pid)))
    });
    coresident_watch.enable_late_native(|pid, launcher| {
        (launcher == APP && pid == MAIN.pid).then_some(u64::from(pid))
    });
    assert_eq!(coresident_watch.event(&ev("focus", &home), now), None);
    coresident_watch.reserve_late_native(&ev("new", &early), now);
    let foreign_win = json!({
        "id": 900, "pid": 901, "type": "con", "shell": "xdg_shell",
        "app_id": "foreign-app", "fullscreen_mode": 0, "focused": false, "visible": false,
        "rect": {"x": 0, "y": 0, "width": 2560, "height": 1440}
    });
    let with_foreign = make_scene("DP-1", 2560, 1440, &home, &mature, Some(foreign_win));
    assert!(matches!(coresident_watch.poll_late_native(&with_foreign, now), late::Poll::Stop));
    assert_eq!(
        coresident_watch.late_presentation(&with_foreign, Reason::PromoteGameFullscreen { game: MAIN }, now),
        None
    );

    // Late presentation also rejects an already-matured reservation if the scene switches to WL-1.
    let mut moved_watch = Watch::new(APP, |pid| {
        (pid == MAIN.pid)
            .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", u64::from(pid)))
    });
    moved_watch.enable_late_native(|pid, launcher| {
        (launcher == APP && pid == MAIN.pid).then_some(u64::from(pid))
    });
    assert_eq!(moved_watch.event(&ev("focus", &home), now), None);
    moved_watch.reserve_late_native(&ev("new", &early), now);
    let late::Poll::Ready(reason) = moved_watch.poll_late_native(&dp_scene, now) else {
        panic!("expected DP-1 late birth to mature");
    };
    let wl_scene = make_scene("WL-1", 2560, 1440, &home, &mature, None);
    assert_eq!(moved_watch.late_presentation(&wl_scene, reason, now), None);
    assert_eq!(moved_watch.late_presentation(&dp_scene, reason, now).unwrap().target, MAIN);
}

#[test]
fn m31r_select_refocus_game_recovers_on_external_outputs_720p_internal_and_portrait() {
    const HOME: View = View { id: 7, pid: APP };
    let now = Instant::now();
    let generation = std::cell::Cell::new(MAIN.pid as u64);
    let identify = |pid: u32| {
        (pid == MAIN.pid)
            .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", generation.get()))
    };

    let make_refocus_tree =
        |output: &str, active: bool, ws_rect: &Value, shell: &str, kind: &str, game_wh: (u32, u32), fs: u8, extra: Option<Value>| {
            let home = json!({
                "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": false, "visible": true, "fullscreen_mode": 0
            });
            let mut game = json!({
                "id": MAIN.id, "pid": MAIN.pid, "type": kind, "shell": shell,
                "focused": true, "visible": true, "fullscreen_mode": fs,
                "rect": {"x": 0, "y": 0, "width": game_wh.0, "height": game_wh.1},
                "geometry": {"width": game_wh.0, "height": game_wh.1}
            });
            if shell == "xwayland" {
                game["window"] = json!(0x460001_u32);
                game["window_properties"] = json!({
                    "class": "steam_app_42", "instance": "steam_app_42",
                    "transient_for": null, "window_role": "", "window_type": "normal"
                });
            } else {
                game["app_id"] = json!("steam_app_42");
            }
            let (mut nodes, floats) = if kind == "floating_con" {
                (vec![home], vec![game])
            } else {
                (vec![home, game], vec![])
            };
            if let Some(node) = extra {
                nodes.push(node);
            }
            json!({
                "type": "root",
                "nodes": [{
                    "type": "output", "name": output, "active": active, "current_workspace": "1",
                    "rect": ws_rect,
                    "nodes": [{
                        "id": 4, "type": "workspace", "name": "1", "output": output,
                        "layout": "splith", "visible": true,
                        "rect": ws_rect,
                        "nodes": nodes, "floating_nodes": floats
                    }]
                }]
            })
        };

    let mut watch = Watch::new(APP, &identify);
    assert_eq!(watch.event(&event("new", MAIN, 0), now), None);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 1), now), None);
    assert_eq!(watch.event(&event("focus", HOME, 0), now), None);
    assert_eq!(watch.event(&event("fullscreen_mode", MAIN, 0), now), None);
    let why = watch.event(&event("focus", MAIN, 0), now).expect("expected RefocusGame");
    assert_eq!(why, Reason::RefocusGame { game: MAIN });

    // External outputs (1080p/1440p/4K/720p & 150% scaled), internal 1280x720,
    // and portrait 1080x1920 all recover fullscreen cleanly.
    for (output, (ws_w, ws_h), game_wh, shell, kind) in [
        ("DP-1", (1920, 1080), (960, 1080), "xdg_shell", "con"),
        ("DP-1", (1280, 720), (640, 720), "xwayland", "con"),
        ("DP-1", (2560, 1440), (1280, 1440), "xdg_shell", "con"),
        ("DP-1", (3840, 2160), (1920, 2160), "xwayland", "con"),
        ("HDMI-A-1", (1920, 1080), (960, 1080), "xwayland", "con"),
        ("HDMI-A-1", (2560, 1440), (1280, 1440), "xdg_shell", "con"),
        ("HDMI-A-1", (3840, 2160), (1920, 2160), "xdg_shell", "con"),
        ("eDP-1", (1920, 1080), (960, 1080), "xdg_shell", "con"),
        ("HEADLESS-1", (1920, 1080), (960, 1080), "xdg_shell", "con"),
        ("DSI-1", (1280, 720), (640, 720), "xdg_shell", "con"),
        ("DSI-1", (1280, 720), (1280, 720), "xwayland", "floating_con"),
        ("DSI-1", (1080, 1920), (540, 1920), "xdg_shell", "con"),
        ("DSI-1", (1080, 1920), (1080, 960), "xwayland", "con"),
        ("DP-1", (1080, 1920), (540, 1920), "xdg_shell", "con"),
    ] {
        let ws_rect = json!({"x": 0, "y": 0, "width": ws_w, "height": ws_h});
        let tiled = make_refocus_tree(output, true, &ws_rect, shell, kind, game_wh, 0, None);
        assert_eq!(
            watch.select(&tiled, why, now),
            Some(MAIN),
            "refocus must succeed on {output} {ws_w}x{ws_h} ({shell}/{kind})"
        );
        let confirmed = make_refocus_tree(output, true, &ws_rect, shell, kind, (ws_w, ws_h), 1, None);
        assert!(
            watch.refocus_confirmed(&confirmed, MAIN),
            "refocus_confirmed must succeed on {output} {ws_w}x{ws_h}"
        );
    }

    // The compositor reports logical rectangles (3840x2160 at 1.5x gives
    // 2560x1440). Reuse the same Watch while the dock output replaces DSI.
    for workspace in ["Games", "\u{6e38}\u{620f}"] {
        let rect = json!({"x": 1280, "y": 0, "width": 2560, "height": 1440});
        let mut dock = make_refocus_tree("HDMI-A-1", true, &rect, "xdg_shell", "con", (1280, 1440), 0, None);
        let output = &mut dock["nodes"][0];
        output["current_mode"] = json!({"width": 3840, "height": 2160});
        output["scale"] = json!(1.5);
        output["current_workspace"] = json!(workspace);
        output["nodes"][0]["name"] = json!(workspace);
        output["nodes"][0]["nodes"][1]["rect"]["x"] = json!(1280);
        assert_eq!(watch.select(&dock, why, now), Some(MAIN), "{workspace}");

        // A stale copy at the old connector is not authority to select either
        // window. Once it disappears, the same transition may proceed.
        let old = make_refocus_tree("DSI-1", false, &rect, "xdg_shell", "con", (1280, 1440), 0, None);
        dock["nodes"].as_array_mut().unwrap().push(old["nodes"][0].clone());
        assert_eq!(watch.select(&dock, why, now), None, "{workspace}");
        dock["nodes"][1]["nodes"] = json!([]);
        assert_eq!(watch.select(&dock, why, now), Some(MAIN), "{workspace}");
    }

    // Disallowed outputs still reject refocus.
    let qhd = json!({"x": 0, "y": 0, "width": 2560, "height": 1440});
    for bad_out in ["WL-1", "X11-1", "HEADLESS-2", "UNKNOWN-1", ""] {
        let bad = make_refocus_tree(bad_out, true, &qhd, "xdg_shell", "con", (1280, 1440), 0, None);
        assert_eq!(watch.select(&bad, why, now), None, "{bad_out:?}");
    }

    // Missing or non-positive workspace rect rejects refocus.
    for bad_rect in [
        Value::Null,
        json!({"width": 0, "height": 1080}),
        json!({"width": 1920, "height": 0}),
    ] {
        let bad = make_refocus_tree("DP-1", true, &bad_rect, "xdg_shell", "con", (960, 1080), 0, None);
        assert_eq!(watch.select(&bad, why, now), None);
    }

    // Inactive output rejects refocus.
    let inactive = make_refocus_tree("DP-1", false, &qhd, "xdg_shell", "con", (1280, 1440), 0, None);
    assert_eq!(watch.select(&inactive, why, now), None);

    // Foreign co-resident process on DP-1 rejects refocus.
    let foreign = json!({
        "id": 900, "pid": 901, "type": "con", "shell": "xdg_shell",
        "app_id": "foreign-app", "focused": false, "visible": true, "fullscreen_mode": 0,
        "rect": {"x": 0, "y": 0, "width": 800, "height": 600}
    });
    let with_foreign = make_refocus_tree("DP-1", true, &qhd, "xdg_shell", "con", (1280, 1440), 0, Some(foreign));
    assert_eq!(watch.select(&with_foreign, why, now), None);

    // Multi-output tree where DSI-1 holds focus rejects refocusing DP-1.
    let cross_output = json!({
        "type": "root",
        "nodes": [
            {
                "type": "output", "name": "DSI-1", "active": true, "current_workspace": "1",
                "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                "nodes": [{
                    "id": 3, "type": "workspace", "name": "1", "output": "DSI-1",
                    "layout": "splith", "visible": true,
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [{
                        "id": HOME.id, "pid": HOME.pid, "type": "con", "shell": "xdg_shell",
                        "app_id": "SteamInRust", "focused": true, "visible": true, "fullscreen_mode": 0
                    }],
                    "floating_nodes": []
                }]
            },
            {
                "type": "output", "name": "DP-1", "active": true, "current_workspace": "2",
                "rect": {"x": 1920, "y": 0, "width": 2560, "height": 1440},
                "nodes": [{
                    "id": 4, "type": "workspace", "name": "2", "output": "DP-1",
                    "layout": "splith", "visible": true,
                    "rect": {"x": 1920, "y": 0, "width": 2560, "height": 1440},
                    "nodes": [{
                        "id": MAIN.id, "pid": MAIN.pid, "type": "con", "shell": "xdg_shell",
                        "app_id": "steam_app_42", "focused": false, "visible": true, "fullscreen_mode": 0,
                        "rect": {"x": 1920, "y": 0, "width": 1280, "height": 1440},
                        "geometry": {"width": 1280, "height": 1440}
                    }],
                    "floating_nodes": []
                }]
            }
        ]
    });
    assert_eq!(watch.select(&cross_output, why, now), None);

    // Recycled PID generation rejects refocus even on DP-1.
    let ok_dp = make_refocus_tree("DP-1", true, &qhd, "xdg_shell", "con", (1280, 1440), 0, None);
    assert_eq!(watch.select(&ok_dp, why, now), Some(MAIN));
    generation.set(MAIN.pid as u64 + 1);
    assert_eq!(watch.select(&ok_dp, why, now), None);

    // Reason::Console keeps its strict DSI-1/HEADLESS-1 + 1920x1080 guard unchanged.
    let (console_watch, console_why) = pair(process, now);
    assert_eq!(console_watch.select(&tree(), console_why, now), Some(MAIN));
    for (pointer, value) in [
        ("/output", json!("DP-1")),
        ("/output", json!("HDMI-A-1")),
        ("/rect/width", json!(1280)),
        ("/rect/height", json!(720)),
    ] {
        let mut t = tree();
        *t.pointer_mut(pointer).unwrap() = value;
        assert_eq!(console_watch.select(&t, console_why, now), None, "{pointer}");
    }
}

// The same exact trees can describe consecutive left/right menu visits.
fn m51l_native_menu_tree(phase: MenuPhase, popup: bool, xwayland: bool) -> Value {
    let rect = json!({"x":0,"y":0,"width":1920,"height":1080});
    let home = json!({"id":1218,"pid":57,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
        "fullscreen_mode":0,"visible":false,"focused":false,"rect":rect.clone()});
    let mut game = json!({"id":1225,"pid":201,"type":"con","shell":"xdg_shell","app_id":"steam_app_42",
        "fullscreen_mode":u8::from(phase == MenuPhase::Before),
        "visible":true,"focused":phase != MenuPhase::Exclusive,
        "border":"none","deco_rect":{"height":0},"rect":rect.clone(),"nodes":[],"floating_nodes":[]});
    if xwayland {
        game["shell"] = json!("xwayland");
        game["app_id"] = Value::Null;
        game["window"] = json!(4225);
        game["window_properties"] = json!({"class":"steam_app_42","window_type":"normal"});
    }
    let floats = if popup {
        vec![json!({"id":900,"pid":201,"type":"floating_con","shell":"xdg_shell",
            "xdg_role":"xdg_popup","visible":true,"focused":false,"fullscreen_mode":0,
            "rect":{"x":200,"y":200,"width":300,"height":200}})]
    } else {
        vec![]
    };
    json!({"id":1,"type":"root","focus":[2],"nodes":[{"id":2,"type":"output","name":"DSI-1",
        "active":true,"current_workspace":"1","focus":[4],"rect":rect.clone(),
        "nodes":[{"id":4,"type":"workspace","name":"1","output":"DSI-1","visible":true,
            "layout":"stacked","rect":rect,"focus":[1225,1218],"nodes":[home,game],"floating_nodes":floats}]}]})
}

fn m51l_native_menu_identify(pid: u32) -> Option<Process> {
    (pid == 201).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17))
}

#[test]
fn m51l_late_return_does_not_own_the_new_menu_with_identical_tree() {
    let before = m51l_native_menu_tree(MenuPhase::Before, false, false);
    let exclusive = m51l_native_menu_tree(MenuPhase::Exclusive, false, false);
    let returned = m51l_native_menu_tree(MenuPhase::Returned, false, false);
    let observe = |tree, known, phase| managed_menu_scene(tree, 57, known, phase, m51l_native_menu_identify);
    let left = observe(&before, None, MenuPhase::Before).unwrap();
    assert!(observe(&before, Some(&left), MenuPhase::Before).is_some());
    assert!(observe(&exclusive, Some(&left), MenuPhase::Exclusive).is_some());
    // A new right-menu visit starts with the same game, PID birth, width,
    // workspace and stacking. A late observation/return from Left must lose.
    let right = observe(&before, None, MenuPhase::Before).unwrap();
    assert!(observe(&returned, Some(&left), MenuPhase::Returned).is_none(), "old Left teardown");
    assert!(observe(&exclusive, Some(&left), MenuPhase::Exclusive).is_none(), "old Left exclusive packet");
    assert!(observe(&before, Some(&left), MenuPhase::Before).is_none(), "old Left second prove");
    assert!(observe(&exclusive, Some(&right), MenuPhase::Exclusive).is_some());
    assert!(observe(&exclusive, Some(&right), MenuPhase::Returned).is_none(), "Right still owns focus");
    assert!(observe(&returned, Some(&right), MenuPhase::Returned).is_some());
    let mut different_game = returned.clone();
    different_game["nodes"][0]["nodes"][0]["nodes"][1]["id"] = json!(1230);
    different_game["nodes"][0]["nodes"][0]["focus"][0] = json!(1230);
    assert!(observe(&different_game, Some(&right), MenuPhase::Returned).is_none());
    let mut narrow = returned.clone();
    narrow["nodes"][0]["nodes"][0]["nodes"][1]["rect"]["width"] = json!(960);
    assert!(observe(&narrow, Some(&right), MenuPhase::Returned).is_none());
    let mut split = returned.clone();
    split["nodes"][0]["nodes"][0]["layout"] = json!("splith");
    assert!(observe(&split, Some(&right), MenuPhase::Returned).is_none());
}

#[test]
fn m51l_new_menu_obstructed_by_transient_still_retires_old_native_lease() {
    let before = m51l_native_menu_tree(MenuPhase::Before, false, false);
    let exclusive = m51l_native_menu_tree(MenuPhase::Exclusive, false, false);
    let obstructed = m51l_native_menu_tree(MenuPhase::Before, true, false);
    let returned = m51l_native_menu_tree(MenuPhase::Returned, false, false);
    let observe = |tree, known, phase| managed_menu_scene(tree, 57, known, phase, m51l_native_menu_identify);
    let first = observe(&before, None, MenuPhase::Before).unwrap();
    assert!(observe(&exclusive, Some(&first), MenuPhase::Exclusive).is_some());
    assert!(observe(&obstructed, None, MenuPhase::Before).is_none(), "new proof is unavailable");
    assert!(observe(&returned, Some(&first), MenuPhase::Returned).is_none(), "old proof cannot reappear");
    let fresh = observe(&before, None, MenuPhase::Before).unwrap();
    assert!(observe(&returned, Some(&fresh), MenuPhase::Returned).is_some());

    // Legacy policy remains untouched even when a second menu is seen.
    let legacy = m51l_native_menu_tree(MenuPhase::Before, false, true);
    let legacy_back = m51l_native_menu_tree(MenuPhase::Returned, false, true);
    let old_xw = observe(&legacy, None, MenuPhase::Before).unwrap();
    let _new_xw = observe(&legacy, None, MenuPhase::Before).unwrap();
    assert!(observe(&legacy_back, Some(&old_xw), MenuPhase::Returned).is_some());
}

#[test]
fn m51l_new_visit_during_process_check_retires_the_observed_return() {
    let before = m51l_native_menu_tree(MenuPhase::Before, false, false);
    let returned = m51l_native_menu_tree(MenuPhase::Returned, false, false);
    let first = managed_menu_scene(&before, 57, None, MenuPhase::Before, m51l_native_menu_identify).unwrap();
    let new = std::cell::OnceCell::new();
    // A deterministic interleave: the old observation has already passed the
    // entry check when the new visit starts during its live identity read.
    let old = managed_menu_scene(&returned, 57, Some(&first), MenuPhase::Returned, |pid| {
        new.set(managed_menu_scene(&before, 57, None, MenuPhase::Before, m51l_native_menu_identify).unwrap()).unwrap();
        m51l_native_menu_identify(pid)
    });
    assert!(old.is_none(), "retired after entry, before return publication");
    assert!(managed_menu_scene(&returned, 57, new.get(), MenuPhase::Returned, m51l_native_menu_identify).is_some());
}

#[test]
fn m51l_native_home_return_does_not_displace_an_unfocused_visible_transient() {
    use std::cell::Cell;
    let home = json!({"type":"con","id":1218,"pid":57,"app_id":"SteamInRust","shell":"xdg_shell",
        "focused":true,"visible":true});
    let game = json!({"type":"con","id":1225,"pid":201,"app_id":"steam_app_42","shell":"xdg_shell",
        "focused":false,"visible":true,"fullscreen_mode":0,"rect":{"width":1920,"height":1080}});
    let popup = |visible| json!({"type":"floating_con","id":900,"pid":57,"shell":"xdg_shell",
        "xdg_role":"xdg_popup","focused":false,"visible":visible,"fullscreen_mode":0});
    let make = |loc: &str| {
        let mut h = home.clone();
        let mut g = game.clone();
        if loc == "already-game" {
            h["focused"] = json!(false);
            g["focused"] = json!(true);
        }
        let local = match loc {
            "shown" | "already-game" => vec![popup(true)],
            "hidden" => vec![popup(false)],
            _ => vec![],
        };
        let remote = if loc == "other-workspace" { vec![popup(true)] } else { vec![] };
        json!({"type":"root","nodes":[
            {"type":"workspace","id":4,"layout":"stacked","visible":true,"nodes":[h,g],"floating_nodes":local},
            {"type":"workspace","id":5,"visible":true,"nodes":[],"floating_nodes":remote}
        ]})
    };
    for (first, last, allowed, writes, expected_gets) in [
        ("clear","shown",false,0,2),
        ("shown","clear",false,0,1),
        ("hidden","hidden",true,1,2),
        ("other-workspace","other-workspace",true,1,2),
        ("clear","already-game",true,0,2),
    ] {
        let gate = FocusTokenGate::new();
        let token = gate.issue();
        let gets = Cell::new(0);
        let mut sent = Vec::new();
        let ok = restore_game_focus_with_token(&gate,token,57,Some(42),true,m51l_native_menu_identify,|kind,payload| {
            match kind {
                FOCUS_GET_TREE => {
                    gets.set(gets.get()+1);
                    Some(make(if gets.get()==1 {first} else {last}))
                }
                FOCUS_GET_SEATS => Some(json!([{"name":"seat0","focus":
                    if gets.get()==2 && last=="already-game" {1225} else {1218}}])),
                FOCUS_RUN_COMMAND => {
                    sent.push(payload.to_vec());
                    Some(json!([{"success":true}]))
                }
                _ => panic!("unexpected query {kind}"),
            }
        });
        assert_eq!((ok,sent.len(),gets.get()),(allowed,writes,expected_gets),"{first}->{last}");
        if writes == 1 {
            assert_eq!(sent[0],b"[con_id=1225 pid=201] focus");
        }
    }
}
