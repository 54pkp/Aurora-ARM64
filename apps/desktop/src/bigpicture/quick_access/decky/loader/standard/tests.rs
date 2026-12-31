//! Private ephemeral loopback pairs. Never authenticate or contact a Loader.
use super::super::{check_frontend_slot, inventory_exchange, list};
use super::*;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::protocol::Role;

const NAME: &str = "Sample";
const VERSION: &str = "1.0.0";

fn identity() -> Identity {
    Identity {
        name: NAME.to_owned(),
        version: VERSION.to_owned(),
        api_version: 1,
        root: false,
    }
}

fn inventory() -> Value {
    json!([{"name":NAME, "version":VERSION, "disabled":false, "load_type":1}])
}

#[test]
fn reject_unverified_metadata_before_connecting() {
    let mut plugin = Plugin {
        name: NPU.into(),
        version: Some("0.1.1".into()),
        api_version: Some(1),
        root: true,
        status: Status::Loaded,
        loaded_version: Some("0.1.1".into()),
    };
    assert!(Identity::from_plugin(&plugin, true).is_ok());
    plugin.status = Status::Disabled;
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Unavailable)));
    plugin.status = Status::Unknown;
    plugin.version = Some("0.1.2".into());
    plugin.loaded_version = None;
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
    plugin.name = NAME.into();
    plugin.api_version = None;
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
    plugin.api_version = Some(1);
    plugin.loaded_version = Some("different".into());
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));

    // Bidi/zero-width labels can never become a trusted plugin identity.
    plugin.name = "Bad\u{202e}Name".into();
    plugin.version = Some(VERSION.into());
    plugin.loaded_version = Some(VERSION.into());
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Invalid)));
    plugin.name = "Bad\u{200b}Name".into();
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Invalid)));

    plugin.name = NAME.into();
    plugin.version = Some("1.0\u{202e}".into());
    plugin.loaded_version = None;
    assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
}

#[test]
fn reject_other_frontends_before_websocket_upgrade() {
    let check = |row: &str| check_frontend_slot(&format!("sl local_address rem_address st\n{row}\n"), 0x8135);
    assert_eq!(check("0: 0100007F:0539 00000000:0000 0A"), Ok(false));
    assert_eq!(check("1: 0100007F:0539 0100007F:8135 01"), Ok(true));
    assert_eq!(check("2: 0100007F:0539 0100007F:8234 06"), Ok(false));
    assert_eq!(
        check("3: 0000000000000000FFFF00000100007F:0539 0000000000000000FFFF00000100007F:8135 01"),
        Ok(true)
    );
    assert_eq!(check("3: 0100007F:0539 0100007F:8136 01"), Err(Failure::Busy));
    assert_eq!(check("4: 0100007F:0539 0200007F:8135 01"), Err(Failure::Busy));
    assert_eq!(
        check("5: 00000000000000000000000001000000:0539 00000000000000000000000001000000:8135 01"),
        Err(Failure::Busy)
    );
    assert_eq!(check_frontend_slot("", 1), Err(Failure::Session));
    assert_eq!(check("truncated"), Err(Failure::Session));
}

#[test]
fn require_unique_active_modern_backend_and_matching_version() {
    let id = identity();
    let item = inventory()[0].take();
    assert_eq!(id.verify(inventory()), Ok(()));
    assert_eq!(id.verify(json!([])), Err(Failure::Unavailable));
    assert_eq!(id.verify(json!([item, item])), Err(Failure::Invalid));
    for (field, value, error) in [
        ("version", json!("1.0.1"), Failure::Version),
        ("version", Value::Null, Failure::Version),
        ("load_type", json!(0), Failure::Version),
        ("disabled", json!(true), Failure::Unavailable),
        ("disabled", Value::Null, Failure::Invalid),
        ("name", json!("sample"), Failure::Unavailable),
    ] {
        let mut changed = inventory();
        changed[0][field] = value;
        assert_eq!(id.verify(changed), Err(error));
    }
}

#[test]
fn never_trust_method_names_or_web_activation_flags() {
    let mut id = identity();
    for bad in [
        "",
        " x",
        "_main",
        "__init__",
        "loader/reload_plugin",
        "exec\n",
        "a.b",
        "a:b",
        "4x",
        &"a".repeat(129),
    ] {
        assert_eq!(id.access(bad, &[]), Access::Denied);
    }
    for name in ["Armada Control", "LSFG-VK + SGSR", NAME] {
        id.name = name.to_owned();
        for root in [true, false] {
            id.root = root;
            for method in [
                "get_status",
                "get_panel_state",
                "get_initial_config",
                "get_webdav_config",
                "patch_tweaks",
                "apply",
            ] {
                assert_eq!(id.access(method, &[]), Access::Confirm);
                assert_eq!(id.access(method, &[json!({"activated":true})]), Access::Confirm);
            }
        }
    }
    id.name = "Vela".to_owned();
    assert_eq!(id.access("set_npu_power_mode", &[]), Access::Denied);
    id.name = NPU.to_owned();
    id.version = "0.1.1".to_owned();
    assert_eq!(id.access("get_npu_status", &[]), Access::ReadOnly);
    assert_eq!(id.access("get_npu_status", &[json!([])]), Access::Denied);
    for method in ["set_npu_profile", "set_vela_service_enabled", "get_other"] {
        assert_eq!(id.access(method, &[]), Access::Denied);
    }
}

// Read each ack before accepting a subsequent request, so replay,
// unrelated acknowledgements and FULL_SYNC fail.
struct Peer(Socket, Value);

impl Peer {
    async fn read(&mut self) -> Value {
        let Some(Ok(Message::Text(data))) = self.0.next().await else {
            panic!("expected JSON")
        };
        serde_json::from_str(&data).unwrap()
    }

    async fn send(&mut self, msg: Value) {
        self.0.send(Message::Text(msg.to_string().into())).await.unwrap();
    }

    async fn answer(&mut self, id: u64, result: Value) {
        self.send(json!({"type":1,"id":id,"result":result})).await;
        assert_eq!(self.read().await, acknowledge(id));
    }

    async fn verify(&mut self, disabled: Value) {
        let msg = self.read().await;
        let id = msg["id"].as_u64().unwrap();
        assert_eq!(msg, inventory_call(id));
        self.answer(id, self.1.clone()).await;
        let check = self.read().await;
        let next = check["id"].as_u64().unwrap();
        assert_ne!(id, next);
        assert_eq!(
            check,
            json!({"type":0,"id":next,"route":"utilities/settings/get","args":["disabled_plugins",[]]})
        );
        self.answer(next, disabled).await;
    }

    async fn closed(&mut self) {
        assert!(matches!(self.0.next().await, None | Some(Err(_) | Ok(Message::Close(_)))));
    }
}

async fn allow() -> Result<(), Failure> {
    Ok(())
}

async fn pair() -> (Session, Peer) {
    pair_with(identity()).await
}

async fn sockets(list: Value) -> (Socket, Peer) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
    let (client, server) = (client.unwrap(), server.unwrap().0);
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
    let socket = Socket::from_raw_socket(client, Role::Client, None).await;
    (socket, Peer(Socket::from_raw_socket(server, Role::Server, None).await, list))
}

async fn pair_with(plugin: Identity) -> (Session, Peer) {
    pair_until(plugin, std::future::pending()).await
}

async fn pair_until(plugin: Identity, revoked: impl Future<Output = ()> + Send + 'static) -> (Session, Peer) {
    let lease = CONNECTION.lock().await;
    let list = json!([{"name":plugin.name,"version":plugin.version,"disabled":false,"load_type":1}]);
    let (socket, mut peer) = sockets(list).await;
    let (session, ()) = tokio::join!(start(plugin, socket, lease, allow, revoked), peer.verify(json!([])));
    (session.unwrap(), peer)
}

#[tokio::test]
async fn current_disk_and_loader_confirmation_are_both_required_to_open() {
    run(async {
        for local in [Ok(()), Err(Failure::Unavailable)] {
            let lease = CONNECTION.lock().await;
            let (socket, mut peer) = sockets(inventory()).await;
            let (result, ()) = tokio::join!(
                start_with_local_check(identity(), socket, lease, allow,
                    std::future::pending(), Some(std::future::ready(local))),
                peer.verify(json!([])),
            );
            if local.is_ok() {
                result.unwrap().close().await;
            } else {
                assert!(matches!(result, Err(Failure::Unavailable)));
            }
            peer.closed().await;
        }
    }).await;
}

#[tokio::test]
async fn unload_during_final_disk_observation_retires_opening_without_a_session() {
    run(async {
        let lease = CONNECTION.lock().await;
        let (socket, mut peer) = sockets(inventory()).await;
        let (read_started, start_rx) = oneshot::channel();
        let local = async {
            let _ = read_started.send(());
            std::future::pending::<Result<(), Failure>>().await
        };
        let (result, ()) = tokio::join!(
            start_with_local_check(identity(), socket, lease, allow,
                std::future::pending(), Some(local)),
            async {
                peer.verify(json!([])).await;
                start_rx.await.unwrap();
                peer.send(json!({"type":5,"event":"loader/unload_plugin","args":[identity().name]})).await;
                peer.closed().await;
            },
        );
        assert!(matches!(result, Err(Failure::Unavailable)));
    }).await;
}

async fn run(test: impl Future<Output = ()>) {
    timeout(Duration::from_secs(5), test).await.expect("mock stalled");
}

#[tokio::test]
async fn inventory_socket_only_requests_the_list_and_acknowledges_its_own_reply() {
    run(async {
        let (mut client, mut peer) = sockets(inventory()).await;
        let (loaded, ()) = tokio::join!(inventory_exchange(&mut client), async {
            let msg = peer.read().await;
            let id = msg["id"].as_u64().unwrap();
            assert_eq!(msg, inventory_call(id));
            peer.send(json!({"type":5,"event":"loader/import_plugin","args":[NAME]}))
                .await;
            peer.send(json!({"type":1,"id":id+1,"result":[]})).await;
            peer.answer(id, inventory()).await;
        });
        assert_eq!(loaded, decode_inventory(inventory()));
        drop(client);
        peer.closed().await;
    })
    .await;
}

#[test]
fn npu_read_requires_exact_version_and_active_loader_entry() {
    let plugin = Identity {
        name: NPU.into(),
        version: "0.1.1".into(),
        api_version: 1,
        root: true,
    };
    let mut list = json!([{"name":NPU,"version":"0.1.2","disabled":false,"load_type":1}]);
    assert_eq!(plugin.verify(list.clone()), Err(Failure::Version));
    list[0]["version"] = json!("0.1.1");
    assert_eq!(plugin.verify(list.clone()), Ok(()));
    list[0]["disabled"] = json!(true);
    assert_eq!(plugin.verify(list), Err(Failure::Unavailable));
    assert_eq!(plugin.verify(json!([])), Err(Failure::Unavailable));
}

#[tokio::test]
async fn audited_read_permission_is_per_version_and_cannot_grant_root_or_private_access() {
    run(async {
        for root in [true, false] {
            let (mut session, mut peer) = pair_with(Identity { root, ..identity() }).await;
            session.set_reviewed_reads(&[
                (NAME, VERSION, "snapshot"),
                (NAME, "other", "get_state"),
                ("Different", VERSION, "read"),
                (NAME, VERSION, "_main"),
            ]);
            assert_eq!(session.access("_main", &[]), Access::Denied);
            assert_eq!(session.access("snapshot", &[Value::Null]), Access::Confirm);
            assert_eq!(session.access("get_state", &[]), Access::Confirm);
            assert_eq!(session.access("read", &[]), Access::Confirm);
            let call = session.call("snapshot", vec![], Approval::Automatic);
            if root {
                assert_eq!(call.await, Err(Failure::Rejected));
            } else {
                let (result, ()) = tokio::join!(call, async {
                    peer.verify(json!([])).await;
                    let msg = peer.read().await;
                    assert_eq!(msg["args"], json!([NAME, "snapshot"]));
                    peer.answer(msg["id"].as_u64().unwrap(), json!(7)).await;
                });
                assert_eq!(result, Ok(json!(7)));
            }
            tokio::join!(session.close(), peer.closed());
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_or_unavailable_npu_writes_never_use_the_loader_rpc() {
    run(async {
        let plugin = Identity {
            name: NPU.into(),
            version: "0.1.1".into(),
            api_version: 1,
            root: true,
        };
        let (session, mut peer) = pair_with(plugin).await;
        for (seq, method, args) in [
            (1, "set_npu_profile", vec![json!("example")]),
            (2, "set_vela_service_enabled", vec![json!("false")]),
            (3, "get_npu_status", vec![Value::Null]),
        ] {
            assert_eq!(
                session.call(method, args, Approval::Confirmed(seq)).await,
                Err(Failure::Rejected)
            );
        }
        assert_eq!(session.access("set_vela_service_enabled", &[json!(false)]), Access::Confirm);
        assert_eq!(session.call("set_vela_service_enabled", vec![json!(false)], Approval::Automatic).await, Err(Failure::Rejected));
        assert_eq!(session.call("set_vela_service_enabled", vec![json!(false)], Approval::Confirmed(4)).await, Err(Failure::Unavailable));
        let (result, ()) = tokio::join!(session.call("get_npu_status", vec![], Approval::Automatic), async {
            peer.verify(json!([])).await;
            let msg = peer.read().await;
            let id = msg["id"].as_u64().unwrap();
            assert_eq!(
                msg,
                json!({"type":0,"id":id,"route":"loader/call_plugin_method","args":[NPU,"get_npu_status"]})
            );
            peer.answer(id, json!({"active":false})).await;
        });
        assert_eq!(result, Ok(json!({"active":false})));
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

// ---------------------------------------------------------------------------
// Wave 51: default (strict_consent == false) full local allow.
// Every installed plugin name/version/root may call every method, including
// the former reserved NPU, outbound, update, management and termination names.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wave51_default_full_local_allow_dispatches_every_method_identity_and_root() {
    timeout(Duration::from_secs(60), async {
        for (name, version, api, root) in [
            ("Brand New Unknown Plugin", "9.9.9-beta", 1, false),
            ("Another Unknown Root Plugin", "0.0.1", 1, true),
            ("Armada Control", "0.1.0", 1, true),
            ("Armada Store", "0.2.0", 1, true),
            ("Vela", "0.25.1", 1, false),
            ("LSFG-VK + SGSR", "1.0.4", 1, true),
            ("Decky Clash ARM64", "1.3.4", 1, false),
            ("Odin3 NPU Power", "0.1.1", 1, true),
            ("Legacy API Zero Plugin", "1.0.0", 0, false),
        ] {
            let plugin = Identity { name: name.into(), version: version.into(), api_version: api, root };
            let (mut session, mut peer) = pair_with(plugin).await;
            session.set_strict_consent(false);
            assert_eq!(session.access("get_status", &[]), Access::Allow, "{name}");
            assert_eq!(session.access("set_anything", &[json!({"x": 1})]), Access::Allow, "{name}");
            let cases: Vec<(&str, Vec<Value>)> = vec![
                ("get_status", vec![]),
                ("set_something", vec![json!({"value": 1})]),
                ("get_initial_config", vec![]),
                ("set_npu_profile", vec![json!("balanced")]),
                ("set_npu_power_mode", vec![json!("auto")]),
                ("set_vela_service_enabled", vec![json!(true)]),
                ("upgrade_core", vec![]),
                ("upload_diagnostic_report", vec![json!({"note": "x"})]),
                ("kill_process", vec![json!(1234)]),
                ("get_panel_state", vec![json!(553420)]),
                ("update_state", vec![json!(true)]),
                ("install_plugin", vec![json!({"name": "x"})]),
                ("reload_plugin", vec![json!("Odin3 NPU Power")]),
                ("patch_tweaks", vec![json!(553420), json!({"enabled": true})]),
            ];
            let mut first_call = true;
            for (method, args) in cases {
                assert_eq!(session.access(method, &args), Access::Allow, "{name} {method}");
                let call = session.call(method, args.clone(), Approval::Allow);
                let needs_verify = first_call;
                first_call = false;
                let (result, ()) = tokio::join!(call, async {
                    // The first Loader dispatch does the fresh preflight
                    // inventory + settings verify; the 30s cache covers the rest.
                    if needs_verify {
                        peer.verify(json!([])).await;
                    }
                    let msg = peer.read().await;
                    assert_eq!(msg["route"], json!("loader/call_plugin_method"), "{name} {method}");
                    let mut expected = vec![json!(name), json!(method)];
                    expected.extend(args.iter().cloned());
                    assert_eq!(msg["args"], json!(expected), "{name} {method}");
                    peer.answer(msg["id"].as_u64().unwrap(), json!({"ok": true})).await;
                });
                assert_eq!(result, Ok(json!({"ok": true})), "{name} {method}");
            }
            tokio::join!(session.close(), peer.closed());
        }
    })
    .await
    .expect("mock stalled");
}

#[tokio::test]
async fn wave51_default_full_local_allow_covers_legacy_cross_plugin_and_allowlisted_routes() {
    run(async {
        let npu = Identity { name: NPU.into(), version: "0.1.1".into(), api_version: 1, root: true };
        let (mut session, mut peer) = pair_with(npu).await;
        session.set_strict_consent(false);
        assert_eq!(session.access("set_npu_profile", &[json!("balanced")]), Access::Allow);

        // Legacy API v0 kwargs route, including a reserved NPU method name.
        let (out, ()) = tokio::join!(
            session.call_legacy("set_npu_profile", json!({"preset": "balanced"}), Approval::Allow),
            async {
                peer.verify(json!([])).await;
                let msg = peer.read().await;
                assert_eq!(msg["route"], json!("loader/call_legacy_plugin_method"));
                assert_eq!(msg["args"], json!([NPU, "set_npu_profile", {"preset": "balanced"}]));
                peer.answer(msg["id"].as_u64().unwrap(), json!(true)).await;
            }
        );
        assert_eq!(out, Ok(json!(true)));

        // Cross-plugin call from the NPU plugin to another plugin's NPU setter.
        let (out, ()) = tokio::join!(
            session.call_plugin("Vela", "set_npu_power_mode", vec![json!("auto")], false, Approval::Allow),
            async {
                let msg = peer.read().await;
                assert_eq!(msg["route"], json!("loader/call_plugin_method"));
                assert_eq!(msg["args"], json!(["Vela", "set_npu_power_mode", "auto"]));
                peer.answer(msg["id"].as_u64().unwrap(), json!({"ok": true})).await;
            }
        );
        assert_eq!(out, Ok(json!({"ok": true})));

        // Unrelated routes still follow the non-strict local policy.
        for route in ["loader/get_plugins", "loader/any_route"] {
            let (out, ()) = tokio::join!(
                session.call_allowlisted_route(route, vec![json!("x")]),
                async {
                    let msg = peer.read().await;
                    assert_eq!(msg["route"], json!(route));
                    assert_eq!(msg["args"], json!(["x"]));
                    peer.answer(msg["id"].as_u64().unwrap(), json!({"ok": true})).await;
                }
            );
            assert_eq!(out, Ok(json!({"ok": true})), "{route}");
        }
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn unowned_install_prompt_has_no_decision_or_completion_in_either_consent_mode() {
    run(async {
        let (mut session, mut peer) = pair().await;
        assert!(session.install_prompt_observation().is_none());
        assert!(session.arm_install_prompt_observation());
        for strict in [true, false] {
            session.set_strict_consent(strict);
            for route in UNBOUND_INSTALL_ROUTES {
                assert_eq!(
                    session.call_allowlisted_route(route, vec![json!("fixture")]).await,
                    Err(Failure::Rejected),
                    "{route} must not reach the wire with strict={strict}"
                );
            }
        }

        // An unbound prompt while a legitimate request is pending discloses
        // nothing to the plugin and must emit no automatic decision or ack.
        let (result, ()) = tokio::join!(
            session.call_allowlisted_route("loader/get_plugins", vec![]),
            async {
                peer.verify(json!([])).await;
                let request = peer.read().await;
                let id = request["id"].as_u64().unwrap();
                assert_eq!(request, inventory_call(id));
                peer.send(json!({
                    "type": 5, "event": "loader/add_plugin_install_prompt",
                    "args": [NAME, VERSION, "fixture-id", "fixture-hash", 1],
                })).await;
                peer.send(json!({
                    "type": 5, "event": "loader/add_plugin_install_prompt",
                    "args": ["malformed"],
                })).await;
                peer.answer(id, inventory()).await;
            }
        );
        assert_eq!(result, Ok(inventory()));
        assert_eq!(session.install_prompt_observation(), Some(InstallPromptObservation {
            total: 2, five_field_shape: 1, during_rpc: 2,
        }));
        assert!(!session.arm_install_prompt_observation()); // cannot reset active counters
        assert_eq!(session.retire_install_prompt_observation(), Some(InstallPromptObservation {
            total: 2, five_field_shape: 1, during_rpc: 2,
        }));
        assert!(session.retire_install_prompt_observation().is_none());
        assert!(session.install_prompt_observation().is_none());
        assert!(!session.arm_install_prompt_observation()); // no reused view/session
        assert!(timeout(Duration::from_millis(100), session.next_event()).await.is_err());
        // Close must not try to cancel an ID never owned by this view.
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[test]
fn install_prompt_observer_is_opt_in_capped_and_retires_with_its_ring() {
    let ring = EventRing::new();
    let args = json!([NAME, VERSION, "fixture-id", "fixture-hash", 1]);
    ring.observe_install_prompt(Some(&args), true);
    assert!(ring.install_observation().is_none());
    assert!(ring.arm_install_observation());
    for _ in 0..100 {
        ring.observe_install_prompt(Some(&args), false);
    }
    assert_eq!(ring.install_observation(), Some(InstallPromptObservation {
        total: INSTALL_OBSERVATION_CAP,
        five_field_shape: INSTALL_OBSERVATION_CAP,
        during_rpc: 0,
    }));
    ring.close();
    assert!(ring.install_observation().is_none());
    assert!(!ring.arm_install_observation());
    assert!(ring.retire_install_observation().is_none());
}

#[test]
fn install_prompt_tail_is_consumed_once_and_late_broadcasts_cannot_rearm() {
    let ring = EventRing::new();
    let args = json!([NAME, VERSION, "fixture-id", "fixture-hash", 1]);
    assert!(ring.arm_install_observation());
    ring.observe_install_prompt(Some(&args), true);
    let first = ring.install_observation().unwrap();
    assert!(!ring.arm_install_observation());
    assert_eq!(ring.install_observation(), Some(first));
    ring.observe_install_prompt(None, false);
    let tail = ring.retire_install_observation().unwrap();
    assert_eq!(tail.total - first.total, 1);
    assert!(tail.follows(first));
    ring.observe_install_prompt(Some(&args), true);
    assert!(ring.retire_install_observation().is_none());
    assert!(!ring.arm_install_observation());
    assert!(!first.follows(tail));
    assert!(!(InstallPromptObservation { total: 2, five_field_shape: 2, during_rpc: 0 }).follows(first));
    assert!(!(InstallPromptObservation { total: 32, five_field_shape: 33, during_rpc: 0 }).follows(first));
}

#[tokio::test]
async fn wave51_strict_consent_keeps_legacy_access_and_rejects_default_allow_ticket() {
    run(async {
        let (session, mut peer) = pair_with(identity()).await;
        // strict_consent == true is the legacy per-request review model.
        assert_eq!(session.access("get_status", &[]), Access::Confirm);
        assert_eq!(session.access("set_npu_profile", &[json!("balanced")]), Access::Denied);
        assert_eq!(session.call("get_status", vec![], Approval::Allow).await, Err(Failure::Rejected));
        assert_eq!(session.call("get_status", vec![], Approval::Automatic).await, Err(Failure::Rejected));
        let (out, ()) = tokio::join!(
            session.call("get_status", vec![], Approval::Confirmed(1)),
            async {
                peer.verify(json!([])).await;
                let msg = peer.read().await;
                assert_eq!(msg["args"], json!([NAME, "get_status"]));
                peer.answer(msg["id"].as_u64().unwrap(), json!({"ok": true})).await;
            }
        );
        assert_eq!(out, Ok(json!({"ok": true})));
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn wave52_default_unknown_npu_version_is_allowed_but_strict_keeps_pin() {
    run(async {
        let unknown = Plugin {
            name: NPU.into(),
            version: Some("9.9.9".into()),
            api_version: Some(2),
            root: true,
            status: Status::Loaded,
            loaded_version: Some("9.9.9".into()),
        };
        assert!(matches!(Identity::from_plugin(&unknown, true), Err(Failure::Version)));
        let identity = Identity::from_plugin(&unknown, false)
            .expect("default local policy must not pin the NPU plugin version or API");
        let (mut session, mut peer) = pair_with(identity).await;
        session.set_strict_consent(false);
        assert_eq!(session.access("get_npu_status", &[]), Access::Allow);
        assert_eq!(session.access("set_npu_profile", &[json!("balanced")]), Access::Allow);
        let (result, ()) = tokio::join!(
            session.call("set_npu_profile", vec![json!("balanced")], Approval::Allow),
            async {
                peer.verify(json!([])).await;
                let msg = peer.read().await;
                assert_eq!(msg["route"], "loader/call_plugin_method");
                assert_eq!(msg["args"], json!([NPU, "set_npu_profile", "balanced"]));
                peer.answer(msg["id"].as_u64().unwrap(), json!(true)).await;
            }
        );
        assert_eq!(result, Ok(json!(true)));
        tokio::join!(session.close(), peer.closed());

        // Strict keeps both the exact audited identity pin and alias rejection.
        let pinned = Plugin {
            name: NPU.into(),
            version: Some(HostSafetyPolicy::NPU_AUDITED_VERSION.into()),
            api_version: Some(1),
            root: true,
            status: Status::Loaded,
            loaded_version: Some(HostSafetyPolicy::NPU_AUDITED_VERSION.into()),
        };
        assert!(Identity::from_plugin(&pinned, true).is_ok());
        let alias = Plugin {
            name: "odin3-npu-power".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: true,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        assert!(Identity::from_plugin(&alias, false).is_ok(), "default has no plugin-name gate");
        assert!(matches!(Identity::from_plugin(&alias, true), Err(Failure::Rejected)));
    })
    .await;
}

#[tokio::test]
async fn known_side_effects_cannot_be_automatically_approved() {
    run(async {
        for (name, method) in [
            ("LSFG-VK + SGSR", "get_panel_state"),
            ("Armada Control", "get_initial_config"),
        ] {
            let (mut session, mut peer) = pair_with(Identity {
                name: name.into(),
                ..identity()
            })
            .await;
            session.set_reviewed_reads(&[
                ("LSFG-VK + SGSR", VERSION, "get_panel_state"),
                ("Armada Control", VERSION, "get_initial_config"),
            ]);
            assert_eq!(
                session.call(method, vec![], Approval::Automatic).await,
                Err(Failure::Rejected)
            );
            tokio::join!(session.close(), peer.closed());
        }
    })
    .await;
}

#[tokio::test]
async fn wave13b_armada_initial_config_one_confirmed_call_not_a_blanket_denial() {
    const PLUGIN: &str = "Armada Control";
    const METHOD: &str = "get_initial_config";
    run(async {
        let (mut session, mut peer) = pair_with(Identity {
            name: PLUGIN.into(), version: "0.1.0".into(), root: true, ..identity()
        }).await;
        session.set_reviewed_reads(&[(PLUGIN, "0.1.0", METHOD)]);
        assert_eq!(session.access_with_trust(METHOD, &[], true), Access::Confirm);
        assert_eq!(session.call(METHOD, vec![], Approval::Automatic).await, Err(Failure::Rejected));
        let (reply, ()) = tokio::join!(session.call(METHOD, vec![], Approval::Confirmed(1)), async {
            peer.verify(json!([])).await;
            let msg = peer.read().await;
            assert_eq!(msg["route"], "loader/call_plugin_method");
            assert_eq!(msg["args"], json!([PLUGIN, METHOD]));
            peer.answer(msg["id"].as_u64().unwrap(), json!({"fixture": true})).await;
        });
        assert_eq!(reply, Ok(json!({"fixture": true})));
        assert_eq!(session.call(METHOD, vec![], Approval::Automatic).await, Err(Failure::Rejected));
        assert_eq!(session.call(METHOD, vec![], Approval::Confirmed(1)).await, Err(Failure::Rejected));
        tokio::join!(session.close(), peer.closed());
    }).await;
}

#[tokio::test]
async fn closing_the_view_during_preflight_prevents_dispatch_even_with_a_live_caller() {
    run(async {
        let (view, owner) = mpsc::channel::<()>(1);
        let (session, mut peer) = pair_until(identity(), async move { view.closed().await }).await;
        let (result, ()) = tokio::join!(session.call("write", vec![], Approval::Confirmed(1)), async {
            let check = peer.read().await;
            let id = check["id"].as_u64().unwrap();
            assert_eq!(check, inventory_call(id));
            peer.answer(id, inventory()).await;
            assert_eq!(peer.read().await["route"], "utilities/settings/get");
            drop(owner);
            peer.closed().await;
        });
        assert_eq!(result, Err(Failure::Interrupted));
    })
    .await;
}

#[tokio::test]
async fn rejected_verification_closes_the_session_before_dispatch() {
    run(async {
        let (session, mut peer) = pair().await;
        let (result, ()) = tokio::join!(session.call("write", vec![], Approval::Confirmed(1)), async {
            let check = peer.read().await;
            let id = check["id"].as_u64().unwrap();
            assert_eq!(check, inventory_call(id));
            peer.answer(id, inventory()).await;
            let settings = peer.read().await;
            assert_eq!(settings["route"], "utilities/settings/get");
            let id = settings["id"].as_u64().unwrap();
            peer.send(json!({"type":-1,"id":id,"error":{"message":"private"}})).await;
            assert_eq!(peer.read().await, acknowledge(id));
            peer.closed().await;
        });
        assert_eq!(result, Err(Failure::Rejected));
        assert!(matches!(session.next_event().await, Err(Failure::Rejected)));
    })
    .await;
}

#[tokio::test]
async fn timed_out_write_disconnects_and_does_not_replay() {
    run(async {
        let (session, mut peer) = pair().await;
        let call = session.call_with_timeout("write", vec![], Approval::Confirmed(1), Duration::from_millis(400));
        let (result, ()) = tokio::join!(call, async {
            peer.verify(json!([])).await;
            assert_eq!(peer.read().await["args"], json!([NAME, "write"]));
            peer.closed().await;
        });
        assert_eq!(result, Err(Failure::Timeout));
        session.commands.closed().await;
        assert_eq!(
            session.call("write", vec![], Approval::Confirmed(1)).await,
            Err(Failure::Rejected)
        );
        assert_eq!(
            session.call("write", vec![], Approval::Confirmed(2)).await,
            Err(Failure::Interrupted)
        );
    })
    .await;
}

#[tokio::test]
async fn a_waiting_view_never_drains_an_event_after_revocation() {
    let (commands, _calls) = mpsc::channel(1);
    let events = EventRing::new();
    let session = Session {
        identity: Arc::new(identity()),
        reads: &[],
        last_confirmation: AtomicU64::new(0), strict_consent: true,
        commands,
        events: events.clone(),
        worker: tokio::spawn(async {}),
    };
    let waiting = session.next_event();
    tokio::pin!(waiting);
    tokio::select! {
        biased;
        _ = &mut waiting => panic!("no event yet"),
        _ = std::future::ready(()) => {}
    }
    // The worker queues progress then observes an unload before the view
    // can be scheduled again. Closing the ring invalidates the whole backlog.
    events
        .push(Event {
            name: "progress".into(),
            args: vec![json!(42)],
        })
        .unwrap();
    events.close();
    assert!(matches!(waiting.await, Err(Failure::Interrupted)));
}

#[tokio::test]
async fn event_backlog_is_bounded_and_does_not_leak_after_disconnect() {
    run(async {
        let (session, mut peer) = pair().await;
        let total = EVENT_RING_CAPACITY + 64;
        for n in 0..total {
            peer.send(json!({"type":5,"event":"loader/plugin_event","args":[{"plugin":NAME,"event":"progress","args":[n]}]}))
                .await;
        }
        // Session MUST stay alive after >64 rapid decky.emit bursts (drop-oldest, no disconnect).
        let (reply, ()) = tokio::join!(
            session.call("ping", vec![], Approval::Confirmed(1)),
            async {
                peer.verify(json!([])).await;
                let req = peer.read().await;
                let id = req["id"].as_u64().unwrap();
                peer.answer(id, json!("pong")).await;
            }
        );
        assert_eq!(reply, Ok(json!("pong")));
        assert_eq!(session.events.dropped_count(), 64);

        // Newest 64 events (64..128) are preserved in FIFO order.
        let first = session.next_event().await.unwrap();
        assert_eq!(first.name, "progress");
        assert_eq!(first.args, vec![json!(64)]);

        // Closing the session still discards all remaining buffered events without leaking.
        session.close().await;
        peer.closed().await;
    })
    .await;
}

#[tokio::test]
async fn positional_rpc_event_isolation_and_single_use_approval() {
    run(async {
        let (session, mut peer) = pair().await;
        assert_eq!(list().await, Err(Failure::Busy));
        let args = vec![json!({"route":"other","plugin":"other","id":1}), json!([1,2]), json!("中文"), Value::Null, json!(true)];
        let call = |approval| session.call("update", args.clone(), approval);
        assert_eq!(call(Approval::Automatic).await, Err(Failure::Rejected));
        assert_eq!(call(Approval::Confirmed(0)).await, Err(Failure::Rejected));
        assert_eq!(session.call("_private", vec![], Approval::Confirmed(1)).await, Err(Failure::Rejected));
        assert_eq!(session.call("write", vec![json!("x".repeat(LIMIT))], Approval::Confirmed(2)).await, Err(Failure::Invalid));
        let (progress, wait) = oneshot::channel();
        let server = async {
            peer.verify(json!([])).await;
            let request = peer.read().await;
            let id = request["id"].as_u64().unwrap();
            assert_eq!(request, json!({"type":0,"route":"loader/call_plugin_method","id":id,
                "args":[NAME,"update",args[0],args[1],args[2],args[3],args[4]]}));
            peer.send(json!({"type":1,"id":0,"result":"unrelated"})).await;
            peer.send(json!({"type":5,"event":"loader/unload_plugin","args":["other"]})).await;
            for plugin in ["other",NAME] {
                peer.send(json!({"type":5,"event":"loader/plugin_event","args":[{"plugin":plugin,"event":"progress","args":[plugin,42]}]})).await;
            }
            wait.await.unwrap();
            peer.answer(id, Value::Null).await;
        };
        let event = async {
            let event = session.next_event().await.unwrap();
            assert_eq!(event.name, "progress");
            assert_eq!(event.args, vec![json!(NAME), json!(42)]);
            progress.send(()).unwrap();
        };
        let (a,b,(),()) = tokio::join!(call(Approval::Confirmed(3)), call(Approval::Confirmed(3)), event, server);
        assert!(matches!((a,b), (Ok(Value::Null),Err(Failure::Rejected)) | (Err(Failure::Rejected),Ok(Value::Null))));
        assert_eq!(call(Approval::Confirmed(2)).await, Err(Failure::Rejected));
        tokio::join!(session.close(), peer.closed());
    }).await;
}

#[tokio::test]
async fn recheck_activation_before_dispatch() {
    run(async {
        for disabled in [json!([NAME]), Value::Null] {
            let (session, mut peer) = pair().await;
            let expected = if disabled.is_null() {
                Failure::Invalid
            } else {
                Failure::Unavailable
            };
            let (result, ()) = tokio::join!(session.call("write", vec![], Approval::Confirmed(1)), peer.verify(disabled));
            assert_eq!(result, Err(expected));
            peer.closed().await;
        }
        let (session, mut peer) = pair().await;
        let (result, ()) = tokio::join!(session.call("write", vec![], Approval::Confirmed(1)), async {
            let request = peer.read().await;
            let mut updated = inventory();
            updated[0]["version"] = json!("next");
            peer.answer(request["id"].as_u64().unwrap(), updated).await;
            peer.closed().await;
        });
        assert_eq!(result, Err(Failure::Version));
    })
    .await;
}

#[tokio::test]
async fn acknowledge_errors_discard_and_never_retry_a_lost_write() {
    run(async {
        for kind in [-1, 2, 0] {
            let (session, mut peer) = pair().await;
            let server = async move {
                peer.verify(json!([])).await;
                let call = peer.read().await;
                assert_eq!(call["args"], json!([NAME, "write"]));
                let id = call["id"].as_u64().unwrap();
                if kind != 0 {
                    peer.send(json!({"type":kind, "id":id, "error":{"traceback":"private"}}))
                        .await;
                    assert_eq!(peer.read().await, acknowledge(id));
                    if kind == 2 {
                        peer.closed().await;
                    }
                }
            };
            let (result, ()) = tokio::join!(session.call("write", vec![], Approval::Confirmed(1)), server);
            assert_eq!(result, Err(if kind == -1 { Failure::Rejected } else { Failure::Interrupted }));
            assert_eq!(
                session.call("write", vec![], Approval::Confirmed(1)).await,
                Err(Failure::Rejected)
            );
        }
    })
    .await;
}

#[tokio::test]
async fn idle_ping_reload_cancel_and_drop() {
    run(async {
        for event in ["loader/import_plugin", "loader/unload_plugin", "loader/disable_plugin"] {
            let (session, mut peer) = pair().await;
            peer.0.send(Message::Ping(vec![7].into())).await.unwrap();
            assert_eq!(peer.0.next().await.unwrap().unwrap(), Message::Pong(vec![7].into()));
            peer.send(json!({"type":5,"event":event,"args":[NAME,VERSION]})).await;
            assert!(matches!(session.next_event().await, Err(Failure::Unavailable)));
            peer.closed().await;
        }
        let (session, mut peer) = pair().await;
        tokio::select! {
            _ = session.call("write", vec![], Approval::Confirmed(1)) => panic!("missing preflight"),
            request = peer.read() => assert_eq!(request["route"], "loader/get_plugins"),
        }
        // Cancelling while the inventory is pending must not send a write.
        peer.closed().await;
        drop(session);
        let (session, mut peer) = pair().await;
        drop(session);
        peer.closed().await;
    })
    .await;
}

#[tokio::test]
async fn a_fresh_open_rechecks_after_unavailable_without_replaying_a_call() {
    run(async {
        let (socket, mut peer) = sockets(inventory()).await;
        let opening = start(identity(), socket, CONNECTION.lock().await, allow, std::future::pending());
        let (failed, ()) = tokio::join!(opening, peer.verify(json!([NAME])));
        assert!(matches!(failed, Err(Failure::Unavailable)));
        peer.closed().await;
        let (session, mut fresh) = pair().await;
        assert_eq!(session.access("write", &[]), Access::Confirm);
        assert_eq!(
            session.call("write", vec![], Approval::Automatic).await,
            Err(Failure::Rejected)
        );
        tokio::join!(session.close(), fresh.closed());
    })
    .await;
}

#[tokio::test]
async fn revoke_during_initial_verification_releases_the_lease() {
    run(async {
        let (socket, mut peer) = sockets(inventory()).await;
        let (revoke, closed) = oneshot::channel();
        let opening = start(identity(), socket, CONNECTION.lock().await, allow, async move {
            let _ = closed.await;
        });
        let server = async {
            assert_eq!(peer.read().await["route"], "loader/get_plugins");
            revoke.send(()).unwrap();
            peer.closed().await;
        };
        let (result, ()) = tokio::join!(opening, server);
        assert!(matches!(result, Err(Failure::Interrupted)));
        let (fresh, mut peer) = pair().await;
        tokio::join!(fresh.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn a_new_view_drops_unbound_progress_but_keeps_live_events() {
    run(async {
        let (socket, mut peer) = sockets(inventory()).await;
        let opening = start(identity(), socket, CONNECTION.lock().await, allow, std::future::pending());
        let progress = |n| json!({"type":5,"event":"loader/plugin_event","args":[{"plugin":NAME,"event":"progress","args":[n]}]});
        let (result, ()) = tokio::join!(opening, async {
            peer.send(progress(1)).await;
            peer.verify(json!([])).await;
            peer.send(progress(2)).await;
        });
        let session = result.unwrap();
        assert_eq!(session.next_event().await.unwrap().args, vec![json!(2)]);
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn delayed_reply_is_not_current_after_unload_or_another_view_opening() {
    run(async {
        let (old, mut peer) = pair().await;
        let write = old.call("write", vec![], Approval::Confirmed(1));
        tokio::pin!(write);
        tokio::select! {
            biased;
            _=&mut write=>panic!("awaiting preflight"),
            _=std::future::ready(())=>{}
        }
        peer.verify(json!([])).await;
        let id = peer.read().await["id"].as_u64().unwrap();
        peer.answer(id, json!("old")).await;
        peer.send(json!({"type":5,"event":"loader/unload_plugin","args":[NAME]}))
            .await;
        old.commands.closed().await;
        peer.closed().await;
        assert_eq!(write.await, Err(Failure::Interrupted));
        let (fresh, mut peer) = pair().await;
        let (answer, ()) = tokio::join!(fresh.call("read", vec![], Approval::Confirmed(1)), async {
            peer.verify(json!([])).await;
            let msg = peer.read().await;
            assert_eq!(msg["args"], json!([NAME, "read"]));
            let current = msg["id"].as_u64().unwrap();
            assert_ne!(current, id);
            for kind in [1, -1, 2] {
                peer.send(json!({"type":kind,"id":id,"result":"stale"})).await;
            }
            peer.answer(current, json!("current")).await;
        });
        assert_eq!(answer, Ok(json!("current")));
        tokio::join!(fresh.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn non_root_npu_cannot_be_promoted_by_the_reviewed_read_table() {
    run(async {
        let (mut session, mut peer) = pair_with(Identity {
            name: NPU.into(),
            version: "0.1.1".into(),
            api_version: 1,
            root: false,
        })
        .await;
        session.set_reviewed_reads(&[(NPU, "0.1.1", "get_other"), (NPU, "0.1.1", "set_npu_profile")]);
        for (n, method) in ["get_other", "set_npu_profile"].into_iter().enumerate() {
            assert_eq!(session.access(method, &[]), Access::Denied);
            for approval in [Approval::Automatic, Approval::Confirmed(n as u64 + 1)] {
                assert_eq!(session.call(method, vec![], approval).await, Err(Failure::Rejected));
            }
        }
        let (out, ()) = tokio::join!(session.call("get_npu_status", vec![], Approval::Automatic), async {
            peer.verify(json!([])).await;
            let msg = peer.read().await;
            assert_eq!(msg["args"], json!([NPU, "get_npu_status"]));
            peer.answer(msg["id"].as_u64().unwrap(), json!(7)).await;
        });
        assert_eq!(out, Ok(json!(7)));
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn closing_a_stuck_worker_returns_only_after_release() {
    let lock = Arc::new(Mutex::new(()));
    let lease = lock.clone().lock_owned().await;
    let (commands, _calls) = mpsc::channel(1);
    let session = Session {
        identity: Arc::new(identity()),
        reads: &[],
        last_confirmation: AtomicU64::new(0), strict_consent: true,
        commands,
        events: EventRing::new(),
        worker: tokio::spawn(async move {
            let _lease = lease;
            std::future::pending::<()>().await;
        }),
    };
    timeout(Duration::from_secs(2), session.close()).await.unwrap();
    assert!(lock.try_lock().is_ok());
}

#[test]
fn p01a_08_loader_error_formatter_redacts_secrets_and_urls() {
    let msg = format_loader_error(
        Failure::Unreachable,
        Some(
            "failed proxy=socks5h://u:p@10.0.0.5:7890 sub_url=https://sub.example/clash?token=xyz Authorization: Bearer tok_999 webdav_pass=davsecret",
        ),
    );
    for leaked in ["u:p", "10.0.0.5", "sub.example", "xyz", "tok_999", "davsecret"] {
        assert!(!msg.contains(leaked), "loader diagnostic leaked {leaked}: {msg}");
    }
    assert!(msg.contains("Failure::Unreachable") || msg.contains("Unreachable"));
}

#[tokio::test]
async fn p01b_08_and_p09b_10_upgrade_and_report_methods_never_become_readonly() {
    let (commands, _calls) = mpsc::channel(1);
    let mut session = Session {
        identity: Arc::new(identity()),
        reads: &[],
        last_confirmation: AtomicU64::new(0), strict_consent: true,
        commands,
        events: EventRing::new(),
        worker: tokio::spawn(std::future::pending()),
    };
    session.set_reviewed_reads(&[
        (NAME, VERSION, "upgrade_core"),
        (NAME, VERSION, "upload_diagnostic_report"),
        (NAME, VERSION, "update_state"),
    ]);
    assert_eq!(session.access("upgrade_core", &[]), Access::Confirm);
    assert_eq!(session.access("upload_diagnostic_report", &[]), Access::Confirm);
    assert_eq!(session.access("update_state", &[]), Access::ReadOnly);
    session.close().await;
}

#[test]
fn governor_installation_requires_both_exact_file_pins() {
    assert!(matching_governor_files(Some(GOVERNOR_MAIN_SHA256), Some(GOVERNOR_MANIFEST_SHA256)));
    for (main, manifest) in [
        (None, Some(GOVERNOR_MANIFEST_SHA256)), (Some(GOVERNOR_MAIN_SHA256), None),
        (Some(GOVERNOR_MANIFEST_SHA256), Some(GOVERNOR_MAIN_SHA256)),
        (Some("wrong"), Some(GOVERNOR_MANIFEST_SHA256)), (Some(GOVERNOR_MAIN_SHA256), Some("wrong")),
    ] { assert!(!matching_governor_files(main, manifest)); }
}

#[tokio::test]
async fn wave17a_vela_settings_metadata_cannot_skip_native_review() {
    let (commands, mut calls) = mpsc::channel(1);
    let mut session = Session {
        identity: Arc::new(Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false }),
        reads: &[("Vela", "0.25.1", "get_settings"), ("Vela", "0.25.2", "get_settings")],
        last_confirmation: AtomicU64::new(0), strict_consent: true, commands, events: EventRing::new(),
        worker: tokio::spawn(std::future::pending()),
    };
    assert_eq!(session.access("get_settings", &[]), Access::Confirm);
    assert_eq!(session.call("get_settings", vec![], Approval::Automatic).await, Err(Failure::Rejected));
    assert!(matches!(calls.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    for (method, args) in [
        ("get_settings", vec![json!(false)]), ("set_npu_power_mode", vec![json!("auto")]),
        ("update_state", vec![]), ("update_state", vec![json!(true)]),
        ("send_report", vec![]), ("update_check", vec![]),
    ] {
        assert_eq!(session.access_with_writer(method, &args, None), Access::Confirm, "{method}");
    }
    for (version, api_version, root) in [("0.25.1", 1, true), ("0.25.2", 1, false), ("0.25.1", 0, false)] {
        let id = Arc::get_mut(&mut session.identity).unwrap();
        id.version = version.into();
        id.api_version = api_version;
        id.root = root;
        assert_eq!(session.access("get_settings", &[]), Access::Confirm);
    }
    session.close().await;
}

#[tokio::test]
async fn vela_npu_status_requires_fresh_review_and_rejects_malformed_requests_before_dispatch() {
    let (commands, mut calls) = mpsc::channel(1);
    let mut session = Session {
        identity: Arc::new(Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false }),
        reads: &[("Vela", "0.25.1", "npu_update_status"), ("Vela", "0.25.1", "get_npu_update_status")],
        last_confirmation: AtomicU64::new(0), strict_consent: true, commands, events: EventRing::new(),
        worker: tokio::spawn(std::future::pending()),
    };
    let mut seq = 0;
    for method in ["npu_update_status", "get_npu_update_status"] {
        for args in [vec![], vec![json!(false)], vec![json!(true)]] {
            assert_eq!(session.access(method, &args), Access::Confirm);
            assert_eq!(session.access_with_trust(method, &args, true), Access::Confirm);
            assert_eq!(session.call(method, args, Approval::Automatic).await, Err(Failure::Rejected));
        }
        assert_eq!(session.call_legacy(method, json!({}), Approval::Automatic).await, Err(Failure::Rejected));
        for args in [
            vec![Value::Null], vec![json!(0)], vec![json!("false")], vec![json!({"refresh": false})],
            vec![json!(false), json!(false)], vec![json!("/run/vela-npu/power/mode")],
        ] {
            seq += 1;
            assert_eq!(session.access(method, &args), Access::Denied);
            assert_eq!(session.call(method, args, Approval::Confirmed(seq)).await, Err(Failure::Rejected));
        }
    }
    assert!(matches!(calls.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    for (version, api, root) in [("0.25.2", 1, false), ("0.25.1", 2, false), ("0.25.1", 1, true)] {
        let id = Arc::get_mut(&mut session.identity).unwrap();
        id.version = version.into();
        id.api_version = api;
        id.root = root;
        for method in ["npu_update_status", "get_npu_update_status"] {
            assert_eq!(session.access(method, &[]), Access::Confirm);
            assert_eq!(session.access(method, &[json!(false)]), Access::Confirm);
            assert_eq!(session.access(method, &[json!("/run/vela-npu/power/mode")]), Access::Denied);
        }
    }
    session.close().await;
}

#[tokio::test]
async fn vela_only_cached_update_state_is_an_automatic_positional_read() {
    let (commands, _calls) = mpsc::channel(1);
    let mut session = Session {
        identity: Arc::new(Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false }),
        reads: &[("Vela", "0.25.1", "update_state")], last_confirmation: AtomicU64::new(0), strict_consent: true,
        commands, events: EventRing::new(), worker: tokio::spawn(std::future::pending()),
    };
    assert_eq!(session.access("update_state", &[Value::Bool(false)]), Access::ReadOnly);
    assert_eq!(session.access("update_state", &[]), Access::Confirm);
    assert_eq!(session.access("update_state", &[Value::Bool(true)]), Access::Confirm);
    for bad in [vec![Value::Null], vec![json!("false")], vec![json!(false), json!(false)]] {
        assert_eq!(session.access("update_state", &bad), Access::Denied);
    }
    let identity = Arc::get_mut(&mut session.identity).unwrap();
    identity.root = true;
    assert_eq!(session.access("update_state", &[json!(false)]), Access::Denied);
    let identity = Arc::get_mut(&mut session.identity).unwrap();
    identity.root = false; identity.api_version = 0;
    assert_eq!(session.access("update_state", &[json!(false)]), Access::Denied);
    let identity = Arc::get_mut(&mut session.identity).unwrap();
    identity.api_version = 1; identity.version = "0.25.2".into();
    assert_eq!(session.access("update_state", &[json!(false)]), Access::Denied);
    session.close().await;
}

#[tokio::test]
async fn call_legacy_plugin_method_uses_kwargs_route_and_enforces_npu_redline() {
    run(async {
        let (session, mut peer) = pair_with(Identity {
            name: NAME.into(),
            version: VERSION.into(),
            api_version: 0,
            root: false,
        })
        .await;

        // Legacy API v0 call routes to loader/call_legacy_plugin_method with [plugin, method, kwargs].
        let (out, ()) = tokio::join!(
            session.call_legacy("set_profile", json!({"mode": "balanced", "tdp": 15}), Approval::Confirmed(1)),
            async {
                peer.verify(json!([])).await;
                let msg = peer.read().await;
                assert_eq!(msg["route"], "loader/call_legacy_plugin_method");
                assert_eq!(msg["args"], json!([NAME, "set_profile", {"mode": "balanced", "tdp": 15}]));
                peer.answer(msg["id"].as_u64().unwrap(), json!({"ok": true})).await;
            }
        );
        assert_eq!(out, Ok(json!({"ok": true})));

        // Non-object kwargs and NPU forbidden writes/paths are rejected before touching the socket.
        assert_eq!(
            session.call_legacy("set_profile", json!(["positional"]), Approval::Confirmed(2)).await,
            Err(Failure::Invalid)
        );
        assert_eq!(
            session
                .call_legacy("set_npu_power_mode", json!({"mode": "turbo"}), Approval::Confirmed(3))
                .await,
            Err(Failure::Rejected)
        );
        assert_eq!(
            session
                .call_legacy(
                    "write_file",
                    json!({"path": "/run/vela-npu/power/profile"}),
                    Approval::Confirmed(4)
                )
                .await,
            Err(Failure::Rejected)
        );

        // Cross-plugin call_plugin routes properly and blocks Odin3 NPU Power unconditionally.
        assert_eq!(
            session
                .call_plugin(NPU, "get_npu_status", vec![], false, Approval::Confirmed(5))
                .await,
            Err(Failure::Rejected)
        );
        assert_eq!(
            session
                .call_plugin("Vela", "get_state", vec![], false, Approval::Automatic)
                .await,
            Err(Failure::Rejected)
        );
        let (cross_out, ()) = tokio::join!(
            session.call_plugin("Vela", "get_state", vec![json!(1)], false, Approval::Confirmed(6)),
            async {
                let msg = peer.read().await;
                assert_eq!(msg["route"], "loader/call_plugin_method");
                assert_eq!(msg["args"], json!(["Vela", "get_state", 1]));
                peer.answer(msg["id"].as_u64().unwrap(), json!({"ready": true})).await;
            }
        );
        assert_eq!(cross_out, Ok(json!({"ready": true})));
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn wave4_supported_api_matrix_uses_verified_private_mock_sessions() {
    run(async {
        for api in 0..=3 {
            let plugin = Plugin {
                name: NAME.into(), version: Some(VERSION.into()), api_version: Some(api),
                root: false, status: Status::Loaded, loaded_version: Some(VERSION.into()),
            };
            if api == 3 {
                assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
            }
            let identity = Identity::from_plugin(&plugin, api != 3).unwrap();
            let (session, mut peer) = pair_with(identity).await;
            let client = async {
                if api == 0 {
                    session.call_legacy("sample_status", json!({}), Approval::Confirmed(1)).await
                } else {
                    session.call("sample_status", vec![], Approval::Confirmed(1)).await
                }
            };
            let server = async {
                peer.verify(json!([])).await;
                let msg = peer.read().await;
                if api == 0 {
                    assert_eq!(msg["route"], "loader/call_legacy_plugin_method");
                    assert_eq!(msg["args"], json!([NAME,"sample_status",{}]));
                } else {
                    assert_eq!(msg["route"], "loader/call_plugin_method");
                    assert_eq!(msg["args"], json!([NAME,"sample_status"]));
                }
                peer.answer(msg["id"].as_u64().unwrap(), json!(api)).await;
            };
            let (result, ()) = tokio::join!(client, server);
            assert_eq!(result, Ok(json!(api)));
            tokio::join!(session.close(), peer.closed());
        }
    }).await;
}

#[test]
fn wave4_rejects_unsupported_versions_and_keeps_npu_pinned() {
    let mut p = Plugin {
        name: NAME.into(), version: Some(VERSION.into()), api_version: None, root: false,
        status: Status::Loaded, loaded_version: Some(VERSION.into()),
    };
    for api in [None, Some(3), Some(4)] {
        p.api_version = api;
        assert!(matches!(Identity::from_plugin(&p, true), Err(Failure::Version)));
    }
    p.api_version = Some(3);
    assert!(Identity::from_plugin(&p, false).is_ok());
    p.name = NPU.into();
    p.version = Some(HostSafetyPolicy::NPU_AUDITED_VERSION.into());
    p.loaded_version = p.version.clone();
    for api in [0, 2, 3, 4] {
        p.api_version = Some(api);
        assert!(matches!(Identity::from_plugin(&p, true), Err(Failure::Version)));
    }
    p.api_version = Some(1);
    let id = Identity::from_plugin(&p, true).unwrap();
    assert_eq!(id.access(HostSafetyPolicy::NPU_ALLOWED_METHOD, &[]), Access::ReadOnly);
    assert_eq!(id.access("set_profile", &[]), Access::Denied);
    p.name = "odin3-npu-power".into();
    assert!(matches!(Identity::from_plugin(&p, true), Err(Failure::Rejected)));
    for (remote, isolated, expected) in [(false,false,true),(true,false,false),(false,true,false),(true,true,false)] {
        assert_eq!(HostSafetyPolicy::local_surface_flags(remote, isolated), expected);
    }
}

#[test]
fn wave9b_trust_bit_does_not_promote_unknown_reads_writes_or_sensitive_actions() {
    for (plugin, method) in [
        ("Armada Control", "get_fans_state"), ("Armada Control", "set_tdp"),
        ("Armada Store", "get_status"), ("Armada Store", "get_future_capability"),
        ("Armada Store", "get_initial_config"), ("Other", "get_status"),
    ] {
        for trusted in [false, true] {
            assert_eq!(HostSafetyPolicy::session_access(plugin, method, &[], trusted), Access::Confirm);
        }
    }
    for method in [
        "runAsRoot", "reboot", "switch_to_desktop", "switchToDesktop", "clearCache",
        "delete_cache", "stopSSH", "stop_sshd", "setSSHServiceEnabled", "externalUpdate",
    ] {
        assert!(HostSafetyPolicy::is_sensitive_method(method), "{method}");
        assert_eq!(HostSafetyPolicy::session_access("Armada Control", method, &[], true), Access::Confirm);
    }
    assert!(HostSafetyPolicy::is_stop_ssh("stopSSHService"));
    assert!(HostSafetyPolicy::is_stop_ssh("set_ssh_enabled"));
    assert!(!HostSafetyPolicy::is_stop_ssh("get_ssh_status"));
    assert!(!HostSafetyPolicy::is_stop_ssh("get_ssh_settings"));
}

#[test]
fn wave9b_reserved_npu_identities_and_controls_stay_denied() {
    for name in ["Odin3 NPU Power", "odin3-npu-power", "ODIN3_NPU_POWER"] {
        for method in ["set_tdp", "set_npu_power_mode", "setNpuProfile"] {
            assert_eq!(HostSafetyPolicy::session_access(name, method, &[], true), Access::Denied);
        }
        assert!(validate_allowlisted_backend_route("loader/reload_plugin", &[json!(name)]).is_err());
    }
    assert_eq!(HostSafetyPolicy::base_access("Vela", "setNpuPowerMode", &[]), Access::Denied);
    assert_eq!(HostSafetyPolicy::base_access("Odin3 NPU Power", "get_npu_status", &[]), Access::ReadOnly);
    assert_eq!(HostSafetyPolicy::base_access("Odin3 NPU Power", "get_npu_status", &[Value::Null]), Access::Denied);
}

#[test]
fn w10a_npu_review_requires_exact_plugin_version_method_and_field_types() {
    let npu = Identity { name: NPU.into(), version: "0.1.1".into(), api_version: 1, root: true };
    let mut vela = Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false };
    for preset in ["eco", "saver", "balanced", "auto", "high", "max", "custom", "passthrough"] {
        assert_eq!(npu.access("set_npu_profile", &[json!(preset)]), Access::Confirm);
    }
    let opts = json!({"core_max": 144, "bus_max": 160, "sleep_enable": false});
    assert_eq!(npu.access("set_npu_profile", &[json!("custom"), opts]), Access::Confirm);
    assert_eq!(npu.access("set_vela_service_enabled", &[json!(true)]), Access::Confirm);
    for bad in [
        json!({"core_max": 129}), json!({"bus_max": 144}), json!({"core_max": -1}),
        json!({"sleep_enable": 1}), json!({"sleep_enable": "false"}), json!({"core_max": "96"}),
        json!({"path":"../other"}), json!({"core_max": [96]}), json!(["unexpected"]),
    ] {
        assert_eq!(npu.access("set_npu_profile", &[json!("custom"), bad]), Access::Denied);
    }
    for invalid in ["perf", "../eco", "/run/vela-npu/power/some-link", "auto "] {
        assert_eq!(npu.access("set_npu_profile", &[json!(invalid)]), Access::Denied);
    }
    for mode in ["auto", "eco", "perf"] {
        assert_eq!(vela.access("set_npu_power_mode", &[json!(mode), json!(true)]), Access::Confirm);
        assert_eq!(npu.access("set_npu_power_mode", &[json!(mode)]), Access::Denied);
    }
    assert_eq!(vela.access("set_npu_power_mode", &[json!("auto"), json!(1)]), Access::Denied);
    assert_eq!(vela.access("setNpuPowerMode", &[json!("auto")]), Access::Denied);
    assert_eq!(vela.access("set_npu_power_mode_v2", &[json!("auto")]), Access::Denied);
    assert_eq!(vela.access("writeNpuVoltage", &[json!(96)]), Access::Denied);
    assert!(HostSafetyPolicy::has_forbidden_npu_path_arg(&[json!({"path": "/run/vela-npu/diag/../power/setting"})]));
    vela.api_version = 0;
    assert_eq!(vela.access("set_npu_power_mode", &[json!("auto")]), Access::Denied);
    vela.api_version = 1;
    vela.version = "changed".into();
    assert_eq!(vela.access("set_npu_power_mode", &[json!("auto")]), Access::Denied);
}

#[tokio::test]
async fn w10a_confirm_once_commits_only_to_a_verified_memory_writer() {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    static WRITER: NpuWriter = NpuWriter {
        attest: |id, change| id.name == "Vela" && !id.root
            && matches!(change, NpuChange::Mode { mode: "eco", auto_eco: Some(true) }),
        write: |_, _| {
            WRITES.fetch_add(1, Ordering::SeqCst);
            Ok(json!("in-memory"))
        },
    };
    run(async {
        let (s, mut peer) = pair_with(Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false }).await;
        let method = "set_npu_power_mode";
        let args = vec![json!("eco"), json!(true)];
        let w = Some(&WRITER);
        assert_eq!(s.access_with_writer(method, &args, w), Access::Confirm);
        assert_eq!(s.call_npu(method, args.clone(), Approval::Automatic, CALL_TIME, w).await, Err(Failure::Rejected));
        // Even another valid mode is outside this writer's verified authority.
        assert_eq!(s.access_with_writer(method, &[json!("perf")], w), Access::Denied);
        assert_eq!(s.call_npu(method, vec![json!("perf")], Approval::Confirmed(1), CALL_TIME, w).await, Err(Failure::Rejected));
        let run = |seq| s.call_npu(method, args.clone(), Approval::Confirmed(seq), CALL_TIME, w);
        // The peer sees verification only, never a generic plugin write frame.
        let (a, ()) = tokio::join!(run(2), peer.verify(json!([])));
        assert_eq!(a, Ok(json!("in-memory")));
        assert_eq!(run(2).await, Err(Failure::Rejected));
        let (a, ()) = tokio::join!(run(3), peer.verify(json!(["Vela"])));
        assert_eq!(a, Err(Failure::Unavailable));
        peer.closed().await;
        assert_eq!(WRITES.load(Ordering::SeqCst), 1);
    }).await;
}

#[test]
fn w10a_commit_rechecks_attestation_and_exact_typed_payload() {
    static GOOD: NpuWriter = NpuWriter { attest: |id, _| !id.root, write: |_, _| panic!("unreviewed write") };
    let mut id = Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false };
    let args = vec![json!("eco")];
    let change = NpuChange::parse(&id, "set_npu_power_mode", &args).unwrap();
    let make = |args| NpuRequest { method: "set_npu_power_mode".into(), args, change, writer: &GOOD };
    assert_eq!(make(vec![json!("perf")]).commit(&id), Err(Failure::Rejected));
    id.root = true;
    assert_eq!(make(args).commit(&id), Err(Failure::Rejected));
}

#[tokio::test]
async fn local_action_permit_is_spent_once_and_duplicates_or_revocation_never_reach_the_loader() {
    use super::super::super::{bundle, grants};
    use std::sync::atomic::AtomicU64;

    run(async {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let (mut plugin, bundle) = bundle::fixture_install(&home, "Vela", "0.25.1", false).unwrap();
        plugin.status = Status::Loaded;
        plugin.loaded_version = Some("0.25.1".into());
        let fingerprint = bundle.grant_fingerprint().unwrap();
        let root = tmp.path().join("config");
        let owner = 76561198000050050u64;
        let scope = grants::test_view_scope(&root, owner, &plugin, &fingerprint);
        let epoch = scope.epoch().unwrap();
        let bundle = Arc::new(bundle);
        let generation = Arc::new(AtomicU64::new(11));

        let vela = Identity { name: "Vela".into(), version: "0.25.1".into(), api_version: 1, root: false };
        let (session, mut peer) = pair_with(vela).await;
        let method = "set_game_settings";
        let args = vec![json!({"volume": 50})];
        let mint = |generation_now: u64| {
            scope.local_action_permit(
                owner, &plugin, Arc::clone(&bundle), Some(epoch), Arc::clone(&generation),
                generation_now, 4, Some(100), Some(200),
                StdInstant::now() + Duration::from_secs(30), method, &args,
            ).unwrap()
        };

        // One live ticket: fresh inventory verification, then exactly one RPC.
        let permit = Arc::new(mint(11));
        let (result, ()) = tokio::join!(
            session.call(method, args.clone(), session.local_action_approval(Arc::clone(&permit))),
            async {
                peer.verify(json!([])).await;
                let call = peer.read().await;
                assert_eq!(call["route"], "loader/call_plugin_method");
                assert_eq!(call["args"], json!(["Vela", "set_game_settings", {"volume": 50}]));
                peer.answer(call["id"].as_u64().unwrap(), json!({"ok": true})).await;
            }
        );
        assert_eq!(result, Ok(json!({"ok": true})));
        assert!(permit.is_consumed());

        // The same ticket again is rejected by the caller check and writes
        // nothing: no verification and no plugin call reach the Loader.
        assert_eq!(
            session.call(method, args.clone(), session.local_action_approval(Arc::clone(&permit))).await,
            Err(Failure::Rejected),
        );
        assert!(
            timeout(Duration::from_millis(200), peer.read()).await.is_err(),
            "a spent ticket reached the Loader",
        );

        // Bypassing the caller check with a fresh ticket still revalidates and
        // spends it at the worker. The first direct dispatch succeeds; a
        // duplicate with the same ticket is rejected after verification and
        // never writes the plugin call.
        let direct = Arc::new(mint(11));
        let wire = |id: u64| {
            Message::Text(json!({
                "type": 0, "id": id, "route": "loader/call_plugin_method",
                "args": ["Vela", "set_game_settings", {"volume": 50}],
            }).to_string().into())
        };
        let (first, ()) = tokio::join!(
            session.dispatch(4242, Dispatch::LocalAction(wire(4242), Arc::clone(&direct)),
                Duration::from_secs(5)),
            async {
                peer.verify(json!([])).await;
                let call = peer.read().await;
                assert_eq!(call["id"], json!(4242));
                peer.answer(4242, json!({"ok": true})).await;
            }
        );
        assert_eq!(first, Ok(json!({"ok": true})));
        assert!(direct.is_consumed());
        let (duplicate, ()) = tokio::join!(
            session.dispatch(4243, Dispatch::LocalAction(wire(4243), Arc::clone(&direct)),
                Duration::from_secs(5)),
            async { peer.verify(json!([])).await; }
        );
        assert_eq!(duplicate, Err(Failure::Rejected));
        assert!(
            timeout(Duration::from_millis(200), peer.read()).await.is_err(),
            "a duplicate dispatch reached the Loader",
        );

        // Revocation after minting but before execution: fresh verification
        // runs, then the epoch check rejects and no plugin call is written.
        let revoked = Arc::new(mint(11));
        assert_eq!(
            scope.revoke_method_outcome(method, &args),
            grants::RevokeOutcome::NotFound,
        );
        let (denied, ()) = tokio::join!(
            session.call(method, args.clone(), session.local_action_approval(Arc::clone(&revoked))),
            async { peer.verify(json!([])).await; }
        );
        assert_eq!(denied, Err(Failure::Rejected));
        assert!(!revoked.is_consumed());
        assert!(
            timeout(Duration::from_millis(200), peer.read()).await.is_err(),
            "a revoked ticket reached the Loader",
        );

        // A generation advance (page/account/game change) rejects tickets from
        // the previous view before dispatch and writes nothing.
        let stale = Arc::new(mint(11));
        generation.fetch_add(1, Ordering::AcqRel);
        assert_eq!(
            session.call(method, args.clone(), session.local_action_approval(Arc::clone(&stale))).await,
            Err(Failure::Rejected),
        );
        assert!(
            timeout(Duration::from_millis(200), peer.read()).await.is_err(),
            "a stale-generation ticket reached the Loader",
        );

        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn p09b07_vela_install_prompt_multiplexes_confirm_and_cancel_without_deadlock() {
    run(async {
        let vela = Identity {
            name: "Vela".into(),
            version: "0.25.1".into(),
            api_version: 1,
            root: false,
        };
        let (mut session, mut peer) = pair_with(vela).await;
        session.set_strict_consent(false);

        let begin_req = InstallBeginRequest {
            artifact: "Vela".into(),
            version: "0.32.1".into(),
            download_url: "https://github.com/example/vela/releases/download/0.32.1/vela.zip".into(),
            hash: "46a062c5b934d0220d0b376e59a11d9096861c5e98c6d496f1621cbb041f8712".into(),
            install_type: InstallType::Update,
        };

        // Cancel flow: `utilities/install_plugin` stays in-flight while Loader emits
        // `loader/add_plugin_install_prompt` and awaits `utilities/cancel_plugin_install`.
        let client_cancel = async {
            let begin = session.begin_plugin_install(begin_req.clone());
            let decide = async {
                let ticket = session.next_install_prompt().await.expect("install prompt ticket");
                assert_eq!(ticket.artifact(), "Vela");
                assert_eq!(ticket.version(), "0.32.1");
                assert_eq!(ticket.request_id(), "req-vela-0321-cancel");
                assert_eq!(ticket.hash(), begin_req.hash);
                assert_eq!(ticket.install_type(), InstallType::Update);
                assert!(ticket.matches_session_plugin());
                assert!(ticket.during_rpc());
                assert!(ticket.origin_matched());
                assert!(!ticket.is_expired(Instant::now()));
                // Install prompts must never leak into plugin JS events.
                assert!(timeout(Duration::from_millis(40), session.next_event()).await.is_err());
                session
                    .decide_install_prompt(ticket, InstallDecision::Cancel)
                    .await
            };
            tokio::join!(begin, decide)
        };
        let server_cancel = async {
            peer.verify(json!([])).await;
            let begin = peer.read().await;
            let begin_id = begin["id"].as_u64().unwrap();
            assert_eq!(begin["route"], json!("utilities/install_plugin"));
            assert_eq!(
                begin["args"],
                json!([begin_req.download_url, "Vela", "0.32.1", begin_req.hash, 2])
            );
            peer.send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-vela-0321-cancel", begin_req.hash, 2],
            }))
            .await;
            let cancel = peer.read().await;
            let cancel_id = cancel["id"].as_u64().unwrap();
            assert_eq!(cancel["route"], json!("utilities/cancel_plugin_install"));
            assert_eq!(cancel["args"], json!(["req-vela-0321-cancel"]));
            peer.answer(cancel_id, Value::Null).await;
            peer.answer(begin_id, Value::Null).await;
        };
        let ((begin_out, cancel_out), ()) = tokio::join!(client_cancel, server_cancel);
        assert_eq!(begin_out, Ok(Value::Null));
        assert_eq!(
            cancel_out,
            Ok(InstallDecisionReceipt {
                decision: InstallDecision::Cancel,
                artifact: "Vela".into(),
                version: "0.32.1".into(),
                request_id: "req-vela-0321-cancel".into(),
                rpc_ack_only: true,
            })
        );

        // Confirm flow on the same live session.
        let client_confirm = async {
            let begin = session.begin_plugin_install(begin_req.clone());
            let decide = async {
                let ticket = session.next_install_prompt().await.expect("confirm prompt ticket");
                assert_eq!(ticket.request_id(), "req-vela-0321-confirm");
                assert!(ticket.origin_matched());
                session
                    .decide_install_prompt(ticket, InstallDecision::Confirm)
                    .await
            };
            tokio::join!(begin, decide)
        };
        let server_confirm = async {
            let begin = peer.read().await;
            let begin_id = begin["id"].as_u64().unwrap();
            assert_eq!(begin["route"], json!("utilities/install_plugin"));
            peer.send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-vela-0321-confirm", begin_req.hash, 2],
            }))
            .await;
            let confirm = peer.read().await;
            let confirm_id = confirm["id"].as_u64().unwrap();
            assert_eq!(confirm["route"], json!("utilities/confirm_plugin_install"));
            assert_eq!(confirm["args"], json!(["req-vela-0321-confirm"]));
            peer.answer(confirm_id, Value::Null).await;
            peer.answer(begin_id, Value::Null).await;
        };
        let ((begin_out, confirm_out), ()) = tokio::join!(client_confirm, server_confirm);
        assert_eq!(begin_out, Ok(Value::Null));
        assert_eq!(
            confirm_out,
            Ok(InstallDecisionReceipt {
                decision: InstallDecision::Confirm,
                artifact: "Vela".into(),
                version: "0.32.1".into(),
                request_id: "req-vela-0321-confirm".into(),
                rpc_ack_only: true,
            })
        );

        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn p09b07_install_prompt_rejects_expired_duplicate_wrong_session_and_npu() {
    run(async {
        let vela = || Identity {
            name: "Vela".into(),
            version: "0.25.1".into(),
            api_version: 1,
            root: false,
        };
        // Session A: capture a bound ticket, then close A before opening Session B.
        let (session_a, mut peer_a) = pair_with(vela()).await;
        peer_a
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-session-a", "abcd", 2],
            }))
            .await;
        let foreign_ticket = session_a.next_install_prompt().await.unwrap();
        tokio::join!(session_a.close(), peer_a.closed());

        // Session B (strict mode by default).
        let (mut session_b, mut peer_b) = pair_with(vela()).await;

        // 1. Foreign ticket from Session A cannot dispatch on Session B.
        assert_eq!(
            session_b
                .decide_install_prompt(foreign_ticket, InstallDecision::Cancel)
                .await,
            Err(Failure::Rejected)
        );
        assert!(timeout(Duration::from_millis(60), peer_b.read()).await.is_err());

        // 2. Protected NPU install begin and prompt are unconditionally rejected/ignored.
        assert_eq!(
            session_b
                .begin_plugin_install(InstallBeginRequest {
                    artifact: NPU.into(),
                    version: "0.2.0".into(),
                    download_url: "https://example.invalid/npu.zip".into(),
                    hash: "deadbeef".into(),
                    install_type: InstallType::Update,
                })
                .await,
            Err(Failure::Rejected)
        );
        peer_b
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": [NPU, "0.2.0", "req-npu-blocked", "deadbeef", 2],
            }))
            .await;

        // 3. Unsolicited prompt in strict mode: Confirm is rejected (unproven),
        // while explicit Cancel of a live bound ticket still succeeds.
        peer_b
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-strict-unproven", "hash1", 2],
            }))
            .await;
        let strict_ticket = session_b.next_install_prompt().await.unwrap();
        assert_eq!(strict_ticket.request_id(), "req-strict-unproven");
        assert!(!strict_ticket.during_rpc());
        assert!(!strict_ticket.origin_matched());
        assert_eq!(
            session_b
                .decide_install_prompt(strict_ticket, InstallDecision::Confirm)
                .await,
            Err(Failure::Rejected)
        );
        assert!(timeout(Duration::from_millis(60), peer_b.read()).await.is_err());

        // 4. Expired ticket returns Timeout with zero wire frames.
        session_b.set_strict_consent(false);
        peer_b
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-expired", "hash2", 2],
            }))
            .await;
        let mut expired_ticket = session_b.next_install_prompt().await.unwrap();
        expired_ticket.expire_for_test();
        assert_eq!(
            session_b
                .decide_install_prompt(expired_ticket, InstallDecision::Cancel)
                .await,
            Err(Failure::Timeout)
        );
        assert!(timeout(Duration::from_millis(60), peer_b.read()).await.is_err());

        // 5. Duplicate request_id after settlement is ignored by queue.
        peer_b
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-once", "hash3", 2],
            }))
            .await;
        let once_ticket = session_b.next_install_prompt().await.unwrap();
        let (settled, ()) = tokio::join!(
            session_b.decide_install_prompt(once_ticket, InstallDecision::Cancel),
            async {
                peer_b.verify(json!([])).await;
                let msg = peer_b.read().await;
                assert_eq!(msg["route"], json!("utilities/cancel_plugin_install"));
                assert_eq!(msg["args"], json!(["req-once"]));
                peer_b.answer(msg["id"].as_u64().unwrap(), Value::Null).await;
            }
        );
        assert!(settled.is_ok());
        peer_b
            .send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["Vela", "0.32.1", "req-once", "hash3", 2],
            }))
            .await;
        assert!(timeout(Duration::from_millis(60), session_b.next_install_prompt()).await.is_err());

        tokio::join!(session_b.close(), peer_b.closed());
    })
    .await;
}

#[tokio::test]
async fn qa_agy007_default_mode_timeout_ceilings_and_concurrent_store_rpcs() {
    run(async {
        let store = Identity {
            name: "Armada Store".into(),
            version: "0.1.0".into(),
            api_version: 1,
            root: false,
        };
        let (mut session, mut peer) = pair_with(store).await;

        // Verify safe bounded RPC timeout policy across strict and default modes.
        assert_eq!(session.call_timeout(false), Duration::from_secs(15));
        assert_eq!(session.call_timeout(true), Duration::from_secs(15));
        session.set_strict_consent(false);
        assert_eq!(session.call_timeout(false), Duration::from_secs(60));
        assert_eq!(session.call_timeout(true), Duration::from_secs(25));
        assert!(OPEN_TIME >= Duration::from_secs(5) && OPEN_TIME <= Duration::from_secs(10));

        // Concurrent Armada Store calls: slow remote "popular" catalog must not
        // head-of-line block a fast local "categories" RPC on the same socket.
        let slow = session.call("get_popular_apps", vec![json!("android")], Approval::Allow);
        let fast = session.call("get_categories", vec![], Approval::Allow);
        let server = async {
            peer.verify(json!([])).await;
            let first = peer.read().await;
            let second = peer.read().await;
            let (popular_id, cat_id) = if first["args"][1] == json!("get_popular_apps") {
                assert_eq!(second["args"][1], json!("get_categories"));
                (first["id"].as_u64().unwrap(), second["id"].as_u64().unwrap())
            } else {
                assert_eq!(first["args"][1], json!("get_categories"));
                assert_eq!(second["args"][1], json!("get_popular_apps"));
                (second["id"].as_u64().unwrap(), first["id"].as_u64().unwrap())
            };
            // Reply out-of-order: fast categories resolves before slow remote popular list.
            peer.answer(cat_id, json!(["popular", "android"])).await;
            peer.answer(popular_id, json!({"apps": ["fdroid-1"]})).await;
        };
        let (slow_res, fast_res, ()) = tokio::join!(slow, fast, server);
        assert_eq!(fast_res, Ok(json!(["popular", "android"])));
        assert_eq!(slow_res, Ok(json!({"apps": ["fdroid-1"]})));

        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[tokio::test]
async fn qa_agy007_default_mode_single_rpc_timeout_keeps_session_alive_and_acks_late_reply() {
    run(async {
        let store = Identity {
            name: "Armada Store".into(),
            version: "0.1.0".into(),
            api_version: 1,
            root: false,
        };
        let (mut session, mut peer) = pair_with(store).await;
        session.set_strict_consent(false);

        // 1. A slow Store RPC times out cleanly without tearing down the plugin session.
        let (timed_out, slow_id) = tokio::join!(
            session.call_with_timeout(
                "get_popular_apps",
                vec![json!("fdroid")],
                Approval::Allow,
                Duration::from_millis(80),
            ),
            async {
                peer.verify(json!([])).await;
                let req = peer.read().await;
                assert_eq!(req["args"], json!(["Armada Store", "get_popular_apps", "fdroid"]));
                req["id"].as_u64().unwrap()
            }
        );
        assert_eq!(timed_out, Err(Failure::Timeout));

        // 2. Late reply for the timed-out ID is cleanly acknowledged and discarded,
        // while a fresh call succeeds on the still-healthy session (resetting timeout streak).
        let (fresh_res, ()) = tokio::join!(
            session.call("get_installed_apps", vec![], Approval::Allow),
            async {
                // Late reply for timed-out slow_id arrives before fresh call completes.
                peer.send(json!({"type": 1, "id": slow_id, "result": {"stale": true}})).await;
                let frame1 = peer.read().await;
                let frame2 = peer.read().await;
                let fresh_id = if frame1 == acknowledge(slow_id) {
                    assert_eq!(frame2["args"], json!(["Armada Store", "get_installed_apps"]));
                    frame2["id"].as_u64().unwrap()
                } else {
                    assert_eq!(frame1["args"], json!(["Armada Store", "get_installed_apps"]));
                    assert_eq!(frame2, acknowledge(slow_id));
                    frame1["id"].as_u64().unwrap()
                };
                peer.answer(fresh_id, json!({"installed": ["demo"]})).await;
            }
        );
        assert_eq!(fresh_res, Ok(json!({"installed": ["demo"]})));

        // 2b. Caller cancellation (dropping an in-flight RPC future in default mode)
        // keeps the session alive, retires its ID, and acknowledges any late reply.
        let cancelled_id = {
            let fut = session.call("get_slow_banner", vec![], Approval::Allow);
            tokio::pin!(fut);
            tokio::select! {
                _ = &mut fut => panic!("caller-cancelled rpc should remain pending"),
                req = peer.read() => {
                    assert_eq!(req["args"], json!(["Armada Store", "get_slow_banner"]));
                    req["id"].as_u64().unwrap()
                }
            }
        };
        let (after_cancel, ()) = tokio::join!(
            session.call("get_categories", vec![], Approval::Allow),
            async {
                peer.send(json!({"type": 1, "id": cancelled_id, "result": {"late": true}})).await;
                let frame1 = peer.read().await;
                let frame2 = peer.read().await;
                let cat_id = if frame1 == acknowledge(cancelled_id) {
                    assert_eq!(frame2["args"], json!(["Armada Store", "get_categories"]));
                    frame2["id"].as_u64().unwrap()
                } else {
                    assert_eq!(frame1["args"], json!(["Armada Store", "get_categories"]));
                    assert_eq!(frame2, acknowledge(cancelled_id));
                    frame1["id"].as_u64().unwrap()
                };
                peer.answer(cat_id, json!(["popular"])).await;
            }
        );
        assert_eq!(after_cancel, Ok(json!(["popular"])));

        // 3. Three consecutive RPC timeouts with zero healthy replies trip the
        // circuit breaker and close the session with Failure::Timeout.
        for attempt in 0..MAX_CONSECUTIVE_NONFATAL_TIMEOUTS {
            let (res, ()) = tokio::join!(
                session.call_with_timeout(
                    "hung_remote",
                    vec![json!(attempt)],
                    Approval::Allow,
                    Duration::from_millis(50),
                ),
                async {
                    let req = peer.read().await;
                    assert_eq!(req["args"], json!(["Armada Store", "hung_remote", attempt]));
                }
            );
            assert_eq!(res, Err(Failure::Timeout));
        }
        assert!(matches!(session.next_event().await, Err(Failure::Timeout)));
        peer.closed().await;
    })
    .await;
}

#[tokio::test]
async fn w92_a5_reload_and_disable_clear_in_flight_queued_and_deferred_rpcs_without_orphans() {
    run(async {
        for event in [
            "loader/disable_plugin",
            "loader/unload_plugin",
            "loader/import_plugin",
        ] {
            {
                let (mut session, mut peer) = pair().await;
                session.set_strict_consent(false);

                let call_a = session.call("pending_a", vec![json!(1)], Approval::Allow);
                let call_b = session.call("pending_b", vec![json!(2)], Approval::Allow);
                tokio::pin!(call_a);
                tokio::pin!(call_b);

                // Drive both multiplexed RPCs onto the wire so both sit in `in_flight`.
                let (read_done_tx, read_done_rx) = oneshot::channel::<()>();
                let server = async {
                    peer.verify(json!([])).await;
                    let first = peer.read().await;
                    let second = peer.read().await;
                    assert!(matches!(
                        first["args"][1].as_str(),
                        Some("pending_a" | "pending_b")
                    ));
                    assert!(matches!(
                        second["args"][1].as_str(),
                        Some("pending_a" | "pending_b")
                    ));
                    let _ = read_done_tx.send(());
                    // Wait briefly for the deferred sequential and queued commands to land.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    peer.send(json!({
                        "type": 5,
                        "event": event,
                        "args": [NAME, VERSION],
                    }))
                    .await;
                    peer.closed().await;
                };

                let client = async {
                    let mut res_a = None;
                    let mut res_b = None;
                    tokio::select! {
                        biased;
                        r = &mut call_a => res_a = Some(r),
                        r = &mut call_b => res_b = Some(r),
                        _ = read_done_rx => {}
                    }
                    assert!(res_a.is_none() && res_b.is_none(), "in-flight calls should still be pending");

                    // Enqueue a non-multiplexed call (parked in `deferred_seq`) and a
                    // follow-up call (buffered in `rx` while `can_accept == false`).
                    let seq_msg = Message::Text(
                        json!({
                            "type": 0,
                            "id": 999_001,
                            "route": "loader/call_plugin_method",
                            "args": [NAME, "deferred_seq_op"],
                        })
                        .to_string()
                        .into(),
                    );
                    let seq_call = session.dispatch(999_001, Dispatch::Loader(seq_msg), Duration::from_secs(5));
                    let queued_call = session.call("queued_after_seq", vec![], Approval::Allow);

                    let (ra, rb, rseq, rqueued) = tokio::join!(call_a, call_b, seq_call, queued_call);
                    assert_eq!(ra, Err(Failure::Unavailable), "{event}: in-flight A");
                    assert_eq!(rb, Err(Failure::Unavailable), "{event}: in-flight B");
                    assert_eq!(rseq, Err(Failure::Unavailable), "{event}: deferred sequential call");
                    assert_eq!(rqueued, Err(Failure::Unavailable), "{event}: queued rx call");
                    assert_eq!(session.next_event().await.err(), Some(Failure::Unavailable));
                    assert_eq!(session.events.install_counts(), (0, 0, 0, 0, true));
                };

                tokio::join!(client, server);
            }

            // Re-enabling / reloading cleanly opens a fresh session with zero stale state.
            let (mut fresh, mut fresh_peer) = pair().await;
            fresh.set_strict_consent(false);
            let (ok, ()) = tokio::join!(
                fresh.call("ping_after_reload", vec![], Approval::Allow),
                async {
                    fresh_peer.verify(json!([])).await;
                    let req = fresh_peer.read().await;
                    assert_eq!(req["args"], json!([NAME, "ping_after_reload"]));
                    fresh_peer
                        .answer(req["id"].as_u64().unwrap(), json!({"healthy": true}))
                        .await;
                }
            );
            assert_eq!(ok, Ok(json!({"healthy": true})));
            tokio::join!(fresh.close(), fresh_peer.closed());
        }
    })
    .await;
}

#[tokio::test]
async fn w92_a5_cancelled_in_flight_reclaims_all_slots_immediately_without_starvation() {
    run(async {
        let (mut session, mut peer) = pair().await;
        session.set_strict_consent(false);

        // Fill ALL MAX_IN_FLIGHT_CALLS (16) slots, then drop every caller future.
        let cancelled_ids: Vec<u64> = {
            let mut futs = Vec::with_capacity(MAX_IN_FLIGHT_CALLS);
            for i in 0..MAX_IN_FLIGHT_CALLS {
                futs.push(session.call("slow_slot", vec![json!(i)], Approval::Allow));
            }
            let all_calls = futures_util::future::join_all(futs);
            tokio::pin!(all_calls);
            let server_read = async {
                peer.verify(json!([])).await;
                let mut ids = Vec::with_capacity(MAX_IN_FLIGHT_CALLS);
                for _ in 0..MAX_IN_FLIGHT_CALLS {
                    let req = peer.read().await;
                    assert_eq!(req["args"][1], json!("slow_slot"));
                    ids.push(req["id"].as_u64().unwrap());
                }
                ids
            };
            tokio::select! {
                _ = &mut all_calls => panic!("slow_slot calls should remain pending until dropped"),
                ids = server_read => ids,
            }
        };
        assert_eq!(cancelled_ids.len(), MAX_IN_FLIGHT_CALLS);

        // Without immediate cancellation reclamation in select!, a 17th call
        // would starve until the 60s RPC deadline. It must dispatch immediately,
        // and late replies for retired IDs must be cleanly acknowledged.
        let late_id = cancelled_ids[0];
        let (res, ()) = tokio::join!(
            session.call("slot_17_after_cancel", vec![], Approval::Allow),
            async {
                peer.send(json!({"type": 1, "id": late_id, "result": {"stale": true}}))
                    .await;
                let f1 = peer.read().await;
                let f2 = peer.read().await;
                let live_id = if f1 == acknowledge(late_id) {
                    assert_eq!(f2["args"], json!([NAME, "slot_17_after_cancel"]));
                    f2["id"].as_u64().unwrap()
                } else {
                    assert_eq!(f1["args"], json!([NAME, "slot_17_after_cancel"]));
                    assert_eq!(f2, acknowledge(late_id));
                    f1["id"].as_u64().unwrap()
                };
                peer.answer(live_id, json!({"recovered": true})).await;
            }
        );
        assert_eq!(res, Ok(json!({"recovered": true})));
        tokio::join!(session.close(), peer.closed());

        // In strict mode (non_fatal_timeout == false), cancelling a multiplexed
        // install tx must fail closed immediately instead of lingering for 30s.
        let (strict_session, mut strict_peer) = pair().await;
        {
            let begin = strict_session.begin_plugin_install(InstallBeginRequest {
                artifact: NAME.into(),
                version: "2.0.0".into(),
                download_url: "https://example.invalid/sample.zip".into(),
                hash: "deadbeef".into(),
                install_type: InstallType::Update,
            });
            tokio::pin!(begin);
            tokio::select! {
                _ = &mut begin => panic!("begin_plugin_install should remain pending"),
                () = async {
                    strict_peer.verify(json!([])).await;
                    let req = strict_peer.read().await;
                    assert_eq!(req["route"], json!("utilities/install_plugin"));
                } => {}
            }
        }
        assert_eq!(strict_session.next_event().await.err(), Some(Failure::Interrupted));
        assert_eq!(strict_session.events.install_counts(), (0, 0, 0, 0, true));
        strict_peer.closed().await;
    })
    .await;
}

#[tokio::test]
async fn w92_a5_session_drop_and_close_immediately_clear_pending_install_tickets_and_origins() {
    run(async {
        // 1. Abrupt Session drop (without calling .close().await) closes EventRing
        // and clears all queued InstallPromptTickets / InstallOrigins immediately.
        let (mut session, mut peer) = pair().await;
        session.set_strict_consent(false);
        let events = Arc::clone(&session.events);
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": [NAME, "2.0.0", "req-drop-cleanup", "hash-drop", 2],
        }))
        .await;
        // Wait until the prompt is queued.
        for _ in 0..50 {
            if events.install_counts().0 == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(events.install_counts().0, 1);
        drop(session);
        assert_eq!(events.install_counts(), (0, 0, 0, 0, true));
        assert!(events.recv_install_prompt().await.is_err());
        peer.closed().await;

        // 2. Session::close() while a sequential call is waiting exits promptly
        // without hitting abort timeout and leaves zero leaked prompts.
        let (session2, mut peer2) = pair().await;
        let (sent_tx, sent_rx) = oneshot::channel::<()>();
        let call = tokio::spawn({
            let events_ref = Arc::clone(&session2.events);
            let commands_ref = session2.commands.clone();
            async move {
                let (resp_tx, resp_rx) = oneshot::channel();
                let msg = Message::Text(
                    json!({
                        "type": 0,
                        "id": 777_001,
                        "route": "loader/call_plugin_method",
                        "args": [NAME, "slow_seq"],
                    })
                    .to_string()
                    .into(),
                );
                commands_ref
                    .try_send(Call {
                        id: 777_001,
                        dispatch: Dispatch::Loader(msg),
                        deadline: Instant::now() + Duration::from_secs(10),
                        response: resp_tx,
                        multiplex: false,
                        non_fatal_timeout: false,
                        invalidates_verify: false,
                    })
                    .unwrap();
                let res = resp_rx.await.unwrap_or(Err(Failure::Interrupted));
                (res, events_ref.install_counts().4)
            }
        });
        let server = async {
            peer2.verify(json!([])).await;
            let req = peer2.read().await;
            assert_eq!(req["id"], json!(777_001));
            let _ = sent_tx.send(());
            peer2.closed().await;
        };
        let ((), (call_res, closed_flag)) = tokio::join!(
            server,
            async {
                sent_rx.await.unwrap();
                session2.close().await;
                call.await.unwrap()
            }
        );
        assert_eq!(call_res, Err(Failure::Interrupted));
        assert!(closed_flag);
    })
    .await;
}

#[tokio::test]
async fn w92_a5_lifecycle_mutating_route_invalidates_verify_cache_for_subsequent_rpc() {
    run(async {
        let (mut session, mut peer) = pair().await;
        session.set_strict_consent(false);

        // First call populates the 30s post-bind verify cache.
        let (r1, ()) = tokio::join!(
            session.call_allowlisted_route("loader/reload_plugin", vec![json!("OtherPlugin")]),
            async {
                peer.verify(json!([])).await;
                let req = peer.read().await;
                assert_eq!(req["route"], json!("loader/reload_plugin"));
                assert_eq!(req["args"], json!(["OtherPlugin"]));
                peer.answer(req["id"].as_u64().unwrap(), Value::Null).await;
            }
        );
        assert_eq!(r1, Ok(Value::Null));

        // Because the previous route mutated Loader lifecycle state, the very
        // next RPC MUST re-verify instead of reusing the 30s verify cache.
        let (r2, ()) = tokio::join!(
            session.call("post_reload_read", vec![], Approval::Allow),
            async {
                peer.verify(json!([])).await;
                let req = peer.read().await;
                assert_eq!(req["route"], json!("loader/call_plugin_method"));
                assert_eq!(req["args"], json!([NAME, "post_reload_read"]));
                peer.answer(req["id"].as_u64().unwrap(), json!({"fresh": true}))
                    .await;
            }
        );
        assert_eq!(r2, Ok(json!({"fresh": true})));
        tokio::join!(session.close(), peer.closed());
    })
    .await;
}

#[test]
fn w92_a5_auth_retry_guard_prevents_runaway_reauth_loops_and_honors_manual_reset() {
    use super::super::super::health_guard::DisconnectRecovery;
    use super::super::{BACKOFF_BASE, BACKOFF_MAX, ReconnectBackoff};

    let mut backoff = ReconnectBackoff::new();
    let mut auth_guard = AuthRetryGuard::new();
    let mut recovery = DisconnectRecovery::new();
    let t0 = StdInstant::now();

    // 1. First Failure::Auth during reload/re-enable sets backoff AND preserves
    // Failure::Auth (NEVER masking as auto-recoverable Failure::Busy).
    let steps = auth_guard.record_outcome(Err(Failure::Auth), false, t0);
    assert_eq!(steps, 1);
    assert_eq!(auth_guard.consecutive_auth_failures(), 1);
    assert!(!auth_guard.is_circuit_tripped());
    for _ in 0..steps {
        let _ = backoff.record_failure(Failure::Auth, t0);
    }
    let during_cooldown = auth_guard.check(backoff.check(t0 + Duration::from_millis(100)), t0 + Duration::from_millis(100));
    assert_eq!(during_cooldown, Err(Failure::Auth));
    // Verify DisconnectRecovery does NOT auto-retry on Failure::Auth.
    assert!(!DisconnectRecovery::is_auto_recoverable(Failure::Auth));
    assert_eq!(recovery.record_failure(Failure::Auth, t0), None);
    assert_eq!(
        recovery.poll(t0 + Duration::from_secs(10)),
        super::super::super::health_guard::RecoveryDecision::ManualRequired
    );

    // 2. Second consecutive Failure::Auth within AUTH_BURST_WINDOW trips the
    // auth circuit breaker directly to full BACKOFF_MAX (30s) — no retry storm!
    let t1 = t0 + BACKOFF_BASE;
    assert_eq!(auth_guard.check(backoff.check(t1), t1), Ok(()));
    let steps2 = auth_guard.record_outcome(Err(Failure::Auth), false, t1);
    assert_eq!(steps2, AUTH_BACKOFF_ESCALATE_STEPS);
    assert!(auth_guard.is_circuit_tripped());
    for _ in 0..steps2 {
        let _ = backoff.record_failure(Failure::Auth, t1);
    }
    assert_eq!(backoff.remaining(t1), BACKOFF_MAX);
    assert_eq!(
        auth_guard.check(backoff.check(t1 + Duration::from_secs(29)), t1 + Duration::from_secs(29)),
        Err(Failure::Auth)
    );

    // 3. Explicit manual reconnect (`reset_connect_backoff` -> `backoff.record_success()`)
    // clears the tripped auth circuit immediately so the user can retry once.
    backoff.record_success();
    let t2 = t1 + Duration::from_secs(2);
    assert_eq!(auth_guard.check(backoff.check(t2), t2), Ok(()));
    assert_eq!(auth_guard.consecutive_auth_failures(), 0);
    assert!(!auth_guard.is_circuit_tripped());

    // 4. NotDeckyService is also preserved during cooldown and trips on repeat.
    let steps_nds = auth_guard.record_outcome(Err(Failure::NotDeckyService), false, t2);
    for _ in 0..steps_nds {
        let _ = backoff.record_failure(Failure::NotDeckyService, t2);
    }
    assert_eq!(
        auth_guard.check(backoff.check(t2 + Duration::from_millis(50)), t2 + Duration::from_millis(50)),
        Err(Failure::NotDeckyService)
    );

    // 5. Official Steam failure is always preserved as Failure::Steam (never Auth/Busy).
    let t3 = t2 + BACKOFF_BASE;
    let steps_steam = auth_guard.record_outcome(Err(Failure::Steam), false, t3);
    for _ in 0..steps_steam {
        let _ = backoff.record_failure(Failure::Steam, t3);
    }
    assert_eq!(
        auth_guard.check(backoff.check(t3 + Duration::from_millis(50)), t3 + Duration::from_millis(50)),
        Err(Failure::Steam)
    );

    // 6. Healthy connect clears all backoff and auth-guard counters cleanly.
    let t4 = t3 + BACKOFF_MAX;
    let _ = auth_guard.record_outcome(Ok(()), false, t4);
    backoff.record_success();
    assert_eq!(auth_guard.consecutive_auth_failures(), 0);
    assert_eq!(auth_guard.check(backoff.check(t4), t4), Ok(()));
}

#[tokio::test]
async fn w92_a5_install_prompt_ticket_lifecycle_evicts_bounds_and_never_leaks() {
    run(async {
        let store = Identity {
            name: "Armada Store".into(),
            version: "0.2.0".into(),
            api_version: 1,
            root: false,
        };
        let (mut session, mut peer) = pair_with(store).await;
        session.set_strict_consent(false);

        // 1. Failed begin_plugin_install cleans up its InstallOrigin immediately via RAII
        // so a later unsolicited prompt cannot inherit `origin_matched == true`.
        let begin_req = InstallBeginRequest {
            artifact: "TargetPlugin".into(),
            version: "1.2.0".into(),
            download_url: "https://example.invalid/target.zip".into(),
            hash: "0123456789abcdef".into(),
            install_type: InstallType::Update,
        };
        let (rejected, ()) = tokio::join!(
            session.begin_plugin_install(begin_req.clone()),
            async {
                peer.verify(json!([])).await;
                let req = peer.read().await;
                let id = req["id"].as_u64().unwrap();
                peer.send(json!({"type": -1, "id": id, "error": {"message": "denied"}}))
                    .await;
                assert_eq!(peer.read().await, acknowledge(id));
            }
        );
        assert_eq!(rejected, Err(Failure::Rejected));
        assert_eq!(session.events.install_counts().1, 0, "InstallOrigin must be removed on failure");

        // Unsolicited prompt now arrives without matching the already-cleaned origin.
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["TargetPlugin", "1.2.0", "req-after-fail", "0123456789abcdef", 2],
        }))
        .await;
        let ticket = session.next_install_prompt().await.unwrap();
        assert!(!ticket.origin_matched(), "failed begin must not leak InstallOrigin");
        assert_eq!(session.events.install_counts().2, 1, "one outstanding ticket");

        // 2. Dropping a dequeued InstallPromptTicket without calling decide_install_prompt
        // decrements outstanding count to 0 AND retires its request_id against replays.
        drop(ticket);
        assert_eq!(session.events.install_counts().2, 0, "dropped ticket must release lease");
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["TargetPlugin", "1.2.0", "req-after-fail", "0123456789abcdef", 2],
        }))
        .await;
        assert!(
            timeout(Duration::from_millis(60), session.next_install_prompt())
                .await
                .is_err(),
            "abandoned ticket request_id must not re-enqueue"
        );

        // 3. Cross-plugin disable/reload evicts queued prompts for TargetPlugin while
        // preserving sibling HealthyPlugin AND invalidating already-dequeued tickets for TargetPlugin.
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["TargetPlugin", "1.2.0", "req-target-dequeued", "h1", 2],
        }))
        .await;
        let dequeued_target = session.next_install_prompt().await.unwrap();
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["TargetPlugin", "1.2.0", "req-target-queued", "h2", 2],
        }))
        .await;
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["HealthyPlugin", "3.0.0", "req-sibling-ok", "h3", 0],
        }))
        .await;
        for _ in 0..50 {
            if session.events.install_counts().0 == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(session.events.install_counts().0, 2);

        // TargetPlugin is disabled/reloaded -> its queued prompt is evicted,
        // its dequeued ticket fails closed with Unavailable (0 wire frames),
        // and HealthyPlugin's ticket survives cleanly.
        peer.send(json!({
            "type": 5,
            "event": "loader/disable_plugin",
            "args": ["TargetPlugin"],
        }))
        .await;
        for _ in 0..100 {
            if session.events.install_counts().0 == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(session.events.install_counts().0, 1);
        let sibling = session.next_install_prompt().await.unwrap();
        assert_eq!(sibling.artifact(), "HealthyPlugin");
        assert_eq!(sibling.request_id(), "req-sibling-ok");
        assert_eq!(
            session
                .decide_install_prompt(dequeued_target, InstallDecision::Confirm)
                .await,
            Err(Failure::Unavailable)
        );
        assert!(timeout(Duration::from_millis(50), peer.read()).await.is_err());
        drop(sibling);
        assert_eq!(session.events.install_counts().0, 0);
        assert_eq!(session.events.install_counts().2, 0);

        // 4. Burst flood stays strictly bounded at INSTALL_PROMPT_QUEUE_CAPACITY
        // and idle expiry pruning evicts all stale tickets + records settled IDs.
        for i in 0..(INSTALL_PROMPT_QUEUE_CAPACITY + 20) {
            peer.send(json!({
                "type": 5,
                "event": "loader/add_plugin_install_prompt",
                "args": ["BurstPlugin", "1.0.0", format!("req-burst-{i}"), "hb", 0],
            }))
            .await;
        }
        // Sync via a quick RPC so all burst frames are processed by the worker.
        let (sync_ok, ()) = tokio::join!(
            session.call("sync_burst", vec![], Approval::Allow),
            async {
                let req = peer.read().await;
                peer.answer(req["id"].as_u64().unwrap(), json!(true)).await;
            }
        );
        assert_eq!(sync_ok, Ok(json!(true)));
        let (queued_prompts, _, _, _, _) = session.events.install_counts();
        assert_eq!(queued_prompts, INSTALL_PROMPT_QUEUE_CAPACITY);

        // Simulate deadline expiry -> all 8 expired tickets are evicted cleanly
        // and settled_install_ids stays bounded (<= MAX_SETTLED_INSTALL_IDS).
        session
            .events
            .prune_expired_install_state(Instant::now() + INSTALL_PROMPT_DEADLINE + Duration::from_secs(1));
        let (queued_after, origins_after, outstanding_after, settled_after, closed_after) =
            session.events.install_counts();
        assert_eq!(queued_after, 0);
        assert_eq!(origins_after, 0);
        assert_eq!(outstanding_after, 0);
        assert!(settled_after <= MAX_SETTLED_INSTALL_IDS);
        assert!(!closed_after);

        // 5. Own-plugin disable closes the session and wakes awaiting prompt receiver.
        peer.send(json!({
            "type": 5,
            "event": "loader/add_plugin_install_prompt",
            "args": ["Armada Store", "0.3.0", "req-self-before-disable", "hs", 2],
        }))
        .await;
        let own_ticket = session.next_install_prompt().await.unwrap();
        peer.send(json!({
            "type": 5,
            "event": "loader/disable_plugin",
            "args": ["Armada Store"],
        }))
        .await;
        assert_eq!(session.next_install_prompt().await.err(), Some(Failure::Unavailable));
        assert_eq!(
            session
                .decide_install_prompt(own_ticket, InstallDecision::Cancel)
                .await,
            Err(Failure::Unavailable)
        );
        assert_eq!(session.events.install_counts(), (0, 0, 0, 0, true));
        peer.closed().await;
    })
    .await;
}

#[test]
fn m31m_strict_consent_rejects_api_3_and_reset_connect_backoff_clears_auth_circuit() {
    use super::super::{BACKOFF_BASE, reset_connect_backoff};

    reset_connect_backoff();

    // 1. Identity::from_plugin matches decky.rs::ready_for:
    //    strict_consent rejects api_version == 3, None, Some(4), and missing package.json version;
    //    default (non-strict) mode accepts api_version 0..=3 and rejects None/Some(4)/missing version.
    let base = Plugin {
        name: NAME.into(),
        version: Some(VERSION.into()),
        api_version: Some(3),
        root: false,
        status: Status::Loaded,
        loaded_version: Some(VERSION.into()),
    };
    assert!(matches!(Identity::from_plugin(&base, true), Err(Failure::Version)));
    let default_v3 = Identity::from_plugin(&base, false).expect("default mode accepts API 3");
    assert!(
        default_v3
            .verify(json!([{"name": NAME, "version": VERSION, "disabled": false, "load_type": 2}]))
            .is_ok()
    );
    for api in [0, 1, 2] {
        let p = Plugin { api_version: Some(api), ..base.clone() };
        assert!(Identity::from_plugin(&p, true).is_ok(), "strict accepts API {api}");
        assert!(Identity::from_plugin(&p, false).is_ok(), "default accepts API {api}");
    }
    for bad_api in [None, Some(4)] {
        let p = Plugin { api_version: bad_api, ..base.clone() };
        assert!(matches!(Identity::from_plugin(&p, true), Err(Failure::Version)));
        assert!(matches!(Identity::from_plugin(&p, false), Err(Failure::Version)));
    }
    let missing_pkg_ver = Plugin { version: None, api_version: Some(1), ..base };
    assert!(matches!(Identity::from_plugin(&missing_pkg_ver, true), Err(Failure::Version)));
    assert!(matches!(Identity::from_plugin(&missing_pkg_ver, false), Err(Failure::Version)));

    // 2. Manual reset_connect_backoff() clears AUTH_RETRY_GUARD even when invoked
    //    after the initial 500ms cooldown has already elapsed within the 60s burst window.
    let t0 = StdInstant::now();
    record_guarded_connect_outcome::<()>(&Err(Failure::Auth), false, t0);
    assert_eq!(auth_retry_guard_failures_for_test(), 1);
    let after_short_cooldown = t0 + BACKOFF_BASE + Duration::from_millis(50);
    reset_connect_backoff();
    assert_eq!(auth_retry_guard_failures_for_test(), 0);
    assert_eq!(check_guarded_connect_backoff(after_short_cooldown), Ok(()));

    // Recording a new Auth failure after reset must NOT immediately trip the 30s circuit.
    record_guarded_connect_outcome::<()>(&Err(Failure::Auth), false, after_short_cooldown);
    assert_eq!(auth_retry_guard_failures_for_test(), 1);
    assert_eq!(
        check_guarded_connect_backoff(after_short_cooldown + BACKOFF_BASE),
        Ok(())
    );
    reset_connect_backoff();
}
