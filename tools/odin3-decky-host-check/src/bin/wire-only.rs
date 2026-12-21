//! Portable unit check for the isolated WebSocket pair, distinct from WebKit.
#![allow(dead_code, unused_crate_dependencies)]
use serde_json::json;
const NAME: &str = "Aurora API2 Test";
const VERSION: &str = "0.0.1";
const SERVICE: &str = "replayed_service";
type Result<T> = std::result::Result<T, &'static str>;
mod inventory {
    include!(concat!(env!("OUT_DIR"), "/metadata.rs"));
    #[derive(Default)]
    pub(crate) struct Inventory {
        pub(crate) loader_installed: bool,
        pub(crate) version: Option<String>,
        pub(crate) unavailable: bool,
    }
}
include!(concat!(env!("OUT_DIR"), "/redaction_module.rs"));
mod grants {
    pub(crate) fn is_npu_plugin(name: &str) -> bool {
        name.eq_ignore_ascii_case("Odin3 NPU Power")
            || name.to_ascii_lowercase().contains("npu")
    }
}
#[path = "../loader.rs"]
mod loader;
use loader::standard::{self, Access, Approval};

#[tokio::main(flavor = "current_thread")]
async fn main() {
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
            let s = standard::open(&plugin, view).await.unwrap();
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
            s.close().await;
            let case = if enabled { "wire_only_approved" } else { "wire_only_rejected" };
            println!("{}", loader::finish(case, enabled).await.unwrap());
        }
    })
    .await
    .expect("memory-only test timeout");
}
