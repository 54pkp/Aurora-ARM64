//! Standards-compliant `@decky/api` v3.x & Decky Frontend Lib (DFL) bridge contract.
//!
//! Provides a universal, zero-hardcoding host contract for arbitrary third-party
//! Decky Loader v3.x plugins:
//! - [`DeckyApiCapability`]: typed surface covering `CallableRpc`,
//!   `EventBusSubscription`, `DeckyToastRequest`, `DeckyRouterCommand`, and
//!   `DeckyRuntimeStoresSnapshot`.
//! - [`DeckyPluginCompatibilityReport`]: metadata-driven `plugin.json`
//!   classification (`StandardV3`, `LegacyV0Fallback`, `RequiresRootFlag`,
//!   `ReadOnlyRestricted`) with a strict read-only safety guard for
//!   `odin3-npu-power` / `Odin3 NPU Power`.
//! - [`DeckyEventHub`]: multi-plugin event bus with fan-out dispatch and
//!   automatic leak-free cleanup (`unsubscribe_all_for_plugin`) on plugin close
//!   or crash.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Default RPC call timeout in milliseconds matching Decky Loader's host bridge.
pub(crate) const DEFAULT_RPC_TIMEOUT_MS: u64 = 10_000;
/// Minimum permitted RPC timeout in milliseconds.
pub(crate) const MIN_RPC_TIMEOUT_MS: u64 = 100;
/// Maximum permitted RPC timeout in milliseconds.
pub(crate) const MAX_RPC_TIMEOUT_MS: u64 = 60_000;
/// Maximum positional arguments accepted in a single `CallableRpc`.
pub(crate) const MAX_RPC_ARGS: usize = 32;
/// Maximum serialized byte size of an RPC envelope payload.
pub(crate) const MAX_RPC_PAYLOAD_BYTES: usize = 256 * 1024;

/// Default toast display duration in milliseconds.
pub(crate) const DEFAULT_TOAST_DURATION_MS: u64 = 4_000;
/// Minimum toast display duration in milliseconds.
pub(crate) const MIN_TOAST_DURATION_MS: u64 = 1_000;
/// Maximum toast display duration in milliseconds.
pub(crate) const MAX_TOAST_DURATION_MS: u64 = 15_000;
/// Maximum toast title length in Unicode scalar values.
pub(crate) const MAX_TOAST_TITLE_CHARS: usize = 120;
/// Maximum toast body length in Unicode scalar values.
pub(crate) const MAX_TOAST_BODY_CHARS: usize = 512;

/// Maximum URL length accepted by [`DeckyRouterCommand::NavigateToExternalWeb`].
pub(crate) const MAX_ROUTER_URL_LEN: usize = 2_048;
/// Maximum internal route length accepted by [`DeckyRouterCommand::Navigate`].
pub(crate) const MAX_ROUTER_ROUTE_LEN: usize = 512;

/// Maximum concurrent event subscriptions owned by a single plugin.
pub(crate) const MAX_SUBSCRIPTIONS_PER_PLUGIN: usize = 64;
/// Maximum total concurrent event subscriptions across all plugins.
pub(crate) const MAX_TOTAL_SUBSCRIPTIONS: usize = 1_024;

/// Standard Decky WebSocket frame type for plugin RPC calls (`MessageType.CALL = 0`).
pub(crate) const DECKY_WS_CALL_TYPE: u8 = 0;
/// Standard Decky WebSocket route for plugin backend calls.
pub(crate) const DECKY_WS_PLUGIN_CALL_ROUTE: &str = "plugin_call";

/// Forbidden NPU mutation RPC methods (must never write to `/run/vela-npu/power/`).
const FORBIDDEN_NPU_MUTATION_METHODS: &[&str] = &[
    "set_npu_power_mode",
    "set_npu_profile",
    "set_vela_service_enabled",
];

/// Sensitive substrings redacted from privacy-safe toast notifications and snapshots.
const SENSITIVE_PATTERNS: &[&str] = &[
    "bearer ",
    "token:",
    "password:",
    "passwd:",
    "refresh_token",
    "access_token",
    "authorization:",
    "api_key:",
    "apikey:",
    "sessionid:",
    "steamloginsecure",
];

/// Unified capability surface exposed by Aurora's Decky v3.x frontend bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "capability", content = "payload", rename_all = "snake_case")]
pub(crate) enum DeckyApiCapability {
    CallableRpc(CallableRpc),
    EventBusSubscription(EventBusSubscription),
    Toast(DeckyToastRequest),
    Router(DeckyRouterCommand),
    RuntimeStoresSnapshot(DeckyRuntimeStoresSnapshot),
}

impl DeckyApiCapability {
    /// Returns the canonical `@decky/api` capability identifier.
    pub(crate) const fn capability_name(&self) -> &'static str {
        match self {
            Self::CallableRpc(_) => "callable_rpc",
            Self::EventBusSubscription(_) => "event_bus_subscription",
            Self::Toast(_) => "toast",
            Self::Router(_) => "router",
            Self::RuntimeStoresSnapshot(_) => "runtime_stores_snapshot",
        }
    }

    /// Whether this capability is strictly passive / non-mutating on the host.
    pub(crate) const fn is_passive_read(&self) -> bool {
        matches!(
            self,
            Self::RuntimeStoresSnapshot(_) | Self::EventBusSubscription(_)
        )
    }
}

/// Validation errors for [`CallableRpc`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RpcValidationError {
    InvalidPluginName,
    InvalidMethodName,
    TooManyArgs { count: usize, max: usize },
    InvalidTimeoutMs(u64),
    PayloadTooLarge { bytes: usize, max: usize },
    ReadOnlyViolation { plugin_name: String, method: String },
    SerializationFailed(String),
}

impl fmt::Display for RpcValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPluginName => write!(f, "invalid plugin name"),
            Self::InvalidMethodName => write!(f, "invalid RPC method name"),
            Self::TooManyArgs { count, max } => {
                write!(f, "too many RPC arguments ({count} > {max})")
            }
            Self::InvalidTimeoutMs(ms) => write!(f, "invalid RPC timeout_ms ({ms})"),
            Self::PayloadTooLarge { bytes, max } => {
                write!(f, "RPC payload too large ({bytes} > {max} bytes)")
            }
            Self::ReadOnlyViolation {
                plugin_name,
                method,
            } => write!(
                f,
                "plugin `{plugin_name}` is read-only restricted; RPC `{method}` is denied"
            ),
            Self::SerializationFailed(err) => write!(f, "RPC serialization failed: {err}"),
        }
    }
}

impl std::error::Error for RpcValidationError {}

/// Standard `@decky/api` `callable(method)(...args)` RPC request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CallableRpc {
    pub plugin_name: String,
    pub method: String,
    #[serde(default)]
    pub args: Vec<Value>,
    #[serde(default = "default_rpc_timeout_ms")]
    pub timeout_ms: u64,
}

const fn default_rpc_timeout_ms() -> u64 {
    DEFAULT_RPC_TIMEOUT_MS
}

/// Wire-level Decky Loader v3.x WebSocket RPC call envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RpcEnvelope {
    #[serde(rename = "type")]
    pub msg_type: u8,
    pub id: u64,
    pub route: String,
    pub data: RpcEnvelopeData,
}

/// Inner payload of [`RpcEnvelope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct RpcEnvelopeData {
    pub plugin: String,
    pub method: String,
    pub args: Vec<Value>,
    pub timeout_ms: u64,
}

impl CallableRpc {
    /// Creates a new [`CallableRpc`] with [`DEFAULT_RPC_TIMEOUT_MS`].
    pub(crate) fn new(
        plugin_name: impl Into<String>,
        method: impl Into<String>,
        args: Vec<Value>,
    ) -> Self {
        Self {
            plugin_name: plugin_name.into(),
            method: method.into(),
            args,
            timeout_ms: DEFAULT_RPC_TIMEOUT_MS,
        }
    }

    /// Sets an explicit timeout in milliseconds.
    pub(crate) fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    /// Validates structural bounds and the built-in NPU read-only safety guard.
    pub(crate) fn validate(&self) -> Result<(), RpcValidationError> {
        if !is_valid_identifier_label(&self.plugin_name, 192) {
            return Err(RpcValidationError::InvalidPluginName);
        }
        if !is_valid_rpc_method(&self.method) {
            return Err(RpcValidationError::InvalidMethodName);
        }
        if self.args.len() > MAX_RPC_ARGS {
            return Err(RpcValidationError::TooManyArgs {
                count: self.args.len(),
                max: MAX_RPC_ARGS,
            });
        }
        if !(MIN_RPC_TIMEOUT_MS..=MAX_RPC_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(RpcValidationError::InvalidTimeoutMs(self.timeout_ms));
        }
        if !is_npu_safe_rpc(&self.plugin_name, &self.method, &self.args) {
            return Err(RpcValidationError::ReadOnlyViolation {
                plugin_name: self.plugin_name.clone(),
                method: self.method.clone(),
            });
        }
        Ok(())
    }

    /// Builds a validated Decky v3.x WebSocket RPC envelope.
    pub(crate) fn to_envelope(&self, call_id: u64) -> Result<RpcEnvelope, RpcValidationError> {
        self.validate()?;
        let envelope = RpcEnvelope {
            msg_type: DECKY_WS_CALL_TYPE,
            id: call_id,
            route: DECKY_WS_PLUGIN_CALL_ROUTE.to_owned(),
            data: RpcEnvelopeData {
                plugin: self.plugin_name.clone(),
                method: self.method.clone(),
                args: self.args.clone(),
                timeout_ms: self.timeout_ms,
            },
        };
        let encoded = serde_json::to_vec(&envelope)
            .map_err(|e| RpcValidationError::SerializationFailed(e.to_string()))?;
        if encoded.len() > MAX_RPC_PAYLOAD_BYTES {
            return Err(RpcValidationError::PayloadTooLarge {
                bytes: encoded.len(),
                max: MAX_RPC_PAYLOAD_BYTES,
            });
        }
        Ok(envelope)
    }

    /// Serializes this RPC call into a validated Decky v3.x JSON wire string.
    pub(crate) fn to_json_envelope(&self, call_id: u64) -> Result<String, RpcValidationError> {
        let envelope = self.to_envelope(call_id)?;
        serde_json::to_string(&envelope)
            .map_err(|e| RpcValidationError::SerializationFailed(e.to_string()))
    }
}

/// Active subscription handle registered with [`DeckyEventHub`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EventBusSubscription {
    pub plugin_name: String,
    pub event_name: String,
    pub listener_id: u64,
}

/// Standard `@decky/api` `toaster.toast(...)` notification request.
///
/// Aurora enforces that plugin toasts are strictly privacy-safe (sensitive
/// tokens/credentials are redacted, control/bidi characters are stripped) and
/// non-focus-stealing so in-game gamepad focus is never interrupted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeckyToastRequest {
    pub title: String,
    pub body: String,
    #[serde(default = "default_toast_duration_ms")]
    pub duration_ms: u64,
    #[serde(default)]
    pub critical: bool,
    #[serde(default)]
    pub sound: bool,
}

const fn default_toast_duration_ms() -> u64 {
    DEFAULT_TOAST_DURATION_MS
}

impl DeckyToastRequest {
    /// Creates a new toast request with default duration and non-critical flags.
    pub(crate) fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            duration_ms: DEFAULT_TOAST_DURATION_MS,
            critical: false,
            sound: false,
        }
    }

    /// Decky plugin toasts are always non-focus-stealing in Aurora.
    pub(crate) const fn steals_focus(&self) -> bool {
        false
    }

    /// Returns a privacy-safe, length-bounded, duration-clamped copy of this toast.
    pub(crate) fn sanitize(&self) -> Self {
        Self {
            title: sanitize_toast_text(&self.title, MAX_TOAST_TITLE_CHARS),
            body: sanitize_toast_text(&self.body, MAX_TOAST_BODY_CHARS),
            duration_ms: self
                .duration_ms
                .clamp(MIN_TOAST_DURATION_MS, MAX_TOAST_DURATION_MS),
            critical: self.critical,
            sound: self.sound,
        }
    }
}

/// Validation errors for [`DeckyRouterCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouterValidationError {
    EmptyTarget,
    TargetTooLong { len: usize, max: usize },
    ControlCharactersNotAllowed,
    InvalidInternalRoute,
    PathTraversalNotAllowed,
    DisallowedScheme(String),
    MissingOrInvalidHost,
}

impl fmt::Display for RouterValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTarget => write!(f, "router target must not be empty"),
            Self::TargetTooLong { len, max } => {
                write!(f, "router target too long ({len} > {max} bytes)")
            }
            Self::ControlCharactersNotAllowed => {
                write!(f, "router target must not contain control characters")
            }
            Self::InvalidInternalRoute => {
                write!(f, "internal DFL route must start with `/`")
            }
            Self::PathTraversalNotAllowed => {
                write!(f, "router target must not contain path traversal segments")
            }
            Self::DisallowedScheme(scheme) => {
                write!(f, "disallowed URL scheme `{scheme}`")
            }
            Self::MissingOrInvalidHost => {
                write!(f, "external URL must specify a valid host")
            }
        }
    }
}

impl std::error::Error for RouterValidationError {}

/// Standard `@decky/api` `Router` commands bridged to Aurora Big Picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", content = "target", rename_all = "snake_case")]
pub(crate) enum DeckyRouterCommand {
    CloseSideMenus,
    Navigate(String),
    NavigateToExternalWeb(String),
}

impl DeckyRouterCommand {
    /// Constructs a validated internal route navigation command.
    pub(crate) fn navigate(route: impl Into<String>) -> Result<Self, RouterValidationError> {
        let cmd = Self::Navigate(route.into());
        cmd.validate()?;
        Ok(cmd)
    }

    /// Constructs a validated external web navigation command.
    pub(crate) fn navigate_to_external_web(
        url: impl Into<String>,
    ) -> Result<Self, RouterValidationError> {
        let cmd = Self::NavigateToExternalWeb(url.into());
        cmd.validate()?;
        Ok(cmd)
    }

    /// Strictly validates router commands against `javascript:`, `file:`,
    /// `data:`, control characters, and path traversal injection.
    pub(crate) fn validate(&self) -> Result<(), RouterValidationError> {
        match self {
            Self::CloseSideMenus => Ok(()),
            Self::Navigate(route) => validate_internal_route(route),
            Self::NavigateToExternalWeb(url) => validate_external_web_url(url),
        }
    }
}

/// Summary of an active running application exposed via DFL runtime stores.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct RunningAppInfo {
    pub appid: u32,
    pub display_name: String,
    #[serde(default)]
    pub is_non_steam: bool,
    #[serde(default = "default_true")]
    pub running: bool,
}

const fn default_true() -> bool {
    true
}

/// Read-only snapshot of standard Decky/DFL runtime stores (`Router.MainRunningApp`,
/// `Router.RunningApps`, `loginStore`, `connectionStore`, `LocalizationManager`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct DeckyRuntimeStoresSnapshot {
    pub main_running_app: Option<RunningAppInfo>,
    #[serde(default)]
    pub running_apps: Vec<RunningAppInfo>,
    #[serde(default)]
    pub login_account_name: String,
    #[serde(default)]
    pub network_connected: bool,
    #[serde(default)]
    pub locale: String,
}

impl DeckyRuntimeStoresSnapshot {
    /// Returns a privacy-safe copy with control characters stripped and fallback locale.
    pub(crate) fn sanitize(&self) -> Self {
        let sanitize_app = |app: &RunningAppInfo| RunningAppInfo {
            appid: app.appid,
            display_name: sanitize_toast_text(&app.display_name, 192),
            is_non_steam: app.is_non_steam,
            running: app.running,
        };
        let locale = strip_unsafe_chars(self.locale.trim());
        Self {
            main_running_app: self.main_running_app.as_ref().map(sanitize_app),
            running_apps: self.running_apps.iter().map(sanitize_app).collect(),
            login_account_name: sanitize_toast_text(&self.login_account_name, 128),
            network_connected: self.network_connected,
            locale: if locale.is_empty() {
                "en".to_owned()
            } else {
                locale
            },
        }
    }
}

/// Optional `publish` block inside a Decky `plugin.json` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct PluginPublishMetadata {
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
}

/// Parsed representation of a standard Decky Loader `plugin.json` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct PluginManifest {
    pub name: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub api_version: Option<u32>,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub publish: Option<PluginPublishMetadata>,
}

/// Universal compatibility classification for any Decky plugin's `plugin.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PluginCompatibilityTier {
    /// Standard Decky Loader v3.x `@decky/api` plugin (`api_version >= 1`, no root flag).
    StandardV3,
    /// Legacy Decky frontend plugin without `api_version` or with `api_version == 0`.
    LegacyV0Fallback,
    /// Plugin declares `"root"` in `flags` and requires elevated loader permission.
    RequiresRootFlag,
    /// Strictly read-only plugin (e.g., manifest `read_only` flag or `odin3-npu-power` guard).
    ReadOnlyRestricted,
}

/// Metadata-driven compatibility assessment for any third-party Decky plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeckyPluginCompatibilityReport {
    pub plugin_name: String,
    pub author: Option<String>,
    pub api_version: Option<u32>,
    pub tier: PluginCompatibilityTier,
    pub requires_root: bool,
    pub read_only_only: bool,
    pub legacy_fallback: bool,
    pub has_publish_metadata: bool,
    pub publish_tags: Vec<String>,
    pub flags: Vec<String>,
    pub warnings: Vec<String>,
}

impl DeckyPluginCompatibilityReport {
    /// Parses a `plugin.json` document and evaluates its compatibility tier.
    pub(crate) fn from_plugin_json(json: &str) -> Result<Self, serde_json::Error> {
        let manifest: PluginManifest = serde_json::from_str(json)?;
        Ok(Self::evaluate(&manifest))
    }

    /// Evaluates a parsed [`PluginManifest`] without hardcoding third-party plugin behavior.
    ///
    /// Safety invariant: `odin3-npu-power` / `Odin3 NPU Power` is always classified as
    /// [`PluginCompatibilityTier::ReadOnlyRestricted`] regardless of declared flags.
    pub(crate) fn evaluate(manifest: &PluginManifest) -> Self {
        let normalized_flags: Vec<String> = manifest
            .flags
            .iter()
            .map(|f| f.trim().to_ascii_lowercase())
            .filter(|f| !f.is_empty())
            .collect();

        let requires_root = normalized_flags.iter().any(|f| f == "root");
        let manifest_read_only = normalized_flags
            .iter()
            .any(|f| matches!(f.as_str(), "read_only" | "readonly" | "read-only"));
        let npu_guarded = is_odin3_npu_power_manifest(manifest);
        let read_only_only = manifest_read_only || npu_guarded;
        let legacy_fallback = manifest.api_version.unwrap_or(0) == 0;

        let mut warnings = Vec::new();
        if !is_valid_identifier_label(&manifest.name, 192) {
            warnings.push("manifest name is empty or contains unsafe control characters".to_owned());
        }
        if npu_guarded {
            warnings.push(
                "Odin3 NPU Power is strictly read-only in Aurora; writes to /run/vela-npu/power/ are blocked"
                    .to_owned(),
            );
        }
        if requires_root && !read_only_only {
            warnings.push("plugin requests the Decky `root` flag".to_owned());
        }
        if legacy_fallback {
            warnings.push(
                "plugin omits `api_version` or declares `api_version: 0`; using LegacyV0Fallback"
                    .to_owned(),
            );
        }
        if let Some(v) = manifest.api_version {
            if v > 1 {
                warnings.push(format!(
                    "plugin targets newer Decky api_version {v}; forward-compatibility best effort"
                ));
            }
        }

        let tier = if read_only_only {
            PluginCompatibilityTier::ReadOnlyRestricted
        } else if requires_root {
            PluginCompatibilityTier::RequiresRootFlag
        } else if !legacy_fallback {
            PluginCompatibilityTier::StandardV3
        } else {
            PluginCompatibilityTier::LegacyV0Fallback
        };

        let publish_tags = manifest
            .publish
            .as_ref()
            .map(|p| p.tags.clone())
            .unwrap_or_default();

        Self {
            plugin_name: manifest.name.clone(),
            author: manifest
                .author
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            api_version: manifest.api_version,
            tier,
            requires_root,
            read_only_only,
            legacy_fallback,
            has_publish_metadata: manifest.publish.is_some(),
            publish_tags,
            flags: normalized_flags,
            warnings,
        }
    }

    /// Checks whether a [`CallableRpc`] is permitted under this plugin's compatibility policy.
    pub(crate) fn allows_rpc(&self, rpc: &CallableRpc) -> bool {
        if rpc.validate().is_err() {
            return false;
        }
        if self.tier == PluginCompatibilityTier::ReadOnlyRestricted {
            if is_odin3_npu_power_name(&self.plugin_name)
                || is_odin3_npu_power_name(&rpc.plugin_name)
            {
                return rpc.method == "get_npu_status" && rpc.args.is_empty();
            }
            let lower = rpc.method.to_ascii_lowercase();
            if lower.starts_with("set_")
                || lower.starts_with("write_")
                || lower.starts_with("delete_")
                || lower.starts_with("update_")
                || lower.starts_with("exec_")
            {
                return false;
            }
        }
        true
    }
}

/// Errors returned by [`DeckyEventHub::subscribe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EventHubError {
    InvalidPluginName,
    InvalidEventName,
    PluginSubscriptionLimitReached {
        plugin_name: String,
        max: usize,
    },
    GlobalSubscriptionLimitReached {
        max: usize,
    },
}

impl fmt::Display for EventHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPluginName => write!(f, "invalid plugin name"),
            Self::InvalidEventName => write!(f, "invalid event name"),
            Self::PluginSubscriptionLimitReached { plugin_name, max } => write!(
                f,
                "plugin `{plugin_name}` reached max event subscriptions ({max})"
            ),
            Self::GlobalSubscriptionLimitReached { max } => {
                write!(f, "global event hub subscription limit reached ({max})")
            }
        }
    }
}

impl std::error::Error for EventHubError {}

/// Single fan-out delivery emitted by [`DeckyEventHub::dispatch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct DispatchedEvent {
    pub plugin_name: String,
    pub listener_id: u64,
    pub event_name: String,
    pub payload: Value,
}

/// Multi-plugin `@decky/api` event bus with fan-out dispatch and automatic
/// leak-free cleanup on plugin drawer close or crash.
#[derive(Debug, Default)]
pub(crate) struct DeckyEventHub {
    next_listener_id: u64,
    listeners: BTreeMap<u64, EventBusSubscription>,
    by_event: BTreeMap<String, BTreeSet<u64>>,
    by_plugin: BTreeMap<String, BTreeSet<u64>>,
}

impl DeckyEventHub {
    /// Creates an empty [`DeckyEventHub`].
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Registers a listener for `event_name` owned by `plugin_name`.
    pub(crate) fn subscribe(
        &mut self,
        plugin_name: &str,
        event_name: &str,
    ) -> Result<EventBusSubscription, EventHubError> {
        if !is_valid_identifier_label(plugin_name, 192) {
            return Err(EventHubError::InvalidPluginName);
        }
        if !is_valid_identifier_label(event_name, 192) {
            return Err(EventHubError::InvalidEventName);
        }
        if self.listeners.len() >= MAX_TOTAL_SUBSCRIPTIONS {
            return Err(EventHubError::GlobalSubscriptionLimitReached {
                max: MAX_TOTAL_SUBSCRIPTIONS,
            });
        }
        let plugin_count = self
            .by_plugin
            .get(plugin_name)
            .map_or(0, BTreeSet::len);
        if plugin_count >= MAX_SUBSCRIPTIONS_PER_PLUGIN {
            return Err(EventHubError::PluginSubscriptionLimitReached {
                plugin_name: plugin_name.to_owned(),
                max: MAX_SUBSCRIPTIONS_PER_PLUGIN,
            });
        }

        self.next_listener_id = self.next_listener_id.saturating_add(1);
        let listener_id = self.next_listener_id;
        let sub = EventBusSubscription {
            plugin_name: plugin_name.to_owned(),
            event_name: event_name.to_owned(),
            listener_id,
        };

        self.listeners.insert(listener_id, sub.clone());
        self.by_event
            .entry(sub.event_name.clone())
            .or_default()
            .insert(listener_id);
        self.by_plugin
            .entry(sub.plugin_name.clone())
            .or_default()
            .insert(listener_id);

        Ok(sub)
    }

    /// Removes a single listener by its `listener_id`, pruning any empty buckets.
    pub(crate) fn unsubscribe(&mut self, listener_id: u64) -> bool {
        let Some(sub) = self.listeners.remove(&listener_id) else {
            return false;
        };
        if let Some(ids) = self.by_event.get_mut(&sub.event_name) {
            ids.remove(&listener_id);
            if ids.is_empty() {
                self.by_event.remove(&sub.event_name);
            }
        }
        if let Some(ids) = self.by_plugin.get_mut(&sub.plugin_name) {
            ids.remove(&listener_id);
            if ids.is_empty() {
                self.by_plugin.remove(&sub.plugin_name);
            }
        }
        true
    }

    /// Removes every active subscription owned by `plugin_name` (e.g., on plugin
    /// drawer close or crash) and prunes all empty event/plugin index buckets.
    /// Returns the number of subscriptions cleaned up.
    pub(crate) fn unsubscribe_all_for_plugin(&mut self, plugin_name: &str) -> usize {
        let Some(listener_ids) = self.by_plugin.remove(plugin_name) else {
            return 0;
        };
        let mut removed = 0usize;
        for listener_id in listener_ids {
            if let Some(sub) = self.listeners.remove(&listener_id) {
                removed += 1;
                if let Some(event_ids) = self.by_event.get_mut(&sub.event_name) {
                    event_ids.remove(&listener_id);
                    if event_ids.is_empty() {
                        self.by_event.remove(&sub.event_name);
                    }
                }
            }
        }
        removed
    }

    /// Fans out `payload` to every active subscriber of `event_name` in deterministic
    /// `listener_id` order.
    pub(crate) fn dispatch(&self, event_name: &str, payload: Value) -> Vec<DispatchedEvent> {
        let Some(ids) = self.by_event.get(event_name) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| self.listeners.get(id))
            .map(|sub| DispatchedEvent {
                plugin_name: sub.plugin_name.clone(),
                listener_id: sub.listener_id,
                event_name: sub.event_name.clone(),
                payload: payload.clone(),
            })
            .collect()
    }

    /// Total active subscriptions across all plugins.
    pub(crate) fn subscription_count(&self) -> usize {
        self.listeners.len()
    }

    /// Active subscriptions owned by `plugin_name`.
    pub(crate) fn plugin_subscription_count(&self, plugin_name: &str) -> usize {
        self.by_plugin
            .get(plugin_name)
            .map_or(0, BTreeSet::len)
    }

    /// Number of distinct events that currently have at least one subscriber.
    pub(crate) fn active_event_count(&self) -> usize {
        self.by_event.len()
    }

    /// Number of distinct plugins that currently hold at least one subscriber.
    pub(crate) fn active_plugin_count(&self) -> usize {
        self.by_plugin.len()
    }

    /// Lists all active subscriptions owned by `plugin_name`.
    pub(crate) fn subscriptions_for_plugin(&self, plugin_name: &str) -> Vec<EventBusSubscription> {
        let Some(ids) = self.by_plugin.get(plugin_name) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| self.listeners.get(id).cloned())
            .collect()
    }
}

fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

fn is_valid_identifier_label(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.trim() == value
        && value.len() <= max_bytes
        && !value
            .chars()
            .any(|c| c.is_control() || is_invisible_format_char(c))
}

fn is_valid_rpc_method(method: &str) -> bool {
    !method.is_empty()
        && method.len() <= 128
        && method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        && !method.contains("..")
}

fn canonical_slug(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Identifies the built-in `odin3-npu-power` / `Odin3 NPU Power` safety guard target.
pub(crate) fn is_odin3_npu_power_name(name: &str) -> bool {
    let slug = canonical_slug(name);
    slug == "odin3-npu-power" || slug.starts_with("odin3-npu-power-")
}

fn is_odin3_npu_power_manifest(manifest: &PluginManifest) -> bool {
    if is_odin3_npu_power_name(&manifest.name) {
        return true;
    }
    if let Some(publish) = &manifest.publish {
        let mentions_npu_power = publish.tags.iter().any(|t| {
            let lower = t.to_ascii_lowercase();
            lower.contains("vela-npu") || lower == "odin3-npu-power"
        }) || publish.description.as_deref().is_some_and(|d| {
            d.to_ascii_lowercase().contains("/run/vela-npu/power")
        });
        if mentions_npu_power {
            return true;
        }
    }
    false
}

fn value_contains_vela_npu_power_path(val: &Value) -> bool {
    match val {
        Value::String(s) => s.to_ascii_lowercase().contains("/run/vela-npu/power"),
        Value::Array(items) => items.iter().any(value_contains_vela_npu_power_path),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| {
                k.to_ascii_lowercase().contains("/run/vela-npu/power")
                    || value_contains_vela_npu_power_path(v)
            }),
        _ => false,
    }
}

fn is_npu_safe_rpc(plugin_name: &str, method: &str, args: &[Value]) -> bool {
    if FORBIDDEN_NPU_MUTATION_METHODS
        .iter()
        .any(|forbidden| method.eq_ignore_ascii_case(forbidden))
    {
        return false;
    }
    if args.iter().any(value_contains_vela_npu_power_path) {
        return false;
    }
    if is_odin3_npu_power_name(plugin_name) {
        return method == "get_npu_status" && args.is_empty();
    }
    true
}

fn strip_unsafe_chars(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_invisible_format_char(*c))
        .collect()
}

fn sanitize_toast_text(raw: &str, max_chars: usize) -> String {
    let cleaned = strip_unsafe_chars(raw);
    let trimmed = cleaned.trim();
    let lower = trimmed.to_ascii_lowercase();
    if SENSITIVE_PATTERNS.iter().any(|pat| lower.contains(pat)) {
        return "[redacted]".to_owned();
    }
    trimmed.chars().take(max_chars).collect()
}

fn validate_internal_route(route: &str) -> Result<(), RouterValidationError> {
    if route.is_empty() {
        return Err(RouterValidationError::EmptyTarget);
    }
    if route.len() > MAX_ROUTER_ROUTE_LEN {
        return Err(RouterValidationError::TargetTooLong {
            len: route.len(),
            max: MAX_ROUTER_ROUTE_LEN,
        });
    }
    if route
        .chars()
        .any(|c| c.is_control() || is_invisible_format_char(c))
    {
        return Err(RouterValidationError::ControlCharactersNotAllowed);
    }
    if !route.starts_with('/') {
        // Check if someone attempted a scheme injection like `javascript:alert(1)`.
        if let Some((scheme, _)) = route.split_once(':') {
            let trimmed_scheme = scheme.trim().to_ascii_lowercase();
            if !trimmed_scheme.is_empty() {
                return Err(RouterValidationError::DisallowedScheme(trimmed_scheme));
            }
        }
        return Err(RouterValidationError::InvalidInternalRoute);
    }
    if route.starts_with("//") || route.contains('\\') {
        return Err(RouterValidationError::InvalidInternalRoute);
    }
    if route.split('/').any(|seg| seg == "..") {
        return Err(RouterValidationError::PathTraversalNotAllowed);
    }
    Ok(())
}

fn validate_external_web_url(url: &str) -> Result<(), RouterValidationError> {
    if url.is_empty() {
        return Err(RouterValidationError::EmptyTarget);
    }
    if url.len() > MAX_ROUTER_URL_LEN {
        return Err(RouterValidationError::TargetTooLong {
            len: url.len(),
            max: MAX_ROUTER_URL_LEN,
        });
    }
    if url
        .chars()
        .any(|c| c.is_control() || is_invisible_format_char(c) || c.is_whitespace())
    {
        return Err(RouterValidationError::ControlCharactersNotAllowed);
    }

    let Some((raw_scheme, rest)) = url.split_once(':') else {
        return Err(RouterValidationError::DisallowedScheme(String::new()));
    };
    let scheme = raw_scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "https" | "http") {
        return Err(RouterValidationError::DisallowedScheme(scheme));
    }

    let Some(after_slashes) = rest.strip_prefix("//") else {
        return Err(RouterValidationError::MissingOrInvalidHost);
    };
    if after_slashes.is_empty() || after_slashes.starts_with('/') {
        return Err(RouterValidationError::MissingOrInvalidHost);
    }

    let authority = after_slashes
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return Err(RouterValidationError::MissingOrInvalidHost);
    }

    // Extract host portion (supporting IPv6 `[::1]:port` or `host:port`).
    let (host, is_ipv6) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((ipv6, trailing)) = bracketed.split_once(']') else {
            return Err(RouterValidationError::MissingOrInvalidHost);
        };
        if !trailing.is_empty() {
            let Some(port) = trailing.strip_prefix(':') else {
                return Err(RouterValidationError::MissingOrInvalidHost);
            };
            if port.is_empty() || port.parse::<u16>().is_err() {
                return Err(RouterValidationError::MissingOrInvalidHost);
            }
        }
        (ipv6, true)
    } else if let Some((h, port)) = authority.rsplit_once(':') {
        if port.is_empty() || port.parse::<u16>().is_err() {
            return Err(RouterValidationError::MissingOrInvalidHost);
        }
        (h, false)
    } else {
        (authority, false)
    };

    let valid_host = if is_ipv6 {
        !host.is_empty()
            && host.contains(':')
            && host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
    } else {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    };
    if !valid_host {
        return Err(RouterValidationError::MissingOrInvalidHost);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rpc_envelope_serialization_roundtrip_and_validation() {
        let rpc = CallableRpc::new(
            "CSS Loader",
            "get_themes",
            vec![json!("installed"), json!({"page": 1})],
        )
        .with_timeout_ms(5_000);

        let wire = rpc.to_json_envelope(42).expect("valid RPC must serialize");
        let decoded: RpcEnvelope =
            serde_json::from_str(&wire).expect("envelope JSON must deserialize cleanly");

        assert_eq!(decoded.msg_type, DECKY_WS_CALL_TYPE);
        assert_eq!(decoded.id, 42);
        assert_eq!(decoded.route, DECKY_WS_PLUGIN_CALL_ROUTE);
        assert_eq!(decoded.data.plugin, "CSS Loader");
        assert_eq!(decoded.data.method, "get_themes");
        assert_eq!(decoded.data.args.len(), 2);
        assert_eq!(decoded.data.timeout_ms, 5_000);

        // Capability wrapper round-trip
        let cap = DeckyApiCapability::CallableRpc(rpc);
        assert_eq!(cap.capability_name(), "callable_rpc");
        assert!(!cap.is_passive_read());
        let cap_json = serde_json::to_string(&cap).unwrap();
        let cap_back: DeckyApiCapability = serde_json::from_str(&cap_json).unwrap();
        assert_eq!(cap, cap_back);

        // Reject invalid plugin name, method, timeout, and excessive args
        assert_eq!(
            CallableRpc::new("", "ping", vec![]).validate(),
            Err(RpcValidationError::InvalidPluginName)
        );
        assert_eq!(
            CallableRpc::new("ValidPlugin", "bad method\n", vec![]).validate(),
            Err(RpcValidationError::InvalidMethodName)
        );
        assert_eq!(
            CallableRpc::new("ValidPlugin", "../escape", vec![]).validate(),
            Err(RpcValidationError::InvalidMethodName)
        );
        assert_eq!(
            CallableRpc::new("ValidPlugin", "ping", vec![])
                .with_timeout_ms(0)
                .validate(),
            Err(RpcValidationError::InvalidTimeoutMs(0))
        );
        assert_eq!(
            CallableRpc::new("ValidPlugin", "ping", vec![])
                .with_timeout_ms(MAX_RPC_TIMEOUT_MS + 1)
                .validate(),
            Err(RpcValidationError::InvalidTimeoutMs(MAX_RPC_TIMEOUT_MS + 1))
        );
        let too_many = vec![json!(1); MAX_RPC_ARGS + 1];
        assert!(matches!(
            CallableRpc::new("ValidPlugin", "ping", too_many).validate(),
            Err(RpcValidationError::TooManyArgs { .. })
        ));
    }

    #[test]
    fn router_rejects_url_injection_and_accepts_valid_targets() {
        // Dangerous schemes & obfuscations must be rejected on NavigateToExternalWeb
        let malicious_urls = [
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "JavaScript:fetch('http://evil')",
            "  javascript:alert(1)",
            "javascript:\nalert(1)",
            "file:///etc/passwd",
            "FILE:///run/vela-npu/power/mode",
            "file://localhost/etc/shadow",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "blob:https://example.com/uuid",
            "steam://run/400",
            "mailto:user@example.com",
            "https://example.com/ok\r\nInjected: 1",
            "https://user:pass@example.com/",
            "https:///missing-host",
            "relative/path/no-scheme",
            "",
        ];
        for url in malicious_urls {
            assert!(
                DeckyRouterCommand::navigate_to_external_web(url).is_err(),
                "expected NavigateToExternalWeb to reject `{url}`"
            );
        }

        // Valid external HTTPS/HTTP URLs must succeed
        for valid in [
            "https://decky.xyz/",
            "https://github.com/SteamDeckHomebrew/decky-loader?tab=readme",
            "http://127.0.0.1:8080/docs",
            "https://[::1]:8443/status",
        ] {
            let cmd = DeckyRouterCommand::navigate_to_external_web(valid)
                .unwrap_or_else(|e| panic!("expected `{valid}` to be accepted, got {e}"));
            assert_eq!(cmd, DeckyRouterCommand::NavigateToExternalWeb(valid.to_owned()));
        }

        // Internal route checks
        assert!(DeckyRouterCommand::navigate("/library/app/400").is_ok());
        assert!(DeckyRouterCommand::CloseSideMenus.validate().is_ok());
        assert!(DeckyRouterCommand::navigate("javascript:alert(1)").is_err());
        assert!(DeckyRouterCommand::navigate("/library/../etc/passwd").is_err());
        assert!(DeckyRouterCommand::navigate("//evil.example/phish").is_err());
        assert!(DeckyRouterCommand::navigate("library/home").is_err());
    }

    #[test]
    fn event_hub_fanout_and_leak_free_unsubscribe_cleanup() {
        let mut hub = DeckyEventHub::new();

        let sub_a1 = hub.subscribe("PluginA", "game_launched").unwrap();
        let sub_a2 = hub.subscribe("PluginA", "battery_changed").unwrap();
        let sub_b1 = hub.subscribe("PluginB", "game_launched").unwrap();
        let sub_c1 = hub.subscribe("PluginC", "game_launched").unwrap();

        assert_eq!(hub.subscription_count(), 4);
        assert_eq!(hub.active_event_count(), 2);
        assert_eq!(hub.active_plugin_count(), 3);

        // Fan-out dispatches to all 3 subscribers of `game_launched` in deterministic order
        let delivered = hub.dispatch("game_launched", json!({"appid": 400}));
        assert_eq!(delivered.len(), 3);
        assert_eq!(delivered[0].plugin_name, "PluginA");
        assert_eq!(delivered[0].listener_id, sub_a1.listener_id);
        assert_eq!(delivered[1].plugin_name, "PluginB");
        assert_eq!(delivered[1].listener_id, sub_b1.listener_id);
        assert_eq!(delivered[2].plugin_name, "PluginC");
        assert_eq!(delivered[2].listener_id, sub_c1.listener_id);
        assert_eq!(delivered[0].payload, json!({"appid": 400}));

        // Targeted unsubscribe removes only sub_b1
        assert!(hub.unsubscribe(sub_b1.listener_id));
        assert!(!hub.unsubscribe(sub_b1.listener_id));
        assert_eq!(hub.plugin_subscription_count("PluginB"), 0);
        assert_eq!(hub.active_plugin_count(), 2);

        // Simulate PluginA drawer close / crash: removes both of PluginA's subscriptions
        // and prunes the now-empty `battery_changed` event bucket with zero leaks.
        let removed = hub.unsubscribe_all_for_plugin("PluginA");
        assert_eq!(removed, 2);
        assert_eq!(hub.plugin_subscription_count("PluginA"), 0);
        assert!(hub.subscriptions_for_plugin("PluginA").is_empty());
        assert_eq!(hub.subscription_count(), 1);
        assert_eq!(hub.active_event_count(), 1);
        assert_eq!(hub.active_plugin_count(), 1);
        assert!(hub.dispatch("battery_changed", json!({"pct": 80})).is_empty());

        // PluginC continues receiving events unaffected
        let remaining = hub.dispatch("game_launched", json!({"appid": 620}));
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].plugin_name, "PluginC");
        assert_eq!(remaining[0].listener_id, sub_c1.listener_id);

        // Cleanup last plugin leaves every internal table completely empty
        assert_eq!(hub.unsubscribe_all_for_plugin("PluginC"), 1);
        assert_eq!(hub.unsubscribe_all_for_plugin("PluginC"), 0);
        assert_eq!(hub.subscription_count(), 0);
        assert_eq!(hub.active_event_count(), 0);
        assert_eq!(hub.active_plugin_count(), 0);

        // Verify sub_a2 listener_id was actually cleaned up
        assert!(!hub.unsubscribe(sub_a2.listener_id));
    }

    #[test]
    fn event_hub_enforces_per_plugin_quota() {
        let mut hub = DeckyEventHub::new();
        for i in 0..MAX_SUBSCRIPTIONS_PER_PLUGIN {
            hub.subscribe("NoisyPlugin", &format!("evt_{i}")).unwrap();
        }
        assert_eq!(
            hub.subscribe("NoisyPlugin", "evt_overflow"),
            Err(EventHubError::PluginSubscriptionLimitReached {
                plugin_name: "NoisyPlugin".to_owned(),
                max: MAX_SUBSCRIPTIONS_PER_PLUGIN,
            })
        );
        assert_eq!(
            hub.unsubscribe_all_for_plugin("NoisyPlugin"),
            MAX_SUBSCRIPTIONS_PER_PLUGIN
        );
        assert_eq!(hub.subscription_count(), 0);
        assert_eq!(hub.active_event_count(), 0);
    }

    #[test]
    fn plugin_json_compatibility_classification_is_universal_and_metadata_driven() {
        // 1. Arbitrary unknown third-party v3.x plugin -> StandardV3
        let v3_json = r#"{
            "name": "Arbitrary Community Plugin",
            "author": "CommunityDev",
            "api_version": 1,
            "flags": [],
            "publish": {
                "tags": ["utility", "overlay"],
                "description": "Works with standard @decky/api v3.x"
            }
        }"#;
        let v3 = DeckyPluginCompatibilityReport::from_plugin_json(v3_json).unwrap();
        assert_eq!(v3.tier, PluginCompatibilityTier::StandardV3);
        assert!(!v3.requires_root);
        assert!(!v3.read_only_only);
        assert!(!v3.legacy_fallback);
        assert!(v3.has_publish_metadata);
        assert_eq!(v3.publish_tags, vec!["utility", "overlay"]);
        assert_eq!(v3.author.as_deref(), Some("CommunityDev"));

        // 2. Missing api_version or api_version == 0 -> LegacyV0Fallback
        let legacy_json = r#"{
            "name": "Old Decky Plugin",
            "author": "LegacyAuthor",
            "flags": []
        }"#;
        let legacy = DeckyPluginCompatibilityReport::from_plugin_json(legacy_json).unwrap();
        assert_eq!(legacy.tier, PluginCompatibilityTier::LegacyV0Fallback);
        assert!(legacy.legacy_fallback);
        assert!(!legacy.requires_root);

        let legacy_zero_json = r#"{
            "name": "Explicit V0 Plugin",
            "api_version": 0,
            "flags": []
        }"#;
        let legacy_zero = DeckyPluginCompatibilityReport::from_plugin_json(legacy_zero_json).unwrap();
        assert_eq!(legacy_zero.tier, PluginCompatibilityTier::LegacyV0Fallback);

        // 3. Root flag declared -> RequiresRootFlag
        let root_json = r#"{
            "name": "Any System Tweaker",
            "author": "TweakDev",
            "api_version": 1,
            "flags": ["root", "debug"]
        }"#;
        let root_report = DeckyPluginCompatibilityReport::from_plugin_json(root_json).unwrap();
        assert_eq!(root_report.tier, PluginCompatibilityTier::RequiresRootFlag);
        assert!(root_report.requires_root);
        assert!(!root_report.read_only_only);

        // 4. Metadata-declared read_only flag -> ReadOnlyRestricted
        let ro_json = r#"{
            "name": "Telemetry Viewer",
            "author": "MetricsDev",
            "api_version": 1,
            "flags": ["read_only"]
        }"#;
        let ro_report = DeckyPluginCompatibilityReport::from_plugin_json(ro_json).unwrap();
        assert_eq!(ro_report.tier, PluginCompatibilityTier::ReadOnlyRestricted);
        assert!(ro_report.read_only_only);
        assert!(ro_report.allows_rpc(&CallableRpc::new("Telemetry Viewer", "get_metrics", vec![])));
        assert!(!ro_report.allows_rpc(&CallableRpc::new("Telemetry Viewer", "set_metrics", vec![])));
    }

    #[test]
    fn odin3_npu_power_is_strictly_read_only_guarded() {
        for plugin_name in ["odin3-npu-power", "Odin3 NPU Power"] {
            let manifest_json = format!(
                r#"{{
                    "name": "{plugin_name}",
                    "author": "Odin3",
                    "api_version": 1,
                    "flags": ["root"],
                    "publish": {{
                        "tags": ["npu", "telemetry"],
                        "description": "Odin3 NPU Power 0.1.1 status monitor"
                    }}
                }}"#
            );
            let report = DeckyPluginCompatibilityReport::from_plugin_json(&manifest_json).unwrap();
            assert_eq!(
                report.tier,
                PluginCompatibilityTier::ReadOnlyRestricted,
                "`{plugin_name}` must always be ReadOnlyRestricted even when `root` flag is set"
            );
            assert!(report.read_only_only);

            // Strictly allow only zero-arg `get_npu_status`
            let status_rpc = CallableRpc::new(plugin_name, "get_npu_status", vec![]);
            assert!(status_rpc.validate().is_ok());
            assert!(report.allows_rpc(&status_rpc));

            // Deny `get_npu_status` with arguments
            let status_with_args = CallableRpc::new(plugin_name, "get_npu_status", vec![json!(1)]);
            assert!(matches!(
                status_with_args.validate(),
                Err(RpcValidationError::ReadOnlyViolation { .. })
            ));
            assert!(!report.allows_rpc(&status_with_args));

            // Deny all NPU power mutation RPCs
            for forbidden in [
                "set_npu_power_mode",
                "set_npu_profile",
                "set_vela_service_enabled",
                "write_power_state",
            ] {
                let rpc = CallableRpc::new(plugin_name, forbidden, vec![]);
                assert!(matches!(
                    rpc.validate(),
                    Err(RpcValidationError::ReadOnlyViolation { .. })
                ));
                assert!(!report.allows_rpc(&rpc));
            }
        }

        // Even an unrelated plugin attempting to pass `/run/vela-npu/power/` or call
        // forbidden NPU mutation methods must be blocked.
        let path_attack = CallableRpc::new(
            "OtherPlugin",
            "write_file",
            vec![json!("/run/vela-npu/power/mode"), json!("turbo")],
        );
        assert!(matches!(
            path_attack.validate(),
            Err(RpcValidationError::ReadOnlyViolation { .. })
        ));
        let method_attack = CallableRpc::new("OtherPlugin", "set_npu_power_mode", vec![json!(2)]);
        assert!(matches!(
            method_attack.validate(),
            Err(RpcValidationError::ReadOnlyViolation { .. })
        ));
    }

    #[test]
    fn toast_is_privacy_safe_and_non_focus_stealing_and_stores_sanitize() {
        let toast = DeckyToastRequest {
            title: "Plugin\u{202e} Alert\n".to_owned(),
            body: "Authorization: Bearer super_secret_token".to_owned(),
            duration_ms: 999_999,
            critical: false,
            sound: true,
        };
        assert!(!toast.steals_focus());
        let safe = toast.sanitize();
        assert!(!safe.steals_focus());
        assert_eq!(safe.title, "Plugin Alert");
        assert_eq!(safe.body, "[redacted]");
        assert_eq!(safe.duration_ms, MAX_TOAST_DURATION_MS);

        let snapshot = DeckyRuntimeStoresSnapshot {
            main_running_app: Some(RunningAppInfo {
                appid: 400,
                display_name: "Portal\n".to_owned(),
                is_non_steam: false,
                running: true,
            }),
            running_apps: vec![RunningAppInfo {
                appid: 400,
                display_name: "Portal".to_owned(),
                is_non_steam: false,
                running: true,
            }],
            login_account_name: "player_one".to_owned(),
            network_connected: true,
            locale: "   ".to_owned(),
        };
        let clean = snapshot.sanitize();
        assert_eq!(clean.main_running_app.unwrap().display_name, "Portal");
        assert_eq!(clean.locale, "en");
        assert!(clean.network_connected);
        assert_eq!(clean.login_account_name, "player_one");
    }
}
