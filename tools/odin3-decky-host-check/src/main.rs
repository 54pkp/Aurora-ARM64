//! No real host discovery or inventory. Only fixed synthetic modules are loaded.
//! The renderer, its Python bridge, WebKit, runtime, and standard RPC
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
const INPUT_RELOAD: &str = "input_reload";
const INPUT_RETIRE: &str = "input_reload_retire";
const INPUT_REOPEN: &str = "input_reload_reopen";
const INPUT_PROBE: &str = include_str!("input_reload.mjs");

fn input_phase(case: &str) -> bool {
    matches!(case, INPUT_RETIRE | INPUT_REOPEN)
}

mod host;
mod loader;
mod observer;
mod pixels;
include!(concat!(env!("OUT_DIR"), "/real_renderer_module.rs"));
include!(concat!(env!("OUT_DIR"), "/redaction_module.rs"));

mod bigpicture {
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) mod quick_access {
        include!(concat!(env!("OUT_DIR"), "/framegen_status_module.rs"));
    }

    pub(crate) mod system {
        include!(concat!(env!("OUT_DIR"), "/process_guard_module.rs"));
    }

    pub(crate) mod steam_skin_switch {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub(crate) enum ActiveSkin {
            #[default]
            AuroraDefault,
        }
    }

    pub(crate) mod collections {
        pub(crate) fn upsert_local_shelf_collection(
            _owner: u64,
            _name: &str,
            _appids: &[u32],
        ) -> std::result::Result<(String, usize), &'static str> {
            Err("collections unavailable in offline host check")
        }
    }

    pub(crate) mod qa_state {
        pub(crate) fn qa_state_target() -> Option<std::path::PathBuf> { None }
        pub(crate) struct QaDeckyLease;
        impl QaDeckyLease {
            pub(crate) fn begin(_view_token: u64, _plugin_name: &str) -> Option<Self> { None }
            pub(crate) fn publish_qa_decky_focus_update(&self, _text: Option<&str>, _tab: Option<&str>) {}
        }
    }
}

mod theme_bridge {
    use crate::bigpicture::steam_skin_switch::ActiveSkin;

    pub(crate) struct DeckyVisualPrefs;

    impl DeckyVisualPrefs {
        pub(crate) fn from_active_skin(
            _skin: ActiveSkin,
            _reduced_motion: bool,
            _high_contrast: bool,
            _scale_pct: u16,
        ) -> Self {
            Self
        }

        pub(crate) fn render_css_variables(&self) -> String {
            String::new()
        }
    }
}

mod native_modal {
    use super::services::FilePickerRequest;
    use tokio::sync::oneshot;

    pub(crate) const LIVE_THEME_CTX_KEY: &str = "aurora_decky_live_theme_css";
    pub(crate) const LIVE_LOCK_CTX_KEY: &str = "aurora_decky_live_lock_screen";
    pub(crate) const LOCK_SCREEN_CTX_KEY: &str = "aurora_lock_screen_active";
    pub(crate) const HUB_CTX_KEY: &str = "aurora_decky_native_modal_hub";

    // Match the production FilePicker constructor without importing its
    // filesystem worker. This isolated checker never acquires a picker
    // snapshot or a selection, and the modal hub still refuses all requests.
    #[derive(Default)]
    pub(crate) struct PickerLoad;

    pub(crate) enum NativeModalKind {
        FilePicker {
            plugin_name: String,
            req: FilePickerRequest,
            picker: PickerLoad,
        },
        CollectionSync {
            plugin_name: String,
            name: String,
            appid_count: usize,
        },
        CollectionRemove {
            plugin_name: String,
            name: String,
            appid_count: usize,
            delete_collection: bool,
        },
        CustomArtwork {
            plugin_name: String,
            appid: u32,
            slot: String,
            clear: bool,
        },
        DeckyBackendCall {
            plugin_name: String,
            route: String,
            args_preview: String,
        },
        PluginInstallPrompt {
            plugin_name: String,
            artifact: String,
            version: String,
            hash: String,
            install_type: super::loader::standard::InstallType,
            origin_matched: bool,
            during_rpc: bool,
            deadline: tokio::time::Instant,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum NativeModalOutcome {
        FilePicked { path: String, realpath: String },
        Confirmed,
        Cancelled,
    }

    #[derive(Clone, Default)]
    pub(crate) struct NativeModalHub;

    impl NativeModalHub {
        pub(crate) fn request(
            &self,
            _view_token: u64,
            _kind: NativeModalKind,
        ) -> Option<oneshot::Receiver<NativeModalOutcome>> {
            None
        }

        // This offline fixture never owns a native modal or a live view.
        pub(crate) fn bind_view(&self, _view_token: u64) -> bool {
            false
        }

        pub(crate) fn retire_for_view(&self, _view_token: u64) {}

        pub(crate) fn confirm_current_view(
            &self,
            _view_token: u64,
        ) -> Option<oneshot::Receiver<NativeModalOutcome>> {
            None
        }

        pub(crate) fn cancel_for_view(&self, _view_token: u64) {}

        pub(crate) fn set_status_toast(&self, _msg: &'static str) {}
    }

    // Run this check in the standalone binary (its Cargo target has
    // test=false), before any of the existing end-to-end cases. Neither a
    // synthetic service request nor a constructor with the current production
    // shape must acquire an offline native file picker or a reply receiver.
    pub(super) fn verify_fixture_picker_contract() -> super::Result<()> {
        use super::services::{ServiceError, parse_host_action};
        let path = "/synthetic-only/never-open";
        if !matches!(
            parse_host_action("open_file_picker", &serde_json::json!({ "start_path": path })),
            Err(ServiceError::Unsupported)
        ) {
            return Err("offline file picker service accepted");
        }
        let hub = NativeModalHub::default();
        if hub.bind_view(1) || hub.confirm_current_view(1).is_some() {
            return Err("offline file picker acquired native view");
        }
        hub.retire_for_view(1);
        if hub.confirm_current_view(1).is_some() {
            return Err("offline file picker retained retired view");
        }
        let kind = NativeModalKind::FilePicker {
            plugin_name: super::NAME.to_owned(),
            req: FilePickerRequest { start_path: path.to_owned() },
            picker: Default::default(),
        };
        if hub.request(1, kind).is_some() {
            return Err("offline file picker acquired native modal");
        }
        Ok(())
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
        Disconnected,
    }

    pub(crate) enum BridgeCommand {
        Open { id: u64, url: String },
        Send { id: u64, data: String },
        Close { id: u64 },
        Decide { allow: bool },
        Remember,
        UpdateRuntime { runtime: Option<Value>, game: Option<Value> },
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

        pub(crate) fn forces_read_only(&self) -> bool {
            false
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

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum LoopbackScheme {
        Http,
        Ws,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct LoopbackTarget {
        pub(crate) scheme: LoopbackScheme,
        pub(crate) host: String,
        pub(crate) port: u16,
        pub(crate) path: String,
    }

    pub(crate) fn parse_loopback_target(
        _raw_url: &str,
    ) -> std::result::Result<LoopbackTarget, &'static str> {
        Err("loopback disabled in offline host check")
    }

    #[derive(Clone, Debug)]
    pub(crate) struct LoopbackHttpRequest {
        pub(crate) url: String,
        pub(crate) method: String,
        pub(crate) headers: Vec<(String, String)>,
        pub(crate) body: Option<String>,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct LoopbackHttpResponse {
        pub(crate) status: u16,
        pub(crate) status_text: String,
        pub(crate) headers: Vec<(String, String)>,
        pub(crate) body: String,
    }

    #[derive(Clone, Copy, Debug)]
    pub(crate) struct LoopbackHttpError;

    impl LoopbackHttpError {
        pub(crate) fn redacted_code(self) -> &'static str {
            "blocked"
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct HttpStreamKey {
        pub(crate) stream_id: u64,
        instance: u64,
        generation: u64,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum LoopbackStreamEvent {
        Chunk { key: HttpStreamKey, data: String },
        Closed { key: HttpStreamKey, error: Option<String> },
        OpenFailed { key: HttpStreamKey },
    }

    #[derive(Default)]
    pub(crate) struct LoopbackHttpStreams;

    impl LoopbackHttpStreams {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) async fn execute_oneshot_for_plugin(
            _plugin_name: &str,
            _req: &LoopbackHttpRequest,
        ) -> std::result::Result<LoopbackHttpResponse, LoopbackHttpError> {
            Err(LoopbackHttpError)
        }

        pub(crate) fn spawn_open_stream(
            &mut self,
            _plugin_name: &str,
            _stream_id: u64,
            _generation: u64,
            _req: LoopbackHttpRequest,
            _tx: mpsc::Sender<LoopbackStreamEvent>,
        ) -> std::result::Result<
            tokio::sync::oneshot::Receiver<std::result::Result<LoopbackHttpResponse, LoopbackHttpError>>,
            LoopbackHttpError,
        > {
            Err(LoopbackHttpError)
        }

        pub(crate) fn take_event(
            &mut self,
            _event: LoopbackStreamEvent,
            _generation: u64,
        ) -> Option<LoopbackStreamEvent> {
            // Every open is denied in the offline host check, so no live key can own an event.
            None
        }

        pub(crate) fn close_stream(&mut self, _stream_id: u64) -> bool {
            false
        }

        pub(crate) fn close_all(&mut self) {}
    }
}

mod context {
    use serde_json::Value;

    pub(crate) fn publish_power_review(_data: &mut Value, _name: &str, _available: bool) {}
}

mod inventory {
    include!(concat!(env!("OUT_DIR"), "/metadata.rs"));

    // One shared fixture-only Inventory, not a real filesystem scan.
    pub(crate) use crate::loader::FixtureInventory as Inventory;
}

// The standalone host check never writes the product's grant store. Persistent
// permissions (K06/K07) are covered by the product tests; here the runtime sees
// the same API with permanent grants unavailable, and owner is passed as None.
mod grants {
    use super::inventory::Plugin;
    use serde_json::Value;

    #[derive(Clone, Debug)]
    pub(crate) struct Scope;

    /// The host check passes owner=None, so local policy reads can never be
    /// issued here. Keep the production runtime/loader types compiling, but
    /// never enable the verified local read fast path in this fixture.
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct ConsentMode;

    impl ConsentMode {
        pub(crate) fn policy_reads(self) -> bool {
            false
        }

        /// This standalone fixture has no owner, no Loader session and no
        /// document-token bridge: it always stays on the strict legacy model.
        pub(crate) fn strict_consent(self) -> bool {
            true
        }
    }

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
            _args: &[Value],
        ) -> bool {
            false
        }
        pub(crate) fn revalidate(&self) -> bool {
            false
        }
    }

    /// Same API, permanently unavailable: this isolated checker has no owner
    /// and never mints an automatic local-action permit.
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
            _args: &[Value],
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

    pub(crate) fn audited_npu_write(_name: &str, _method: &str, _args: &[Value]) -> bool {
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
        pub(crate) fn is_plugin_session_trusted(
            &self,
            _scope: &Scope,
            _plugin: &Plugin,
            _fingerprint: &str,
            _api: u32,
        ) -> bool {
            false
        }
        pub(crate) fn approve_plugin_session(
            &mut self,
            _scope: &Scope,
            _plugin: &Plugin,
            _fingerprint: &str,
            _api: u32,
        ) -> bool {
            false
        }
        pub(crate) fn clear(&mut self) {}
    }

    impl Scope {
        pub(crate) fn allowed(&self, _method: &str, _args: &[Value]) -> bool {
            false
        }
        pub(crate) fn session_eligible(&self, _method: &str, _args: &[Value]) -> bool {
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
        pub(crate) fn policy_epoch(&self) -> Option<Option<u64>> {
            None
        }
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn local_read_permit(
            &self,
            _owner: u64,
            _plugin: &Plugin,
            _bundle: std::sync::Arc<super::bundle::Bundle>,
            _epoch: Option<u64>,
            _generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
            _expected_generation: u64,
            _until: std::time::Instant,
            _method: &str,
            _args: &[Value],
        ) -> Option<LocalReadPermit> {
            None
        }
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn local_action_permit(
            &self,
            _owner: u64,
            _plugin: &Plugin,
            _bundle: std::sync::Arc<super::bundle::Bundle>,
            _epoch: Option<u64>,
            _generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
            _expected_generation: u64,
            _context_generation: u64,
            _running_appid: Option<u64>,
            _viewed_appid: Option<u64>,
            _until: std::time::Instant,
            _method: &str,
            _args: &[Value],
        ) -> Option<LocalActionPermit> {
            None
        }
        /// The isolated checker has no verified owner, so the default LSFG
        /// per-game snapshot capability is never eligible here.
        pub(crate) fn lsfg_panel_snapshot_eligible(
            &self,
            _owner: u64,
            _plugin: &Plugin,
            _args: &[Value],
            _game: Option<u32>,
        ) -> bool {
            false
        }
        /// The checker has no verified bundle fingerprint anchor.
        pub(crate) fn code_matches(&self, _code: &str) -> bool {
            false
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
    use super::{INPUT_PROBE, NAME, PROBE, input_phase, inventory::Plugin};
    use std::sync::atomic::{AtomicBool, Ordering};

    // exercise() selects exactly one of two compiled-in modules before
    // starting the real runtime. The harness is serial, as is loader::reset.
    static INPUT_SELECTED: AtomicBool = AtomicBool::new(false);

    pub(super) fn select(case: &str) {
        INPUT_SELECTED.store(input_phase(case), Ordering::SeqCst);
    }
    pub(super) struct Bundle {
        pub source: String,
        pub sha256: String,
    }
    pub(super) fn load(plugin: &Plugin) -> Result<Bundle, ()> {
        if plugin.name != NAME {
            return Err(());
        }
        Ok(Bundle {
            source: (if INPUT_SELECTED.load(Ordering::SeqCst) { INPUT_PROBE } else { PROBE }).into(),
            sha256: String::new(),
        })
    }
    impl Bundle {
        // The isolated checker never measures an installed file or grants a writer.
        pub(super) fn file_sha256(&self, _parts: &[&str]) -> Option<String> { None }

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

    pub(crate) mod tech {
        use serde_json::Value;

        pub(crate) fn is_plugin(name: &str) -> bool { name.trim().eq_ignore_ascii_case("Tech Collections") }

        pub(crate) struct ViewLease;

        impl ViewLease {
            pub(crate) fn bind(_info: &Value, _owner: Option<u64>, _plugin: &str) -> Self {
                Self
            }

            pub(crate) fn revoke(&mut self) {}
            pub(crate) fn cancel_native(&self, _id: Option<u64>) {}
            pub(crate) fn expire_native(&self) {}
            pub(crate) fn native_context_transition<T>(&self, advance: impl FnOnce() -> Option<T>) -> Option<T> {
                advance()
            }

            pub(crate) fn stage_native(
                &self, _info: &Value, _method: &str, _args: &Value, _request: u64,
                _generation: u64, _owner: Option<u64>, _version: Option<&str>,
            ) -> Option<tokio::sync::oneshot::Receiver<Value>> { None }
        }
    }

    #[derive(Clone, Debug, Default)]
    pub struct FilePickerRequest {
        pub start_path: String,
    }

    #[derive(Clone, Debug, Default)]
    pub struct CustomArtworkRequest {
        pub appid: u32,
        pub asset_type: u8,
        pub slot: &'static str,
        pub ext: &'static str,
        pub bytes: Vec<u8>,
    }

    #[derive(Clone, Debug)]
    pub enum HostServiceAction {
        OpenFilePicker(FilePickerRequest),
        RunGame { appid: u32 },
        NavigateExternalUrl { url: String },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ServiceError {
        ForbiddenTarget,
        Unsupported,
    }

    pub fn parse_host_action(
        _method: &str,
        _args: &Value,
    ) -> std::result::Result<HostServiceAction, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn parse_set_custom_artwork_args(
        _args: &Value,
    ) -> std::result::Result<CustomArtworkRequest, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn parse_clear_custom_artwork_args(
        _args: &Value,
    ) -> std::result::Result<(u32, u8, &'static str), ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn save_custom_artwork(
        _req: &CustomArtworkRequest,
    ) -> std::result::Result<String, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn clear_custom_artwork(
        _appid: u32,
        _asset_type: u8,
    ) -> std::result::Result<bool, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn prune_local_collection_members(
        _owner: u64,
        _name: &str,
        _keep_appids: &[u32],
    ) -> std::result::Result<usize, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn remove_apps_from_local_collection(
        _owner: u64,
        _name: &str,
        _remove_appids: &[u32],
    ) -> std::result::Result<(String, usize), ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn delete_local_collection(
        _owner: u64,
        _name: &str,
    ) -> std::result::Result<bool, ServiceError> {
        Err(ServiceError::Unsupported)
    }

    pub fn extend(info: &mut Value) {
        info["apps"] = json!([]);
    }
    pub fn answer(_: &Value, _: &str, _: &Value) -> Option<Value> {
        CALLS.fetch_add(1, Ordering::SeqCst);
        None
    }
}
mod renderer {
    // Preserve both real channels. Observe the join result that runtime::run_with_hooks
    // otherwise discards to check the bridge really completed its lifecycle.
    pub(super) use super::real_renderer::{
        Event, PaintFrame, http_stream_chunk_command, http_stream_close_command, live_state_update_command,
    };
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
    loader::verify_fixture_inventory_contract()?;
    native_modal::verify_fixture_picker_contract()?;
    observer::verify()?;
    let mut stale = None;
    let mut cases = Vec::new();
    for case in [CLOSED, NORMAL, CALL, SERVICE, CANCEL, INPUT_RELOAD] {
        eprintln!("running-case={case}");
        let from = Instant::now();
        let ((mut trace, old), timing) = bounded(
            if case == INPUT_RELOAD { 48 } else { 24 },
            "controller watchdog",
            async {
                if case == INPUT_RELOAD {
                    host::input_reload().await
                } else {
                    host::exercise(case, stale.take(), png).await
                }
            },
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
