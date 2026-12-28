//! Portable unit check for the isolated WebSocket pair, distinct from WebKit.
#![allow(dead_code, unused_crate_dependencies)]
use serde_json::json;
const NAME: &str = "Aurora API2 Test";
const VERSION: &str = "0.0.1";
const SERVICE: &str = "replayed_service";
type Result<T> = std::result::Result<T, &'static str>;
mod bigpicture {
    pub mod system {
        pub mod process_guard {
            use serde_json::Value;

            pub struct ProcessContext;

            impl ProcessContext {
                pub fn current(_game_pid: Option<u32>) -> Self {
                    Self
                }
            }

            pub fn is_protected_termination_rpc(
                _method: &str,
                _args: &[Value],
                _ctx: &ProcessContext,
            ) -> Option<&'static str> {
                None
            }
        }
    }
}
mod inventory {
    include!(concat!(env!("OUT_DIR"), "/metadata.rs"));
    // One shared fixture-only Inventory, not a real filesystem scan.
    pub(crate) use crate::loader::FixtureInventory as Inventory;
}
// No filesystem surface for the memory-only loader fixture.
mod bundle {
    pub(super) struct Bundle;
    pub(super) fn load(_: &super::inventory::Plugin) -> Result<Bundle, ()> { Err(()) }
    impl Bundle {
        pub(super) fn file_sha256(&self, _: &[&str]) -> Option<String> { None }
    }
}
include!(concat!(env!("OUT_DIR"), "/redaction_module.rs"));
mod grants {
    pub(crate) fn is_npu_plugin(name: &str) -> bool {
        name.eq_ignore_ascii_case("Odin3 NPU Power")
            || name.to_ascii_lowercase().contains("npu")
    }

    /// The memory-only wire check never issues a verified local read permit;
    /// this stub only satisfies the production loader's type references.
    pub(crate) struct LocalReadPermit;

    impl LocalReadPermit {
        pub(crate) fn is_live(&self) -> bool {
            false
        }
        pub(crate) fn matches_call(
            &self,
            _name: &str,
            _version: &str,
            _api: u32,
            _root: bool,
            _method: &str,
            _args: &[serde_json::Value],
        ) -> bool {
            false
        }
        pub(crate) fn revalidate(&self) -> bool {
            false
        }
    }

    /// The memory-only wire check never issues an automatic local-action
    /// permit; this stub only satisfies the production loader's type references.
    pub(crate) struct LocalActionPermit;

    impl LocalActionPermit {
        pub(crate) fn is_live(&self) -> bool {
            false
        }
        pub(crate) fn matches_context(
            &self,
            _generation: u64,
            _running: Option<u64>,
            _viewed: Option<u64>,
        ) -> bool {
            false
        }
        pub(crate) fn matches_call(
            &self,
            _name: &str,
            _version: &str,
            _api: u32,
            _root: bool,
            _method: &str,
            _args: &[serde_json::Value],
        ) -> bool {
            false
        }
        pub(crate) fn revalidate(&self) -> bool {
            false
        }
        pub(crate) fn commit(&self) -> bool {
            false
        }
    }
}
#[path = "../loader.rs"]
mod loader;
use loader::standard::{self, Access, Approval};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    loader::verify_fixture_inventory_contract().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let plugin = inventory::Plugin {
            name: NAME.into(),
            version: Some(VERSION.into()),
            api_version: Some(1),
            root: false,
            status: inventory::Status::Loaded,
            loaded_version: Some(VERSION.into()),
        };
        for enabled in [false, true] {
            loader::reset();
            // Each invocation owns the review channel until this iteration ends.
            let (view, _receiver) = tokio::sync::mpsc::channel::<()>(1);
            let s = standard::open(&plugin, view, true).await.unwrap();
            let args = vec![json!("确认"), json!(7)];
            assert_eq!(s.access("apply_probe", &args), Access::Confirm);
            assert_eq!(
                s.call("apply_probe", args.clone(), Approval::Automatic)
                    .await,
                Err(loader::Failure::Rejected)
            );
            if enabled {
                let (answer, event) = tokio::join!(
                    s.call("apply_probe", args.clone(), Approval::Confirmed(1)),
                    s.next_event()
                );
                assert_eq!(answer.unwrap(), json!({"text":"确认回执"}));
                assert_eq!(
                    json!(event.unwrap()),
                    json!({"name":"progress","args":["事件",17]})
                );
                assert_eq!(
                    s.call("apply_probe", args, Approval::Confirmed(1)).await,
                    Err(loader::Failure::Rejected)
                );
            }
            // A reviewable read-looking name is not an automatically granted read.
            assert_eq!(s.access("npu_update_status", &[]), Access::Confirm);
            assert_eq!(
                s.call("npu_update_status", Vec::new(), Approval::Automatic).await,
                Err(loader::Failure::Rejected)
            );
            // A confirmation on a different operation must never turn an untyped path RPC
            // into a power writer. Only the isolated ordinary apply_probe can reach the peer.
            let raw = vec![json!({"path": "/run/vela-npu/power/profile"})];
            assert_eq!(s.access("apply_probe", &raw), Access::Denied);
            assert_eq!(s.call("apply_probe", raw, Approval::Confirmed(2)).await, Err(loader::Failure::Rejected));
            s.close().await;
            println!("{}", loader::wire_only_receipt(enabled).await.unwrap());
        }
    })
    .await
    .expect("memory-only test timeout");
}
