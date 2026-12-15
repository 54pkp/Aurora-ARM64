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
        "0::/app.slice/app-aurora-game42-57.scope/other.scope",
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
            state=events.run(APP,Watch::new(APP,process))=>panic!("observer ended early: {state:?}"),
            done=timeout(Duration::from_secs(2),scenario)=>done.unwrap(),
        };
    }
}
