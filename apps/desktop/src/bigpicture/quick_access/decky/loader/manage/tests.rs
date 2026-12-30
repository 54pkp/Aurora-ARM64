//! Ephemeral loopback sockets only. No service discovery or real settings.
use super::super::super::inventory::Status;
use super::*;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::protocol::Role;

const LIMIT_TEST: Duration = Duration::from_secs(4);
const SHORT: Duration = Duration::from_millis(200);

fn plugin(name: &str) -> Plugin {
    Plugin {
        name: name.into(),
        version: Some("1".into()),
        api_version: Some(1),
        root: false,
        status: Status::Unknown,
        loaded_version: None,
    }
}

// C has been disabled dynamically. Loader.get_plugins still claims it is
// enabled. X is no longer installed, but its saved preferences must survive.
fn data() -> Value {
    json!({
        "version":{"current":"v3.3.1","remote":{"name":"must not be used"}},
        "plugins":[
            {"name":"A","version":"1","load_type":1,"disabled":false},
            {"name":"B","version":"1","load_type":1,"disabled":false},
            {"name":"C","version":"1","load_type":1,"disabled":false}
        ],
        "pluginOrder":["B","X","A"], "hiddenPlugins":["X","B"],
        "disabled_plugins":["C"], "sortPlugins":false
    })
}

struct Peer(Socket);

async fn sockets() -> (Socket, Peer) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
    let (client, server) = (client.unwrap(), server.unwrap().0);
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    (
        Socket::from_raw_socket(client, Role::Client, None).await,
        Peer(Socket::from_raw_socket(server, Role::Server, None).await),
    )
}

impl Peer {
    async fn receive(&mut self) -> Value {
        let Some(Ok(Message::Text(raw))) = self.0.next().await else {
            panic!("expected management frame")
        };
        serde_json::from_str(&raw).unwrap()
    }

    async fn send(&mut self, msg: Value) {
        self.0.send(Message::Text(msg.to_string().into())).await.unwrap();
    }

    async fn expect(&mut self, route: &str, args: Value) -> u64 {
        let msg = self.receive().await;
        let id = msg["id"].as_u64().unwrap();
        assert_eq!(msg, json!({"type":0,"id":id,"route":route,"args":args}));
        id
    }

    async fn answer(&mut self, id: u64, result: &Value) {
        self.send(json!({"type":1,"id":id,"result":result})).await;
        assert_eq!(self.receive().await, json!({"type":3,"id":id}));
    }

    async fn snapshot(&mut self, values: &Value) {
        let id = self.expect("updater/get_version_info", json!([])).await;
        self.send(json!({"type":1,"id":0,"result":"unrelated"})).await;
        self.send(json!({"type":5,"event":"loader/plugin_event","args":[{}]})).await;
        self.answer(id, &values["version"]).await;
        let id = self.expect("loader/get_plugins", json!([])).await;
        self.answer(id, &values["plugins"]).await;
        for key in ["pluginOrder", "hiddenPlugins", "disabled_plugins", "sortPlugins"] {
            let default = if key == "sortPlugins" { json!(false) } else { json!([]) };
            let id = self.expect("utilities/settings/get", json!([key, default])).await;
            self.answer(id, &values[key]).await;
        }
    }

    async fn closed(&mut self) {
        assert!(matches!(self.0.next().await, None | Some(Err(_) | Ok(Message::Close(_)))));
    }
}

async fn read(values: &Value) -> Snapshot {
    let (mut client, mut peer) = sockets().await;
    let mut wire = Wire {
        socket: &mut client,
        expected: None,
        observed: false,
        ignore_unsolicited_lifecycle_events: false,
    };
    let (snapshot, ()) = tokio::join!(wire.snapshot(), peer.snapshot(values));
    snapshot.unwrap()
}

async fn run(test: impl Future<Output = ()>) {
    timeout(LIMIT_TEST, test).await.expect("private mock stalled");
}

#[tokio::test]
async fn inventory_merges_disabled_flags_keeps_hidden_entries_and_respects_order() {
    run(async {
        let mut values = data();
        values["plugins"][0]["disabled"] = json!(true);
        let state = read(&values).await;
        assert_eq!(state.loader_version(), "v3.3.1");
        assert_eq!(
            state.plugins().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["C", "B", "A"]
        );
        assert!(state.plugins()[0].disabled && state.plugins()[2].disabled);
        assert!(state.plugins()[1].hidden);
        values["sortPlugins"] = json!(true);
        let state = read(&values).await;
        assert!(state.alphabetical());
        assert_eq!(state.plugins()[0].name, "A");
        assert!(state.prepare(&plugin("B"), Action::MoveUp).is_err());
        assert!(state.set_alphabetical(true).is_err());
    })
    .await;
}

#[tokio::test]
async fn plans_reject_stale_versions_invalid_transitions_and_frozen_npu() {
    run(async {
        let mut values = data();
        let state = read(&values).await;
        let mut stale = plugin("A");
        stale.version = Some("2".into());
        assert!(matches!(state.prepare(&stale, Action::Disable), Err(Failure::Version)));
        for (name, action) in [
            ("A", Action::Enable),
            ("B", Action::Hide),
            ("C", Action::Disable),
            ("C", Action::Reload),
            ("C", Action::Hide),
            ("C", Action::MoveUp),
            ("A", Action::MoveDown),
            ("missing", Action::Hide),
        ] {
            assert!(state.prepare(&plugin(name), action).is_err());
        }
        values["version"]["current"] = json!("v3.3.2");
        assert!(read(&values).await.set_alphabetical(true).is_ok());
        for unsupported in ["v3.3.0", "v2.9.0", "v4.0.0"] {
            values["version"]["current"] = json!(unsupported);
            assert!(
                matches!(read(&values).await.set_alphabetical(true), Err(Failure::Version)),
                "expected {unsupported} to be rejected"
            );
        }
        let mut values = data();
        values["plugins"][0]["name"] = json!("Odin3 NPU Power");
        let frozen = read(&values).await;
        for action in [Action::Disable, Action::Enable, Action::Reload] {
            assert!(matches!(
                frozen.prepare(&plugin("Odin3 NPU Power"), action),
                Err(Failure::Rejected)
            ));
        }
    })
    .await;
}

#[test]
fn a_hidden_manifest_cannot_shadow_the_native_target() {
    let home = tempfile::tempdir().unwrap();
    let hidden = home.path().join("homebrew/plugins/.backup");
    std::fs::create_dir_all(&hidden).unwrap();
    assert_eq!(check_manifest_dirs(home.path()), Ok(()));
    std::fs::write(hidden.join("plugin.json"), br#"{"name":"A"}"#).unwrap();
    assert_eq!(check_manifest_dirs(home.path()), Err(Failure::Unavailable));
}

#[test]
fn malformed_or_unbounded_preferences_cannot_be_written_back() {
    for invalid in [
        json!(null),
        json!(["A", false]),
        json!(["A", "A"]),
        json!([""]),
        json!(["break\nline"]),
    ] {
        assert_eq!(names(invalid), Err(Failure::Invalid));
    }
    assert!(names(json!((0..=MAX_NAMES).map(|i| i.to_string()).collect::<Vec<_>>())).is_err());
}

#[tokio::test]
async fn local_activation_rechecks_root_manifest_version_and_uniqueness() {
    run(async {
        let plan = read(&data()).await.prepare(&plugin("C"), Action::Enable).unwrap();
        let Change::Lifecycle(target) = plan.change else { panic!() };
        let mut local = Inventory {
            plugins: vec![plugin("C")],
            ..Default::default()
        };
        assert_eq!(target.verify_local(&local), Ok(()));
        local.plugins[0].root = true;
        assert_eq!(target.verify_local(&local), Err(Failure::Version));
        local.plugins[0] = plugin("C");
        local.plugins[0].api_version = None;
        assert!(target.verify_local(&local).is_err());
        local.plugins[0] = plugin("C");
        local.plugins[0].version = None;
        assert!(target.verify_local(&local).is_err());
        local.plugins[0] = plugin("C");
        local.unreadable = 1;
        assert!(target.verify_local(&local).is_err());
        local.unreadable = 0;
        local.plugins.push(plugin("C"));
        assert!(target.verify_local(&local).is_err());
    })
    .await;
}

#[tokio::test]
async fn preference_changes_each_use_one_fixed_write_then_read_back() {
    run(async {
        let values = data();
        let state = read(&values).await;
        for (plan, key, value) in [
            (
                state.prepare(&plugin("A"), Action::Hide).unwrap(),
                "hiddenPlugins",
                json!(["X", "B", "A"]),
            ),
            (
                state.prepare(&plugin("B"), Action::Show).unwrap(),
                "hiddenPlugins",
                json!(["X"]),
            ),
            (
                state.prepare(&plugin("A"), Action::MoveUp).unwrap(),
                "pluginOrder",
                json!(["C", "A", "X", "B"]),
            ),
            (
                state.prepare(&plugin("C"), Action::MoveDown).unwrap(),
                "pluginOrder",
                json!(["B", "C", "X", "A"]),
            ),
            (state.set_alphabetical(true).unwrap(), "sortPlugins", json!(true)),
        ] {
            let (mut socket, mut peer) = sockets().await;
            let mut next = values.clone();
            next[key] = value.clone();
            let server = async {
                peer.snapshot(&values).await;
                let id = peer.expect("utilities/settings/set", json!([key, value])).await;
                peer.answer(id, &Value::Null).await;
                peer.snapshot(&next).await;
            };
            let (out, ()) = tokio::join!(plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT), server);
            let Outcome::Verified(after) = out.unwrap() else {
                panic!("missing readback")
            };
            assert_eq!(after, read(&next).await);
        }
    })
    .await;
}

#[tokio::test]
async fn enable_disable_and_reload_require_matching_event_and_readback() {
    run(async {
        let values = data();
        let state = read(&values).await;
        for (name, action, route) in [
            ("C", Action::Enable, "utilities/enable_plugin"),
            ("A", Action::Disable, "utilities/disable_plugin"),
            ("B", Action::Reload, "loader/reload_plugin"),
        ] {
            let plan = state.prepare(&plugin(name), action).unwrap();
            let (mut socket, mut peer) = sockets().await;
            let mut next = values.clone();
            let server = async {
                peer.snapshot(&values).await;
                let id = peer.expect(route, json!([name])).await;
                if action == Action::Disable {
                    next["disabled_plugins"] = json!(["C", "A"]);
                    peer.send(json!({"type":5,"event":"loader/disable_plugin","args":[name]}))
                        .await;
                }
                peer.answer(id, &Value::Null).await;
                if action != Action::Disable {
                    if action == Action::Enable {
                        next["disabled_plugins"] = json!([]);
                    }
                    peer.send(json!({"type":5,"event":"loader/import_plugin","args":[name,"1",1,true,15000]}))
                        .await;
                }
                peer.snapshot(&next).await;
            };
            let (out, ()) = tokio::join!(plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT), server);
            let Outcome::Verified(after) = out.unwrap() else {
                panic!("not verified")
            };
            assert_eq!(after, read(&next).await);
        }
    })
    .await;
}

#[tokio::test]
async fn stale_plan_or_failed_native_gate_never_dispatches() {
    run(async {
        let state = read(&data()).await;
        for stale in [false, true] {
            let (mut socket, mut peer) = sockets().await;
            let mut before = data();
            if stale {
                before["hiddenPlugins"] = json!([]);
            }
            let plan = state.prepare(&plugin("A"), Action::Disable).unwrap();
            let worker = async {
                let result = plan
                    .apply_on(&mut socket, async { Err(Failure::Steam) }, LIMIT_TEST, SHORT)
                    .await;
                assert!(matches!(
                    (stale, result),
                    (true, Err(Failure::Unavailable)) | (false, Err(Failure::Steam))
                ));
                drop(socket);
            };
            tokio::join!(worker, async {
                peer.snapshot(&before).await;
                peer.closed().await;
            });
        }
    })
    .await;
}

#[tokio::test]
async fn queue_ack_alone_is_not_a_verified_reload() {
    run(async {
        let state = read(&data()).await;
        let plan = state.prepare(&plugin("A"), Action::Reload).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let worker = async {
            assert!(matches!(
                plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT).await,
                Ok(Outcome::Queued)
            ));
            drop(socket);
        };
        tokio::join!(worker, async {
            peer.snapshot(&data()).await;
            let id = peer.expect("loader/reload_plugin", json!(["A"])).await;
            peer.answer(id, &Value::Null).await;
            peer.closed().await;
        });
    })
    .await;
}

#[tokio::test]
async fn lost_error_timeout_and_mismatched_readback_never_repeat_a_write() {
    run(async {
        let state = read(&data()).await;
        for mode in ["lost", "timeout", "rejected", "changed", "wrong-event"] {
            let plan = state.prepare(&plugin("A"), Action::Hide).unwrap();
            let (mut socket, mut peer) = sockets().await;
            let worker = async {
                let outcome = plan.apply_on(&mut socket, async { Ok(()) }, SHORT, SHORT).await;
                assert!(matches!(outcome, Ok(Outcome::Unknown)));
                drop(socket);
            };
            let server = async move {
                peer.snapshot(&data()).await;
                let id = peer
                    .expect("utilities/settings/set", json!(["hiddenPlugins", ["X", "B", "A"]]))
                    .await;
                match mode {
                    "lost" => return,
                    "timeout" => {}
                    "rejected" => {
                        peer.send(json!({"type":-1,"id":id,"error":{"traceback":"private"}})).await;
                        assert_eq!(peer.receive().await, acknowledge(id));
                    }
                    "changed" => {
                        peer.answer(id, &Value::Null).await;
                        peer.snapshot(&data()).await;
                    }
                    _ => {
                        peer.send(json!({"type":5,"event":"loader/import_plugin","args":["B","1"]}))
                            .await
                    }
                }
                peer.closed().await;
            };
            tokio::join!(worker, server);
        }
    })
    .await;
}

#[tokio::test]
async fn native_management_respects_shared_socket_lease() {
    run(async {
        let _lease = CONNECTION.lock().await;
        assert!(matches!(inspect().await, Err(Failure::Busy | Failure::Session)));
    })
    .await;
}

#[tokio::test]
async fn an_import_during_native_preflight_cannot_verify_a_future_reload() {
    run(async {
        let values = data();
        let state = read(&values).await;
        let plan = state.prepare(&plugin("A"), Action::Reload).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let (started, checking) = tokio::sync::oneshot::channel();
        let gate = async {
            started.send(()).unwrap();
            std::future::pending().await
        };
        let worker = async {
            let result = plan.apply_on(&mut socket, gate, LIMIT_TEST, SHORT).await;
            assert!(matches!(result, Err(Failure::Interrupted)));
            drop(socket);
        };
        tokio::join!(worker, async {
            peer.snapshot(&values).await;
            checking.await.unwrap();
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":["A","1"]}))
                .await;
            peer.closed().await;
        });
    })
    .await;
}

#[tokio::test]
async fn disabled_npu_remains_read_only_and_visibility_only_changes_loader_settings() {
    run(async {
        let name = "Odin3 NPU Power";
        let mut values = data();
        values["plugins"][0]["name"] = json!(name);
        values["plugins"][0]["version"] = json!("0.1.1");
        let mut p = plugin(name);
        p.version = Some("0.1.1".into());
        let visible = read(&values).await;
        let plan = visible.prepare(&p, Action::Hide).unwrap();
        let Change::Hidden(names) = &plan.change else {
            panic!("expected only a list preference")
        };
        assert!(names.iter().any(|n| n == name));
        values["disabled_plugins"] = json!(["C", name]);
        let disabled = read(&values).await;
        for action in [Action::Enable, Action::Disable, Action::Reload] {
            assert!(matches!(disabled.prepare(&p, action), Err(Failure::Rejected)));
        }
    })
    .await;
}

#[tokio::test]
async fn snapshot_probe_sends_only_read_only_routes_and_never_calls_plugin_methods() {
    run(async {
        let values = data();
        let (mut client, mut peer) = sockets().await;
        let mut wire = Wire {
            socket: &mut client,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: false,
        };
        let server = async {
            let mut routes = Vec::new();
            let responses = [
                ("updater/get_version_info", &values["version"]),
                ("loader/get_plugins", &values["plugins"]),
                ("utilities/settings/get", &values["pluginOrder"]),
                ("utilities/settings/get", &values["hiddenPlugins"]),
                ("utilities/settings/get", &values["disabled_plugins"]),
                ("utilities/settings/get", &values["sortPlugins"]),
            ];
            for (expected_route, answer) in responses {
                let msg = peer.receive().await;
                let id = msg["id"].as_u64().unwrap();
                let route = msg["route"].as_str().unwrap().to_owned();
                assert_eq!(msg["type"], json!(0));
                assert_eq!(route, expected_route);
                assert!(
                    super::super::is_read_only_probe_route(&route),
                    "probe sent non-read-only route {route}"
                );
                assert_ne!(route, "loader/call_plugin_method");
                routes.push(route);
                peer.answer(id, answer).await;
            }
            routes
        };
        let (snapshot, routes) = tokio::join!(wire.snapshot(), server);
        assert!(snapshot.is_ok());
        assert_eq!(routes.len(), 6);
    })
    .await;
}

#[tokio::test]
async fn call_read_only_rejects_write_requests_without_touching_wire() {
    run(async {
        let (mut client, mut peer) = sockets().await;
        let mut wire = Wire {
            socket: &mut client,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: false,
        };
        let change = Change::Alphabetical(true);
        let result = wire.call_read_only(Request::Write(&change)).await;
        assert_eq!(result, Err(Failure::Rejected));
        drop(client);
        peer.closed().await;
    })
    .await;
}

#[tokio::test]
async fn snapshot_returns_interrupted_on_mid_probe_connection_drop() {
    run(async {
        let values = data();
        let (mut client, mut peer) = sockets().await;
        let mut wire = Wire {
            socket: &mut client,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: false,
        };
        let server = async {
            let id = peer.expect("updater/get_version_info", json!([])).await;
            peer.answer(id, &values["version"]).await;
            let _ = peer.expect("loader/get_plugins", json!([])).await;
            drop(peer);
        };
        let (result, ()) = tokio::join!(wire.snapshot(), server);
        assert_eq!(result, Err(Failure::Interrupted));
    })
    .await;
}

#[test]
fn post_commit_sync_serializes_routes_and_unconditionally_refuses_npu() {
    let import = post_commit_sync_message(PostCommitSync::Import, "CSS Loader", "css-loader", 11).unwrap();
    assert_eq!(
        import,
        json!({"type": 0, "id": 11, "route": "loader/import_plugins", "args": []})
    );
    let reload = post_commit_sync_message(PostCommitSync::Reload, "CSS Loader", "css-loader", 12).unwrap();
    assert_eq!(
        reload,
        json!({"type": 0, "id": 12, "route": "loader/reload_plugin", "args": ["CSS Loader"]})
    );
    let uninstall = post_commit_sync_message(PostCommitSync::Uninstall, "CSS Loader", "css-loader", 13).unwrap();
    assert_eq!(
        uninstall,
        json!({"type": 0, "id": 13, "route": "utilities/uninstall_plugin", "args": ["CSS Loader"]})
    );

    for op in [PostCommitSync::Import, PostCommitSync::Reload, PostCommitSync::Uninstall] {
        for (name, dir) in [
            ("Odin3 NPU Power", "odin3-npu-power"),
            ("Odin3 NPU Power", "safe-dir"),
            ("SafePlugin", "odin3-npu-power"),
            ("SafePlugin", "/run/vela-npu/power/mode"),
            ("/run/vela-npu/power", "safe-dir"),
        ] {
            assert_eq!(
                post_commit_sync_message(op, name, dir, 99),
                Err(Failure::Rejected),
                "expected NPU rejection for op={op:?}, name={name}, dir={dir}"
            );
        }
        assert_eq!(
            post_commit_sync_message(op, "SafePlugin", "../escape", 100),
            Err(Failure::Invalid)
        );
        assert_eq!(
            post_commit_sync_message(op, "SafePlugin", "a/b", 101),
            Err(Failure::Invalid)
        );
    }
}

#[tokio::test]
async fn post_commit_sync_and_backend_route_ignore_interleaved_lifecycle_events() {
    run(async {
        // 1. PostCommitSync::Import sends loader/import_plugins with [] and ignores interleaved type: 5 events.
        let (mut client, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("loader/import_plugins", json!([])).await;
            peer.send(json!({"type": 5, "event": "loader/unload_plugin", "args": ["CSS Loader"]}))
                .await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["CSS Loader", "2.1.0", 1, true, 15000]}))
                .await;
            peer.answer(id, &Value::Null).await;
        };
        let (result, ()) = tokio::join!(
            sync_after_stage_commit_on(&mut client, PostCommitSync::Import, "CSS Loader", "css-loader", LIMIT_TEST),
            server
        );
        assert_eq!(result, Ok(()));

        // 2. PostCommitSync::Reload ignores interleaved type: 5 unload/import broadcasts.
        let (mut client, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("loader/reload_plugin", json!(["CSS Loader"])).await;
            peer.send(json!({"type": 5, "event": "loader/unload_plugin", "args": ["CSS Loader"]}))
                .await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["CSS Loader", "2.1.0", 1, true, 15000]}))
                .await;
            peer.answer(id, &Value::Null).await;
        };
        let (result, ()) = tokio::join!(
            sync_after_stage_commit_on(&mut client, PostCommitSync::Reload, "CSS Loader", "css-loader", LIMIT_TEST),
            server
        );
        assert_eq!(result, Ok(()));

        // 3. call_allowlisted_backend_route ignores interleaved type: 5 lifecycle events and returns the RPC result.
        let (mut client, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("loader/reload_plugin", json!(["CSS Loader"])).await;
            peer.send(json!({"type": 5, "event": "loader/unload_plugin", "args": ["CSS Loader"]}))
                .await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["CSS Loader", "2.1.0", 1, true, 15000]}))
                .await;
            peer.answer(id, &json!({"reloaded": true})).await;
        };
        let (result, ()) = tokio::join!(
            call_allowlisted_backend_route_on(
                &mut client,
                "loader/reload_plugin",
                vec![json!("CSS Loader")],
                LIMIT_TEST
            ),
            server
        );
        assert_eq!(result, Ok(json!({"reloaded": true})));
    })
    .await;
}

#[tokio::test]
async fn wave4_only_supported_api_versions_can_reload_and_disable_remains_available() {
    run(async {
        let state = read(&data()).await;
        let mut p = plugin("A");
        for api in [Some(0), Some(1), Some(2), Some(3)] {
            p.api_version = api;
            let reload = state.prepare(&p, Action::Reload).unwrap();
            assert_eq!(reload.reload_name(), Some("A"));
        }
        for api in [None, Some(4)] {
            p.api_version = api;
            assert!(matches!(state.prepare(&p, Action::Reload), Err(Failure::Version)));
            assert!(state.prepare(&p, Action::Disable).is_ok());
        }
    }).await;
}

#[tokio::test]
async fn w42b_blurred_view_does_not_send_reload_after_connect() {
    run(async {
        let (mut socket, mut peer) = sockets().await;
        let result = staged_reload_write_on(&mut socket, "A", "a", "1", None, SHORT, std::future::ready(Ok(())), || false).await;
        assert_eq!(result, Err(Failure::Session));
        assert!(timeout(SHORT, peer.0.next()).await.is_err());
    }).await;
}

#[tokio::test]
async fn wave4_staged_reload_needs_import_and_readback_not_merely_a_queue_ack() {
    run(async {
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("loader/reload_plugin", json!(["A"])).await;
            peer.send(json!({"type":5,"event":"loader/unload_plugin","args":["A"]})).await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":["A","1"]})).await;
            peer.snapshot(&data()).await;
        };
        let (result, ()) = tokio::join!(staged_reload_write_on(&mut socket, "A", "a", "1", None, LIMIT_TEST, std::future::ready(Ok(())), || true), server);
        assert_eq!(result, Ok(ReloadWriteReceipt::ConfirmedBackendUnknown));
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("loader/reload_plugin", json!(["A"])).await;
            peer.answer(id, &Value::Null).await;
        };
        let (result, ()) = tokio::join!(staged_reload_write_on(&mut socket, "A", "a", "1", None, SHORT, std::future::ready(Ok(())), || true), server);
        assert_eq!(result, Err(Failure::Timeout));
    }).await;
}

// Even a matching candidate import cannot be accepted before the staged
// upgrade has sent its own reload.
#[tokio::test]
async fn d0411_staged_upgrade_preflight_lifecycle_event_invalidates_before_reload() {
    run(async {
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            let _ = peer.expect("updater/get_version_info", json!([])).await;
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":["A","2"]})).await;
            peer.closed().await;
        };
        let client = async move {
            staged_reload_write_on(&mut socket, "A", "a", "2", Some("1"), LIMIT_TEST, std::future::ready(Ok(())), || true).await
        };
        let (result, ()) = tokio::join!(client, server);
        assert_eq!(result, Err(Failure::Interrupted));
    }).await;
}

#[tokio::test]
async fn d0411_upgrade_disk_gate_rejects_lifecycle_event_on_dispatch_socket() {
    run(async {
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&data()).await;
            // Source read agreed; while the independent disk read is pending,
            // an unsolicited event must invalidate, not confirm, the reload.
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":["A","2"]})).await;
            peer.closed().await;
        };
        let client = async move {
            staged_reload_write_on(
                &mut socket, "A", "a", "2", Some("1"), LIMIT_TEST,
                std::future::pending::<Result<(), Failure>>(), || true,
            ).await
        };
        let (result, ()) = tokio::join!(client, server);
        assert_eq!(result, Err(Failure::Interrupted));
    }).await;
}

#[tokio::test]
async fn d0411_upgrade_retired_view_after_disk_gate_does_not_dispatch() {
    run(async {
        let (mut socket, mut peer) = sockets().await;
        let active = std::sync::atomic::AtomicBool::new(true);
        let active_ref = &active;
        let server = async {
            peer.snapshot(&data()).await;
            peer.closed().await;
        };
        let client = async move {
            staged_reload_write_on(
                &mut socket, "A", "a", "2", Some("1"), LIMIT_TEST,
                async {
                    active_ref.store(false, std::sync::atomic::Ordering::Release);
                    Ok(())
                },
                || active_ref.load(std::sync::atomic::Ordering::Acquire),
            ).await
        };
        let (result, ()) = tokio::join!(client, server);
        assert_eq!(result, Err(Failure::Session));
    }).await;
}

pub(in super::super::super) async fn d0411_reload_refused_on_loopback(
    name: &str, dir: &str, candidate: &str, source: &str, before: &Value,
    verify_published: impl Future<Output = Result<(), Failure>>,
    view_active: impl FnOnce() -> bool,
) -> Result<ReloadWriteReceipt, Failure> {
    let (mut socket, mut peer) = sockets().await;
    let server = async {
        peer.snapshot(before).await;
        peer.closed().await;
    };
    let client = async move {
        staged_reload_write_on(
            &mut socket, name, dir, candidate, Some(source), LIMIT_TEST, verify_published, view_active,
        ).await
    };
    let (receipt, ()) = timeout(LIMIT_TEST + Duration::from_secs(2), async {
        tokio::join!(client, server)
    }).await.expect("D04.11 isolated preflight stalled");
    receipt
}

// D04.11's native staging harness uses the same wire parser as these tests.
// The private peer validates one actual reload, then expects closure, not a replay.
pub(in super::super::super) async fn d0411_reload_on_loopback(
    name: &str, dir: &str, version: &str, values: &Value, emit_import: bool,
    upgrade_before: Option<(&str, &Value)>,
    verify_published: impl Future<Output = Result<(), Failure>>,
    before_ack: impl FnOnce(), view_active: impl FnOnce() -> bool,
) -> Result<ReloadWriteReceipt, Failure> {
    let (mut socket, mut peer) = sockets().await;
    let server = async {
        if let Some((_, before)) = upgrade_before {
            peer.snapshot(before).await;
        }
        let id = peer.expect("loader/reload_plugin", json!([name])).await;
        before_ack();
        peer.answer(id, &Value::Null).await;
        if emit_import {
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":[name,version]})).await;
            peer.snapshot(values).await;
        }
        peer.closed().await;
    };
    let client = async move {
        let limit = if emit_import { LIMIT_TEST } else { Duration::from_secs(1) };
        staged_reload_write_on(
            &mut socket, name, dir, version, upgrade_before.map(|(source, _)| source),
            limit, verify_published, view_active,
        ).await
    };
    let (receipt, ()) = timeout(LIMIT_TEST + Duration::from_secs(2), async {
        tokio::join!(client, server)
    }).await.expect("D04.11 isolated Loader exchange stalled");
    receipt
}

pub(in super::super::super) async fn d0411_inspect_on_loopback(values: &Value) -> Result<Snapshot, Failure> {
    timeout(LIMIT_TEST, read(values)).await.map_err(|_| Failure::Timeout)
}

#[test]
fn qa_agy007_manage_timeouts_exceed_legacy_5s_and_stay_bounded() {
    assert!(READ_TIMEOUT >= Duration::from_secs(10) && READ_TIMEOUT <= Duration::from_secs(15));
    assert!(WRITE_TIMEOUT >= Duration::from_secs(20) && WRITE_TIMEOUT <= Duration::from_secs(30));
    assert!(EVENT_TIMEOUT >= Duration::from_secs(5) && EVENT_TIMEOUT <= Duration::from_secs(12));
}

#[tokio::test]
async fn w92_a5_disable_enable_reload_and_list_refresh_tolerates_idless_frames_and_recovers_memory_disabled() {
    run(async {
        let mut base = data();
        base["disabled_plugins"] = json!([]);
        let initial = read(&base).await;

        // 1. Disable -> list refresh -> Enable -> Reload with interleaved benign
        // id-less broadcast frames from Decky Loader v3.3.1.
        let disable_plan = initial.prepare(&plugin("A"), Action::Disable).unwrap();
        let mut after_disable_json = base.clone();
        after_disable_json["disabled_plugins"] = json!(["A"]);
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&base).await;
            let id = peer.expect("utilities/disable_plugin", json!(["A"])).await;
            peer.send(json!({"type": 3, "event": "heartbeat"})).await;
            peer.send(json!({"type": 4, "id": null})).await;
            peer.send(json!({"type": 5, "event": "loader/disable_plugin", "args": ["A"]}))
                .await;
            peer.answer(id, &Value::Null).await;
            peer.snapshot(&after_disable_json).await;
        };
        let (out, ()) = tokio::join!(
            disable_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        let Outcome::Verified(disabled_snap) = out.unwrap() else {
            panic!("disable with benign id-less frames must verify cleanly");
        };
        assert!(disabled_snap.plugins().iter().any(|p| p.name == "A" && p.disabled));

        // Enable round-trip from the disabled snapshot.
        let enable_plan = disabled_snap.prepare(&plugin("A"), Action::Enable).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&after_disable_json).await;
            let id = peer.expect("utilities/enable_plugin", json!(["A"])).await;
            peer.send(json!({"type": 4})).await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["A", "1", 1, true, 15000]}))
                .await;
            peer.snapshot(&base).await;
        };
        let (out, ()) = tokio::join!(
            enable_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        let Outcome::Verified(enabled_snap) = out.unwrap() else {
            panic!("enable after disable must verify cleanly");
        };
        assert!(enabled_snap.plugins().iter().any(|p| p.name == "A" && !p.disabled));

        // Reload round-trip after re-enable (unload -> import -> readback).
        let reload_plan = enabled_snap.prepare(&plugin("A"), Action::Reload).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&base).await;
            let id = peer.expect("loader/reload_plugin", json!(["A"])).await;
            peer.send(json!({"type": 5, "event": "loader/unload_plugin", "args": ["A"]}))
                .await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["A", "1", 1, true, 15000]}))
                .await;
            peer.snapshot(&base).await;
        };
        let (out, ()) = tokio::join!(
            reload_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        assert!(matches!(out, Ok(Outcome::Verified(_))));

        // 2. Enable recovery when a plugin was disabled in memory only
        // (`memory_disabled == true`, absent from `disabled_plugins`).
        let mut mem_disabled_json = base.clone();
        mem_disabled_json["plugins"][0]["disabled"] = json!(true);
        let mem_disabled_snap = read(&mem_disabled_json).await;
        assert_eq!(
            mem_disabled_snap.plugin_loader_state("A", Some("1")),
            PluginLoaderState::StateInconsistent {
                memory_disabled: true,
                saved_disabled: false,
            }
        );
        let recover_plan = mem_disabled_snap.prepare(&plugin("A"), Action::Enable).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&mem_disabled_json).await;
            let id = peer.expect("utilities/enable_plugin", json!(["A"])).await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["A", "1", 1, true, 15000]}))
                .await;
            peer.snapshot(&base).await;
        };
        let (out, ()) = tokio::join!(
            recover_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        let Outcome::Verified(recovered) = out.unwrap() else {
            panic!("enable recovery from memory-disabled inconsistent state must verify");
        };
        assert_eq!(
            recovered.plugin_loader_state("A", Some("1")),
            PluginLoaderState::EnabledConsistent
        );

        // 3. Malformed id-less RPC reply (type 1 without id) still fails closed.
        let (mut client, mut peer) = sockets().await;
        let mut wire = Wire {
            socket: &mut client,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: false,
        };
        let (res, ()) = tokio::join!(wire.snapshot(), async {
            let _ = peer.expect("updater/get_version_info", json!([])).await;
            peer.send(json!({"type": 1, "result": {"current": "v3.3.1"}}))
                .await;
        });
        assert_eq!(res, Err(Failure::Invalid));
    })
    .await;
}

#[tokio::test]
async fn w92_a5_staged_reload_exits_promptly_when_disarmed_by_conflicting_lifecycle_event() {
    run(async {
        for bad_event in [
            json!({"type": 5, "event": "loader/import_plugin", "args": ["A", "1"]}),
            json!({"type": 5, "event": "loader/disable_plugin", "args": ["A"]}),
            json!({"type": 5, "event": "loader/import_plugin", "args": ["B", "1"]}),
        ] {
            let (mut socket, mut peer) = sockets().await;
            let started = std::time::Instant::now();
            let server = async {
                let id = peer.expect("loader/reload_plugin", json!(["A"])).await;
                peer.answer(id, &Value::Null).await;
                peer.send(bad_event).await;
                peer.closed().await;
            };
            let client = async move {
                // Give a large 10s write limit: if disarmed wait hung until
                // timeout, this would return Timeout after 10s instead of
                // returning Unavailable immediately.
                staged_reload_write_on(
                    &mut socket,
                    "A",
                    "a",
                    "2",
                    None,
                    Duration::from_secs(10),
                    std::future::ready(Ok(())),
                    || true,
                )
                .await
            };
            let (res, ()) = tokio::join!(client, server);
            assert_eq!(res, Err(Failure::Unavailable));
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "disarmed staged reload must fail promptly instead of waiting for WRITE_TIMEOUT"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn root_plugin_reload_and_enable_route_cleanly_over_loader_ws_rpc_while_npu_stays_rejected() {
    run(async {
        let values = json!({
            "version": {"current": "v3.3.1"},
            "plugins": [
                {"name": "Armada Emulation", "version": "0.1.2", "load_type": 1, "disabled": false},
                {"name": "Armada Store", "version": "0.1.5", "load_type": 1, "disabled": false},
                {"name": "Odin3 NPU Power", "version": "0.1.1", "load_type": 1, "disabled": false}
            ],
            "pluginOrder": [],
            "hiddenPlugins": [],
            "disabled_plugins": ["Armada Store"],
            "sortPlugins": false
        });
        let state = read(&values).await;

        let mut emul = plugin("Armada Emulation");
        emul.version = Some("0.1.2".into());
        emul.root = true;
        let reload_plan = state.prepare(&emul, Action::Reload).unwrap();
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&values).await;
            let id = peer.expect("loader/reload_plugin", json!(["Armada Emulation"])).await;
            peer.send(json!({"type": 5, "event": "loader/unload_plugin", "args": ["Armada Emulation"]}))
                .await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["Armada Emulation", "0.1.2", 1, true, 15000]}))
                .await;
            peer.snapshot(&values).await;
        };
        let (out, ()) = tokio::join!(
            reload_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        assert!(matches!(out, Ok(Outcome::Verified(_))));

        let mut store = plugin("Armada Store");
        store.version = Some("0.1.5".into());
        store.root = true;
        let enable_plan = state.prepare(&store, Action::Enable).unwrap();
        let mut after_enable = values.clone();
        after_enable["disabled_plugins"] = json!([]);
        let (mut socket, mut peer) = sockets().await;
        let server = async {
            peer.snapshot(&values).await;
            let id = peer.expect("utilities/enable_plugin", json!(["Armada Store"])).await;
            peer.answer(id, &Value::Null).await;
            peer.send(json!({"type": 5, "event": "loader/import_plugin", "args": ["Armada Store", "0.1.5", 1, true, 15000]}))
                .await;
            peer.snapshot(&after_enable).await;
        };
        let (out, ()) = tokio::join!(
            enable_plan.apply_on(&mut socket, async { Ok(()) }, LIMIT_TEST, SHORT),
            server
        );
        assert!(matches!(out, Ok(Outcome::Verified(_))));

        // Odin3 NPU Power with root=true remains strictly rejected for all lifecycle actions.
        let mut npu = plugin("Odin3 NPU Power");
        npu.version = Some("0.1.1".into());
        npu.root = true;
        for action in [Action::Enable, Action::Disable, Action::Reload] {
            assert!(matches!(state.prepare(&npu, action), Err(Failure::Rejected)));
        }

        // Unsupported API on a root plugin remains rejected with Failure::Version.
        emul.api_version = Some(4);
        assert!(matches!(state.prepare(&emul, Action::Reload), Err(Failure::Version)));
    })
    .await;
}

#[tokio::test]
async fn refresh_order_is_deterministic_for_case_variants_and_unlisted_plugins() {
    run(async {
        let forward = json!([
            {"name":"alpha","version":"1","load_type":1,"disabled":false},
            {"name":"Alpha","version":"1","load_type":1,"disabled":false},
            {"name":"UnlistedB","version":"1","load_type":1,"disabled":false},
            {"name":"UnlistedA","version":"1","load_type":1,"disabled":false}
        ]);
        let reversed = json!([
            {"name":"UnlistedA","version":"1","load_type":1,"disabled":false},
            {"name":"UnlistedB","version":"1","load_type":1,"disabled":false},
            {"name":"Alpha","version":"1","load_type":1,"disabled":false},
            {"name":"alpha","version":"1","load_type":1,"disabled":false}
        ]);
        for alphabetical in [true, false] {
            let mut a = data();
            a["plugins"] = forward.clone();
            a["pluginOrder"] = json!(["alpha", "Alpha"]);
            a["disabled_plugins"] = json!([]);
            a["hiddenPlugins"] = json!([]);
            a["sortPlugins"] = json!(alphabetical);
            let mut b = a.clone();
            b["plugins"] = reversed.clone();
            let first = read(&a).await;
            let second = read(&b).await;
            let names_first: Vec<&str> = first.plugins().iter().map(|p| p.name.as_str()).collect();
            let names_second: Vec<&str> = second.plugins().iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names_first, names_second);
            if alphabetical {
                assert_eq!(names_first, ["Alpha", "alpha", "UnlistedA", "UnlistedB"]);
            } else {
                // Unlisted plugins sort before listed ones with a total tie-break.
                assert_eq!(names_first, ["UnlistedA", "UnlistedB", "alpha", "Alpha"]);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn duplicate_plugin_names_fail_closed_in_wire_and_snapshot_queries() {
    run(async {
        let mut dup_values = data();
        dup_values["plugins"] = json!([
            {"name":"Same","version":"1","load_type":1,"disabled":false},
            {"name":"Same","version":"2","load_type":1,"disabled":false}
        ]);
        let (mut client, mut peer) = sockets().await;
        let server = async {
            let id = peer.expect("updater/get_version_info", json!([])).await;
            peer.answer(id, &dup_values["version"]).await;
            let id = peer.expect("loader/get_plugins", json!([])).await;
            peer.answer(id, &dup_values["plugins"]).await;
            peer.closed().await;
        };
        let (res, ()) = tokio::join!(async {
            let out = {
                let mut wire = Wire {
                    socket: &mut client,
                    expected: None,
                    observed: false,
                    ignore_unsolicited_lifecycle_events: false,
                };
                wire.snapshot().await
            };
            drop(client);
            out
        }, server);
        assert_eq!(res, Err(Failure::Invalid));

        // Even a synthetically constructed Snapshot with duplicate names must fail closed.
        let snapshot = Snapshot::test_snapshot(
            "v3.3.1",
            vec![
                Entry { name: "Same".into(), version: Some("1".into()), hidden: false, disabled: false },
                Entry { name: "Same".into(), version: Some("2".into()), hidden: false, disabled: false },
                Entry { name: "Other".into(), version: Some("1".into()), hidden: false, disabled: false },
            ],
            false,
        );
        assert_eq!(snapshot.plugin_loader_state("Same", Some("1")), PluginLoaderState::NotListed);
        assert!(!snapshot.lists_consistent_version("Same", "1"));
        assert!(matches!(snapshot.prepare(&plugin("Same"), Action::Disable), Err(Failure::Unavailable)));
        assert!(matches!(snapshot.prepare(&plugin("Other"), Action::MoveUp), Err(Failure::Unavailable)));
        assert_eq!(snapshot.plugin_loader_state("Other", Some("1")), PluginLoaderState::EnabledConsistent);
    })
    .await;
}
