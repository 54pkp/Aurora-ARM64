//! No real host discovery or inventory. The same fixture is reused for all
//! runs. The renderer, its Python bridge, WebKit, runtime, and standard RPC
//! dispatcher are unmodified. The WebSocket terminates in process memory.
#![allow(dead_code)]
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, &'static str>;
const NAME: &str = "Aurora API2 Test";
const VERSION: &str = "0.0.1";
const PROBE: &str = include_str!("probe.mjs");
const W: u32 = 480;
const H: u32 = 256;
const CANCEL: &str = "watchdog_cancel";
const CLOSED: &str = "pending_shutdown";
const NORMAL: &str = "deny_then_allow";
const CALL: &str = "replayed_call";
const SERVICE: &str = "replayed_service";

mod host;
mod loader;
mod observer;
mod pixels;
include!(concat!(env!("OUT_DIR"), "/real_renderer_module.rs"));
include!(concat!(env!("OUT_DIR"), "/redaction_module.rs"));

mod bigpicture {
    pub(crate) mod system {
        include!(concat!(env!("OUT_DIR"), "/process_guard_module.rs"));
    }
}

// The offline runner has no library provider, account, or path to consent.
// An uninhabited preview prevents the fixture from accessing a real Shelf.
mod collection_preview {
    pub(super) enum Preview {}
    impl Preview {
        pub(super) fn extend(self, _: &mut serde_json::Value) {
            match self {}
        }
    }
}

mod local_bridge {
    use super::{bundle::Bundle, grants::Scope, host::{Notice, Review}, inventory::Plugin};
    use serde_json::Value;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    pub(crate) const REVIEW_ID: u64 = u64::MAX;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum BridgeStatus {
        Unavailable,
    }

    pub(crate) enum BridgeCommand {
        Open { id: u64, url: String },
        Send { id: u64, data: String },
        Close { id: u64 },
        Decide { allow: bool },
        Remember,
    }

    pub(crate) enum BridgeOutput {
        Page(Value),
        Status(BridgeStatus),
        Ask(Review),
        Expired(u64),
        SaveFailed,
    }

    pub(crate) struct ManagerConfig;
    impl ManagerConfig {
        pub(crate) fn advertisement(&self) -> Value {
            Value::Null
        }
    }

    pub(crate) enum Prepared {
        Off,
        Unavailable,
        Ready(ManagerConfig),
    }

    pub(crate) fn prepare(
        _plugin: &Plugin,
        _bundle: &Arc<Bundle>,
        _info: &Value,
        _owner: Option<u64>,
        _scope: Option<&Scope>,
        _fixture: bool,
        _bridge_ok: bool,
    ) -> Prepared {
        Prepared::Off
    }

    pub(crate) fn start(
        _config: ManagerConfig,
        _events: mpsc::Sender<Notice>,
        _commands: mpsc::Receiver<BridgeCommand>,
        _output: mpsc::Sender<BridgeOutput>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async {})
    }
}

mod inventory {
    include!(concat!(env!("OUT_DIR"), "/metadata.rs"));

    #[derive(Default)]
    pub(crate) struct Inventory {
        pub(crate) loader_installed: bool,
        pub(crate) version: Option<String>,
        pub(crate) unavailable: bool,
    }
}

// The standalone host check never writes the product's grant store. Persistent
// permissions (K06/K07) are covered by the product tests; here the runtime sees
// the same API with permanent grants unavailable, and owner is passed as None.
mod grants {
    use super::inventory::Plugin;
    use serde_json::Value;

    #[derive(Clone, Debug)]
    pub(crate) struct Scope;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Saved {
        Added,
        Existing,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum RememberError {
        Stale,
        Failed,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum RevokeOutcome {
        Removed,
        NotFound,
        Failed,
    }

    pub(crate) fn scope(_owner: u64, _plugin: &Plugin, _code: &str) -> Option<Scope> {
        None
    }

    pub(crate) fn is_npu_plugin(name: &str) -> bool {
        name.eq_ignore_ascii_case("Odin3 NPU Power")
            || name.to_ascii_lowercase().contains("npu")
    }

    pub(crate) fn is_forbidden_npu_method(method: &str) -> bool {
        method.to_ascii_lowercase().contains("npu")
            || method.eq_ignore_ascii_case("set_vela_service_enabled")
    }

    pub(crate) fn is_read_poll_method(_method: &str) -> bool {
        false
    }

    #[derive(Default)]
    pub(crate) struct SessionGrants;

    impl SessionGrants {
        pub(crate) fn new() -> Self {
            Self
        }
        pub(crate) fn approve_read_poll(
            &mut self,
            _scope: &Scope,
            _owner: u64,
            _plugin: &Plugin,
            _code: &str,
            _method: &str,
            _args: &[Value],
        ) -> bool {
            false
        }
        pub(crate) fn allowed_verified(
            &self,
            _scope: &Scope,
            _owner: u64,
            _plugin: &Plugin,
            _code: &str,
            _method: &str,
            _args: &[Value],
        ) -> bool {
            false
        }
        pub(crate) fn revoke_method(&mut self, _scope: &Scope, _method: &str, _args: &[Value]) -> bool {
            false
        }
        pub(crate) fn clear(&mut self) {}
    }

    impl Scope {
        pub(crate) fn allowed(&self, _method: &str, _args: &[Value]) -> bool {
            false
        }
        pub(crate) fn matches_binding(&self, _owner: u64, _plugin: &Plugin, _code: &str) -> bool {
            false
        }
        pub(crate) fn allowed_verified(
            &self,
            _owner: u64,
            _plugin: &Plugin,
            _code: &str,
            _method: &str,
            _args: &[Value],
        ) -> bool {
            false
        }
        pub(crate) fn bindable(&self, _method: &str, _args: &[Value]) -> bool {
            false
        }
        pub(crate) fn epoch(&self) -> Option<u64> {
            None
        }
        pub(crate) fn remember(
            &self,
            _method: &str,
            _args: &[Value],
            _basis: u64,
            _valid: impl Fn() -> bool,
        ) -> Result<Saved, RememberError> {
            Err(RememberError::Failed)
        }
        pub(crate) fn revoke_method(&self, _method: &str, _args: &[Value]) -> bool {
            false
        }
        pub(crate) fn revoke_method_outcome(&self, _method: &str, _args: &[Value]) -> RevokeOutcome {
            RevokeOutcome::Failed
        }
    }
}

mod bundle {
    use super::{NAME, PROBE, inventory::Plugin};
    pub(super) struct Bundle {
        pub source: String,
    }
    pub(super) fn load(plugin: &Plugin) -> Result<Bundle, ()> {
        if plugin.name != NAME {
            return Err(());
        }
        Ok(Bundle {
            source: PROBE.into(),
        })
    }
    impl Bundle {
        /// The isolated check passes owner=None, so no grant is created or
        /// replayed here. Keep the production method available for compilation.
        pub(super) fn grant_fingerprint(&self) -> Option<String> {
            None
        }
    }
}
mod services {
    use super::*;
    pub static CALLS: AtomicU64 = AtomicU64::new(0);
    pub fn extend(info: &mut Value) {
        info["apps"] = json!([]);
    }
    pub fn answer(_: &Value, _: &str, _: &Value) -> Option<Value> {
        CALLS.fetch_add(1, Ordering::SeqCst);
        None
    }
}
mod renderer {
    // Preserve both real channels. Observe the join result that runtime::run
    // otherwise discards to check the bridge really completed its lifecycle.
    pub(super) use super::real_renderer::Event;
    use super::{Value, real_renderer};
    use tokio::sync::mpsc::{Receiver, Sender};
    pub(super) fn mount_timeout() -> std::time::Duration {
        let native = real_renderer::mount_timeout();
        if super::tcg() { native * 4 } else { native }
    }

    pub(super) static RESULT: std::sync::Mutex<Option<Result<(), real_renderer::Error>>> =
        std::sync::Mutex::new(None);
    pub(super) async fn run(
        boot: Value,
        input: Receiver<Value>,
        output: Sender<Event>,
    ) -> Result<(), real_renderer::Error> {
        let result = real_renderer::run(boot, input, output).await;
        // No bridge stderr, arbitrary exit values or plugin output.
        if let Err(real_renderer::Error::Bridge(code @ 72..=75)) = result {
            eprintln!("bridge-exit={code}");
        }
        *RESULT.lock().unwrap() = Some(result);
        result
    }
}

// Only this standalone mode extends test deadlines and cold mount in TCG.
// Production review, RPC, I/O and disposal limits are unchanged.
fn tcg() -> bool {
    std::env::args().skip(1).eq(["--tcg"])
}

async fn bounded<T>(
    native: u64,
    reason: &'static str,
    task: impl std::future::Future<Output = Result<T>>,
) -> Result<(T, Option<Value>)> {
    let vm = tcg();
    let limit = Duration::from_secs(if vm { native * 4 } else { native });
    let start = Instant::now();
    let result = tokio::time::timeout(limit, task).await.map_err(|_| reason)??;
    if !vm {
        return Ok((result, None));
    }
    // A long synchronous frame decode can return after Tokio's deadline.
    let elapsed = start.elapsed();
    if elapsed >= limit {
        return Err(reason);
    }
    let timing = json!({
        "timeout_s":limit.as_secs(), "elapsed_ms":elapsed.as_millis(),
        "over_native":elapsed >= Duration::from_secs(native)
    });
    Ok((result, Some(timing)))
}

async fn tests(png: bool) -> Result<Value> {
    observer::verify()?;
    let mut stale = None;
    let mut cases = Vec::new();
    for case in [CLOSED, NORMAL, CALL, SERVICE, CANCEL] {
        eprintln!("running-case={case}");
        let from = Instant::now();
        let ((mut trace, old), timing) = bounded(
            24,
            "controller watchdog",
            host::exercise(case, stale.take(), png),
        )
        .await
        .inspect_err(|reason| eprintln!("case={case}, failure={reason}"))?;
        if let Some(timing) = timing {
            trace["tcg"] = timing;
            trace["tcg"]["mount_budget_s"] = json!(renderer::mount_timeout().as_secs());
            trace["tcg"]["native_mount_budget_s"] = json!(real_renderer::mount_timeout().as_secs());
        }
        stale = old;
        trace["case"] = json!(case);
        trace["elapsed_ms"] = json!(from.elapsed().as_millis());
        cases.push(trace);
    }
    Ok(
        json!({"passed":true,"cases":cases,"websocket":"in-memory duplex","plugin":"synthetic ESM API2"}),
    )
}

fn main() {
    let mode = std::env::args().skip(1).collect::<Vec<_>>();
    if mode == ["--observe"] {
        std::process::exit(observer::exit_code(observer::run()));
    }
    if !mode.is_empty() && mode != ["--png"] && !tcg() {
        eprintln!("usage: odin3-host-check [--png | --tcg]");
        std::process::exit(2)
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    match runtime.block_on(tests(mode == ["--png"])) {
        Ok(report) => println!("{report}"),
        Err(reason) => {
            println!("{}", json!({"passed":false,"failure":reason}));
            std::process::exit(1);
        }
    }
}
