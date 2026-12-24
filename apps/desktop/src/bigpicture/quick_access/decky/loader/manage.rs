//! Native management UI only, based on Decky Loader v3.3.1. These types are
//! deliberately not deserializable. Never bridge them to a plugin or WebKit.
//! See backend/decky_loader/{loader,utilities,updater}.py and frontend/src/
//! components/settings/pages/plugin_list/index.tsx at the v3.3.1 tag.

use super::super::inventory::{Inventory, MAX_PLUGINS, Plugin};
use super::{
    CONNECTION, Failure, LIMIT, Socket, acknowledge, check_session, connect, decode_inventory, inventory_call, request_id,
    valid_label,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tracing::instrument::WithSubscriber;

const READ_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(24);
const EVENT_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_NAMES: usize = MAX_PLUGINS * 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct Entry {
    pub name: String,
    pub version: Option<String>,
    pub hidden: bool,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    order: Vec<String>,
    hidden: Vec<String>,
    disabled: Vec<String>,
    alphabetical: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct Snapshot {
    version: String,
    plugins: Vec<Entry>,
    // Raw get_plugins bits: retain target membership and compare every sibling independently.
    memory_disabled: std::collections::BTreeMap<String, bool>,
    settings: Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Action {
    MoveUp,
    MoveDown,
    Hide,
    Show,
    Enable,
    Disable,
    Reload,
}

#[derive(Debug)]
pub(in super::super) enum Outcome {
    /// Confirmed by the Loader's settings and inventory. This is not proof
    /// that a plugin's own initialization or shutdown succeeded.
    Verified(Snapshot),
    /// A settings/event receipt disagreed with the Loader's separate live inventory.
    ReadbackMismatch(LiveMismatch),
    /// The reload RPC returned, but no matching import was observed.
    Queued,
    /// A write may already have happened. Refresh manually, never replay.
    Unknown,
}

#[derive(Debug)]
pub(in super::super) struct LiveMismatch {
    pub name: String,
    pub loader_version: String,
    pub expected_disabled: bool,
    pub observed_disabled: Option<bool>,
}

impl Target {
    fn mismatch(&self, after: &Snapshot) -> Outcome {
        Outcome::ReadbackMismatch(LiveMismatch { name: self.name.clone(), loader_version: after.version.clone(),
            expected_disabled: self.operation == Operation::Disable, observed_disabled: after.memory_disabled.get(&self.name).copied() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Enable,
    Disable,
    Reload,
}

struct Target {
    operation: Operation,
    name: String,
    version: String,
    root: bool,
    api: Option<u32>,
}

enum Change {
    Order(Vec<String>),
    Hidden(Vec<String>),
    Alphabetical(bool),
    Lifecycle(Target),
}

/// Keep the exact non-cloneable plan pending in the native confirmation
/// dialog. On cancel, focus loss or page replacement, drop it.
pub(in super::super) struct Plan {
    before: Snapshot,
    change: Change,
}

/// Accepts Decky Loader v3.3.1+ on major version 3 (e.g. `"v3.3.1"`, `"3.3.2"`,
/// `"v3.4.0"`, `"3.4.1-pre1"`), while rejecting v2.x, v4.x, older v3.3.0, or
/// malformed version strings.
pub(in super::super) fn is_supported_loader_version(raw: &str) -> bool {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core = stripped.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(pat), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let (Ok(major), Ok(minor), Ok(patch)) = (maj.parse::<u32>(), min.parse::<u32>(), pat.parse::<u32>()) else {
        return false;
    };
    major == 3 && (minor > 3 || (minor == 3 && patch >= 1))
}

/// Read-only reconciliation status of a single plugin within a Loader
/// [`Snapshot`]. Neither `EnabledConsistent` nor any other variant is proof
/// of live backend process readiness or heartbeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum PluginLoaderState {
    EnabledConsistent,
    DisabledConsistent,
    StateInconsistent {
        memory_disabled: bool,
        saved_disabled: bool,
    },
    VersionMismatch,
    NotListed,
}

/// Read-only Loader catalog health summary derived strictly from
/// [`Snapshot`]. `backend_health_verified` is always `false` because Loader
/// metadata and import replies never prove plugin backend startup or heartbeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct LoaderHealth {
    pub loader_version: String,
    pub version_supported: bool,
    pub total_plugins: usize,
    pub enabled_plugins: usize,
    pub disabled_plugins: usize,
    pub hidden_plugins: usize,
    pub inconsistent_plugins: Vec<String>,
    pub backend_health_verified: bool,
}

impl Snapshot {
    pub(in super::super) fn loader_version(&self) -> &str {
        &self.version
    }

    pub(in super::super) fn alphabetical(&self) -> bool {
        self.settings.alphabetical
    }

    /// All Loader entries, including hidden and disabled ones.
    pub(in super::super) fn plugins(&self) -> &[Entry] {
        &self.plugins
    }

    /// Classify a plugin's read-only Loader state against its raw
    /// `get_plugins` bit, persisted `disabled_plugins` list, and optional
    /// expected local version. Never certifies backend process readiness.
    pub(in super::super) fn plugin_loader_state(
        &self,
        name: &str,
        expected_version: Option<&str>,
    ) -> PluginLoaderState {
        let Some(&memory_disabled) = self.memory_disabled.get(name) else {
            return PluginLoaderState::NotListed;
        };
        let Some(entry) = self.plugins.iter().find(|p| p.name == name) else {
            return PluginLoaderState::NotListed;
        };
        let saved_disabled = self.settings.disabled.iter().any(|saved| saved == name);
        if memory_disabled != saved_disabled || entry.disabled != memory_disabled {
            return PluginLoaderState::StateInconsistent {
                memory_disabled,
                saved_disabled,
            };
        }
        if let Some(expected) = expected_version
            && entry.version.as_deref() != Some(expected)
        {
            return PluginLoaderState::VersionMismatch;
        }
        if memory_disabled {
            PluginLoaderState::DisabledConsistent
        } else {
            PluginLoaderState::EnabledConsistent
        }
    }

    /// Compute a bounded read-only Loader health summary from this snapshot.
    pub(in super::super) fn loader_health(&self) -> LoaderHealth {
        let mut enabled_plugins = 0usize;
        let mut disabled_plugins = 0usize;
        let mut hidden_plugins = 0usize;
        let mut inconsistent_plugins = Vec::new();
        for entry in &self.plugins {
            if entry.hidden {
                hidden_plugins += 1;
            }
            match self.plugin_loader_state(&entry.name, None) {
                PluginLoaderState::EnabledConsistent => enabled_plugins += 1,
                PluginLoaderState::DisabledConsistent => disabled_plugins += 1,
                PluginLoaderState::StateInconsistent { .. } => {
                    inconsistent_plugins.push(entry.name.clone());
                }
                PluginLoaderState::VersionMismatch | PluginLoaderState::NotListed => {}
            }
        }
        inconsistent_plugins.sort();
        inconsistent_plugins.dedup();
        LoaderHealth {
            loader_version: self.version.clone(),
            version_supported: is_supported_loader_version(&self.version),
            total_plugins: self.plugins.len(),
            enabled_plugins,
            disabled_plugins,
            hidden_plugins,
            inconsistent_plugins,
            backend_health_verified: false,
        }
    }

    // A read-only catalog may report a disabled package, but its raw
    // memory bit and separately returned saved settings must agree.
    // Neither a consistent catalog nor an enabled row is a backend heartbeat.
    pub(in super::super) fn lists_consistent_version(&self, name: &str, version: &str) -> bool {
        is_supported_loader_version(self.loader_version())
            && self.memory_disabled.get(name).is_some_and(|&disabled| {
                disabled == self.settings.disabled.iter().any(|saved| saved == name)
                    && self.plugins().iter().any(|p| {
                        p.name == name && p.disabled == disabled && p.version.as_deref() == Some(version)
                    })
            })
    }

    pub(in super::super) fn lists_enabled_version(&self, name: &str, version: &str) -> bool {
        self.memory_disabled.get(name) == Some(&false) && self.lists_consistent_version(name, version)
    }

    fn plan(&self, change: Change) -> Result<Plan, Failure> {
        if !is_supported_loader_version(&self.version) {
            return Err(Failure::Version);
        }
        // A change must never leave behind a list we cannot read back.
        match &change {
            Change::Order(names) | Change::Hidden(names) if names.len() > MAX_NAMES => return Err(Failure::Invalid),
            Change::Lifecycle(target) if target.operation == Operation::Disable && self.settings.disabled.len() >= MAX_NAMES => {
                return Err(Failure::Invalid);
            }
            _ => {}
        }
        Ok(Plan {
            before: self.clone(),
            change,
        })
    }

    pub(in super::super) fn set_alphabetical(&self, value: bool) -> Result<Plan, Failure> {
        if self.alphabetical() == value {
            return Err(Failure::Unavailable);
        }
        self.plan(Change::Alphabetical(value))
    }

    pub(in super::super) fn prepare(&self, plugin: &Plugin, action: Action) -> Result<Plan, Failure> {
        let index = self
            .plugins
            .iter()
            .position(|p| p.name == plugin.name)
            .ok_or(Failure::Unavailable)?;
        let entry = &self.plugins[index];
        let version = entry.version.as_deref().ok_or(Failure::Version)?;
        if plugin.version.as_deref() != Some(version) || plugin.loaded_version.as_deref().is_some_and(|v| v != version) {
            return Err(Failure::Version);
        }
        let change = match action {
            Action::MoveUp | Action::MoveDown => {
                if self.alphabetical() {
                    return Err(Failure::Unavailable);
                }
                let other = if action == Action::MoveUp {
                    index.checked_sub(1)
                } else {
                    Some(index + 1)
                }
                .and_then(|i| self.plugins.get(i))
                .ok_or(Failure::Unavailable)?;
                // Decky sorts unlisted plugins first (indexOf returns -1).
                // Preserve settings for temporarily absent plugins.
                let mut order: Vec<_> = self
                    .plugins
                    .iter()
                    .filter(|p| !self.settings.order.contains(&p.name))
                    .map(|p| p.name.clone())
                    .collect();
                order.extend_from_slice(&self.settings.order);
                let at = |name: &str| order.iter().position(|n| n == name).ok_or(Failure::Invalid);
                let positions = (at(&entry.name)?, at(&other.name)?);
                order.swap(positions.0, positions.1);
                Change::Order(order)
            }
            Action::Hide | Action::Show => {
                if entry.disabled || entry.hidden == (action == Action::Hide) {
                    return Err(Failure::Unavailable);
                }
                let mut hidden = self.settings.hidden.clone();
                if entry.hidden {
                    hidden.retain(|s| s != &entry.name);
                } else {
                    hidden.push(entry.name.clone());
                }
                Change::Hidden(hidden)
            }
            Action::Enable | Action::Disable | Action::Reload => {
                if is_npu_protected_target(&entry.name) || (plugin.root && action != Action::Disable) {
                    return Err(Failure::Rejected);
                }
                // Disabling an unsupported plugin is safe; never start or reload it.
                if matches!(action, Action::Enable | Action::Reload)
                    && !matches!(plugin.api_version, Some(0..=3))
                {
                    return Err(Failure::Version);
                }
                let operation = match action {
                    Action::Enable if entry.disabled => Operation::Enable,
                    Action::Disable if !entry.disabled => Operation::Disable,
                    Action::Reload if !entry.disabled => Operation::Reload,
                    _ => return Err(Failure::Unavailable),
                };
                Change::Lifecycle(Target {
                    operation,
                    name: entry.name.clone(),
                    version: version.to_owned(),
                    root: plugin.root,
                    api: plugin.api_version,
                })
            }
        };
        self.plan(change)
    }
}

impl Plan {
    pub(in super::super) fn lifecycle_name(&self) -> Option<&str> {
        match &self.change {
            Change::Lifecycle(target) => Some(&target.name),
            _ => None,
        }
    }

    pub(in super::super) fn reload_name(&self) -> Option<&str> {
        match &self.change {
            Change::Lifecycle(target) if target.operation == Operation::Reload => Some(&target.name),
            _ => None,
        }
    }

    /// Call exactly once from an explicit native confirmation for this plan.
    /// An Err is a preflight failure. After dispatch only Outcome is returned.
    pub(in super::super) async fn apply_confirmed(self) -> Result<Outcome, Failure> {
        protected(async {
            let mut ws = connect_guarded().await?;
            let result = self.apply_on(&mut ws, self.check_local(), WRITE_TIMEOUT, EVENT_TIMEOUT).await;
            if matches!(result, Err(Failure::Steam)) {
                super::standard::record_guarded_connect_outcome(
                    &result,
                    false,
                    std::time::Instant::now(),
                );
            }
            close(&mut ws).await;
            result
        })
        .await
    }

    // One terminal check for both the native UI and the WebSocket replay. An RPC ack
    // is not lifecycle evidence. Decky 3.3.1 can keep the pre-disable bit in
    // get_plugins after delivering disable_plugin and persisting disabled_plugins.
    fn confirm_runtime_receipt(&self, after: Snapshot, observed_lifecycle_event: bool) -> Outcome {
        let Change::Lifecycle(target) = &self.change else {
            return if self.matches(&after) { Outcome::Verified(after) } else { Outcome::Unknown };
        };
        let raw_before = self.before.memory_disabled.get(&target.name).copied();
        let raw_after = after.memory_disabled.get(&target.name).copied();
        let raw_target_ok = match target.operation {
            Operation::Disable => raw_after == Some(true)
                || (raw_before == Some(false) && raw_after == Some(false)),
            Operation::Enable | Operation::Reload => raw_after == Some(false),
        };
        if !observed_lifecycle_event || !is_supported_loader_version(&after.version)
            || !self.matches(&after) || raw_before.is_none() || !raw_target_ok
            || !after.plugins.iter().any(|p| p.name == target.name && p.version.as_ref() == Some(&target.version))
            || after.memory_disabled.len() != self.before.memory_disabled.len()
            || self.before.memory_disabled.iter().any(|(name, old)| {
                name != &target.name && after.memory_disabled.get(name) != Some(old)
            })
        {
            return target.mismatch(&after);
        }
        Outcome::Verified(after)
    }

    async fn check_local(&self) -> Result<(), Failure> {
        if let Change::Lifecycle(target) = &self.change {
            // enable_plugin searches the disk by manifest name. Recheck the
            // native inventory and reject ambiguous or incomplete scans.
            let local = tokio::task::spawn_blocking(|| {
                let dirs = directories::BaseDirs::new().ok_or(Failure::Unavailable)?;
                check_manifest_dirs(dirs.home_dir())?;
                Ok::<_, Failure>(Inventory::scan())
            })
            .await
            .map_err(|_| Failure::Session)??;
            target.verify_local(&local)?;
        }
        check_session().await
    }

    async fn apply_on(
        &self,
        socket: &mut Socket,
        gate: impl Future<Output = Result<(), Failure>>,
        write_limit: Duration,
        event_limit: Duration,
    ) -> Result<Outcome, Failure> {
        if let Change::Lifecycle(target) = &self.change { target.check_policy()?; }
        let mut wire = Wire {
            socket,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: false,
        };
        timeout(READ_TIMEOUT, async {
            if wire.snapshot().await? != self.before {
                return Err(Failure::Unavailable);
            }
            // Events have no transaction ID. During the native checks a
            // lifecycle event invalidates the plan, even if it would match
            // the expected event for the write we have not sent yet.
            tokio::pin!(gate);
            loop {
                tokio::select! {
                    biased;
                    incoming = wire.receive(None) => { incoming?; }
                    result = &mut gate => break result,
                }
            }
        })
        .await
        .map_err(|_| Failure::Timeout)??;
        if let Change::Lifecycle(target) = &self.change {
            target.check_policy()?; // quarantine may have changed during the native gate
            wire.expected = Some(target);
        }
        let write = async {
            if !wire.call(Request::Write(&self.change)).await?.is_null() {
                return Err(Failure::Invalid);
            }
            if let Some(target) = wire.expected {
                // reload_plugin puts an item on a queue. Its null reply alone
                // is never evidence of a completed import.
                let wait = async {
                    while !wire.observed && wire.expected.is_some() {
                        wire.receive(None).await?;
                    }
                    Ok::<_, Failure>(())
                };
                match timeout(event_limit, wait).await {
                    Ok(result) => result?,
                    Err(_) if target.operation == Operation::Reload => return Ok(Outcome::Queued),
                    // An acknowledged enable/disable without the event cannot pass.
                    // Still read the inventory once, to report the mismatch without retrying.
                    Err(_) => {},
                }
                wire.expected = None;
            }
            let observed_lifecycle_event = wire.observed;
            let after = wire.snapshot().await?;
            Ok(self.confirm_runtime_receipt(after, observed_lifecycle_event))
        };
        Ok(match timeout(write_limit, write).await {
            Ok(Ok(outcome)) => outcome,
            _ => Outcome::Unknown,
        })
    }

    fn matches(&self, after: &Snapshot) -> bool {
        let mut expected = self.before.settings.clone();
        match &self.change {
            Change::Order(names) => expected.order.clone_from(names),
            Change::Hidden(names) => expected.hidden.clone_from(names),
            Change::Alphabetical(value) => expected.alphabetical = *value,
            Change::Lifecycle(target) => match target.operation {
                Operation::Disable if !expected.disabled.contains(&target.name) => {
                    // Decky may insert the new name anywhere. Siblings retain exact order.
                    let mut saved = after.settings.disabled.clone();
                    let Some(i) = saved.iter().position(|name| name == &target.name) else { return false; };
                    saved.remove(i);
                    if saved != expected.disabled { return false; }
                    expected.disabled.clone_from(&after.settings.disabled);
                }
                Operation::Enable
                    if expected.disabled.contains(&target.name)
                        || self.before.memory_disabled.get(&target.name) == Some(&true) =>
                {
                    expected.disabled.retain(|name| name != &target.name);
                }
                Operation::Disable | Operation::Enable => return false,
                Operation::Reload => {}
            },
        }
        self.before.version == after.version
            && after.settings == expected
            && self.before.plugins.len() == after.plugins.len()
            && self.before.plugins.iter().all(|old| {
                let disabled = match &self.change {
                    Change::Lifecycle(target) if old.name == target.name => target.operation == Operation::Disable,
                    _ => old.disabled,
                };
                after
                    .plugins
                    .iter()
                    .any(|p| p.name == old.name && p.version == old.version && p.disabled == disabled)
            })
    }
}

// Decky's browser.find_plugin_folder searches *all* directories by name.
// Inventory::scan deliberately skips dot entries. A shadow installation
// there could otherwise be started in place of the approved plugin.
fn check_manifest_dirs(home: &std::path::Path) -> Result<(), Failure> {
    use std::fs;
    let homebrew = home.join("homebrew");
    let plugins = homebrew.join("plugins");
    for dir in [&homebrew, &plugins] {
        if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
            return Err(Failure::Unavailable);
        }
    }
    for (i, item) in fs::read_dir(plugins).map_err(|_| Failure::Unavailable)?.enumerate() {
        if i >= MAX_PLUGINS * 4 {
            return Err(Failure::Unavailable);
        }
        let item = item.map_err(|_| Failure::Unavailable)?;
        let kind = item.file_type().map_err(|_| Failure::Unavailable)?;
        if kind.is_symlink() {
            return Err(Failure::Unavailable);
        }
        if kind.is_dir() && item.file_name().as_encoded_bytes().starts_with(b".") {
            match fs::symlink_metadata(item.path().join("plugin.json")) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err(Failure::Unavailable),
            }
        }
    }
    Ok(())
}

impl Target {
    fn check_policy(&self) -> Result<(), Failure> {
        if is_npu_protected_target(&self.name)
            || (self.operation != Operation::Disable && (self.root || super::super::management::plugin_is_quarantined(&self.name)))
        { return Err(Failure::Rejected); }
        Ok(())
    }

    fn verify_local(&self, local: &Inventory) -> Result<(), Failure> {
        if local.unavailable || local.truncated || local.unreadable != 0 {
            return Err(Failure::Unavailable);
        }
        let mut matching = local.plugins.iter().filter(|p| p.name == self.name);
        let plugin = matching.next().ok_or(Failure::Unavailable)?;
        if matching.next().is_some()
            || plugin.version.as_deref() != Some(&self.version)
            || plugin.root != self.root
            || plugin.api_version != self.api
        {
            return Err(Failure::Version);
        }
        Ok(())
    }
}

/// Post-commit Decky Loader synchronization operations dispatched strictly
/// after a native staged disk commit succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum PostCommitSync {
    Import,
    Reload,
    Uninstall,
}

// Raw lifecycle routes are not a substitute for the scoped power-control path.
fn is_npu_protected_target(value: &str) -> bool {
    super::super::grants::is_npu_plugin(value.trim())
        || super::standard::HostSafetyPolicy::is_forbidden_write_path(value)
}

/// Build the Decky Loader v3.3.1 JSON-RPC frame for post-commit lifecycle sync,
/// unconditionally denying `Odin3 NPU Power` and `/run/vela-npu/power/`.
pub(in super::super) fn post_commit_sync_message(
    op: PostCommitSync,
    plugin_name: &str,
    dir_name: &str,
    id: u64,
) -> Result<Value, Failure> {
    if is_npu_protected_target(plugin_name) || is_npu_protected_target(dir_name) {
        return Err(Failure::Rejected);
    }
    if !valid_label(plugin_name)
        || !valid_label(dir_name)
        || dir_name.contains('/')
        || dir_name.contains('\\')
        || dir_name.contains("..")
    {
        return Err(Failure::Invalid);
    }
    let (route, args) = match op {
        PostCommitSync::Import => ("loader/import_plugins", json!([])),
        PostCommitSync::Reload => ("loader/reload_plugin", json!([plugin_name])),
        PostCommitSync::Uninstall => ("utilities/uninstall_plugin", json!([plugin_name])),
    };
    Ok(json!({
        "type": 0,
        "id": id,
        "route": route,
        "args": args,
    }))
}

// Transport acknowledgement only. The production entry point also reads the
// post-commit inventory below; a null response is not evidence of membership.
async fn sync_after_stage_commit_on(
    socket: &mut Socket,
    op: PostCommitSync,
    plugin_name: &str,
    dir_name: &str,
    limit: Duration,
) -> Result<(), Failure> {
    let id = request_id();
    let payload = post_commit_sync_message(op, plugin_name, dir_name, id)?.to_string();
    if payload.len() > LIMIT {
        return Err(Failure::Invalid);
    }
    timeout(limit, async {
        socket
            .send(Message::Text(payload.into()))
            .await
            .map_err(|_| Failure::Interrupted)?;
        let mut wire = Wire {
            socket,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: true,
        };
        loop {
            if let Some(result) = wire.receive(Some(id)).await? {
                return if result.is_null() { Ok(()) } else { Err(Failure::Invalid) };
            }
        }
    })
    .await
    .map_err(|_| Failure::Timeout)
    .and_then(|inner| inner)
}

// One deadline covers the single lifecycle request and its readback. Never
// replay a lifecycle request on mismatch, timeout, or connection loss.
async fn verified_stage_commit_on(
    socket: &mut Socket, op: PostCommitSync, plugin_name: &str, dir_name: &str, limit: Duration,
) -> Result<(), Failure> {
    timeout(limit, async {
        // There is no expected version here. Never dispatch or acknowledge an
        // unverified reload via the generic import/uninstall path.
        if op == PostCommitSync::Reload { return Err(Failure::Rejected); }
        sync_after_stage_commit_on(socket, op, plugin_name, dir_name, limit).await?;
        let mut wire = Wire {
            socket,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: true,
        };
        let state = wire.snapshot().await?;
        verify_stage_membership(&state, plugin_name, op == PostCommitSync::Import)
    }).await.map_err(|_| Failure::Timeout)?
}

fn verify_stage_membership(state: &Snapshot, plugin_name: &str, expected_present: bool) -> Result<(), Failure> {
    let present = state.plugins().iter().any(|plugin| plugin.name == plugin_name);
    if !is_supported_loader_version(state.loader_version()) || present != expected_present {
        return Err(Failure::Unavailable);
    }
    Ok(())
}

// The write acknowledgement, matching import and inventory readback corroborate
// a Loader write, not successful plugin initialization. Never replay on timeout.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(in super::super) enum ReloadWriteReceipt { ConfirmedBackendUnknown }
async fn staged_reload_write_on(
    socket: &mut Socket, name: &str, dir: &str, version: &str,
    upgrade_source_version: Option<&str>, limit: Duration,
    verify_published: impl Future<Output = Result<(), Failure>>,
    view_active: impl FnOnce() -> bool,
) -> Result<ReloadWriteReceipt, Failure> {
    // Use exactly the same validation as the other staged operations.
    post_commit_sync_message(PostCommitSync::Reload, name, dir, 0)?;
    if !valid_label(version) { return Err(Failure::Version); }
    let target = Target {
        operation: Operation::Reload, name: name.into(), version: version.into(), root: false, api: None,
    };
    target.check_policy()?;
    let mut wire = Wire { socket, expected: None, observed: false, ignore_unsolicited_lifecycle_events: false };
    if let Some(source) = upgrade_source_version {
        if !valid_label(source) { return Err(Failure::Version); }
        // The earlier native confirmation's read precedes disk publication and
        // connection setup. On this authenticated socket, independently require
        // the reviewed old version and both enable bits again. Lifecycle events
        // arriving during this read invalidate the plan; none may be counted
        // as an import for the write that has not been sent. This is not a
        // Loader worker identity or health witness.
        let state = timeout(READ_TIMEOUT, wire.snapshot()).await.map_err(|_| Failure::Timeout)??;
        if !state.lists_enabled_version(name, source) {
            return Err(Failure::Unavailable);
        }
    }
    // The disk witness must still describe the exact package authorized by the
    // original native review, after connection and the independent source read.
    // As in Plan::apply_on, consume incoming events while awaiting this bounded
    // read-only gate. A matching import seen here is still not our reload.
    timeout(READ_TIMEOUT, async {
        tokio::pin!(verify_published);
        loop {
            tokio::select! {
                biased;
                incoming = wire.receive(None) => { incoming?; }
                result = &mut verify_published => break result,
            }
        }
    }).await.map_err(|_| Failure::Timeout)??;
    let id = request_id();
    let frame = post_commit_sync_message(PostCommitSync::Reload, name, dir, id)?;
    timeout(limit, async {
        target.check_policy()?;
        if !view_active() { return Err(Failure::Session); }
        wire.expected = Some(&target);
        wire.socket.send(Message::Text(frame.to_string().into())).await.map_err(|_| Failure::Interrupted)?;
        loop {
            if let Some(result) = wire.receive(Some(id)).await? {
                if !result.is_null() { return Err(Failure::Invalid); }
                break;
            }
        }
        while !wire.observed && wire.expected.is_some() {
            wire.receive(None).await?;
        }
        wire.expected = None;
        if !wire.observed {
            return Err(Failure::Unavailable);
        }
        let state = wire.snapshot().await?;
        if !state.lists_enabled_version(name, version) {
            return Err(Failure::Unavailable);
        }
        Ok(ReloadWriteReceipt::ConfirmedBackendUnknown)
    }).await.map_err(|_| Failure::Timeout)?
}

pub(in super::super) async fn staged_reload_write(
    name: &str, dir: &str, version: &str, upgrade_source_version: Option<&str>,
    verify_published: impl Future<Output = Result<(), Failure>>,
    view_active: impl FnOnce() -> bool,
) -> Result<ReloadWriteReceipt, Failure> {
    protected(async {
        check_session().await?;
        let mut ws = connect_guarded().await?;
        let result = staged_reload_write_on(
            &mut ws, name, dir, version, upgrade_source_version, WRITE_TIMEOUT, verify_published, view_active,
        ).await;
        close(&mut ws).await;
        result
    }).await
}

/// Notify Decky Loader over a short-lived WebSocket connection after an atomic
/// staged disk commit succeeds. Unconditionally refuses `Odin3 NPU Power`.
pub(in super::super) async fn sync_after_stage_commit(
    op: PostCommitSync,
    plugin_name: &str,
    dir_name: &str,
) -> Result<(), Failure> {
    let _ = post_commit_sync_message(op, plugin_name, dir_name, 0)?;
    let plugin_name = plugin_name.to_owned();
    let dir_name = dir_name.to_owned();
    protected(async move {
        let mut ws = connect_guarded().await?;
        let result = verified_stage_commit_on(&mut ws, op, &plugin_name, &dir_name, WRITE_TIMEOUT).await;
        close(&mut ws).await;
        result
    })
    .await
}

/// Allowlisted `DeckyBackend.call` routes that may be invoked from the trusted
/// host runtime after native user confirmation (Contract A4).
pub(in super::super) const ALLOWLISTED_BACKEND_ROUTES: &[&str] = &[
    "loader/get_plugins",
    "utilities/get_user_info",
    "loader/reload_plugin",
];

pub(in super::super) fn is_allowlisted_backend_route(route: &str) -> bool {
    ALLOWLISTED_BACKEND_ROUTES.contains(&route)
}

pub(in super::super) fn validate_backend_call(route: &str, args: &[Value]) -> Result<(), Failure> {
    if !is_allowlisted_backend_route(route) {
        return Err(Failure::Rejected);
    }
    super::standard::validate_allowlisted_backend_route(route, args)
}

async fn call_allowlisted_backend_route_on(
    socket: &mut Socket,
    route: &str,
    args: Vec<Value>,
    limit: Duration,
) -> Result<Value, Failure> {
    validate_backend_call(route, &args)?;
    let id = request_id();
    let payload = json!({"type": 0, "id": id, "route": route, "args": args}).to_string();
    if payload.len() > LIMIT {
        return Err(Failure::Invalid);
    }
    timeout(limit, async {
        socket
            .send(Message::Text(payload.into()))
            .await
            .map_err(|_| Failure::Interrupted)?;
        let mut wire = Wire {
            socket,
            expected: None,
            observed: false,
            ignore_unsolicited_lifecycle_events: true,
        };
        loop {
            if let Some(value) = wire.receive(Some(id)).await? {
                return Ok(value);
            }
        }
    })
    .await
    .map_err(|_| Failure::Timeout)
    .and_then(|inner| inner)
}

/// Dispatch an allowlisted, host-confirmed `DeckyBackend.call` route directly
/// to Decky Loader over a short-lived WebSocket connection (Contract A4).
pub(in super::super) async fn call_allowlisted_backend_route(route: &str, args: Vec<Value>) -> Result<Value, Failure> {
    validate_backend_call(route, &args)?;
    let route = route.to_owned();
    let is_write = route == "loader/reload_plugin";
    let limit = if is_write { WRITE_TIMEOUT } else { READ_TIMEOUT };
    protected(async move {
        let mut ws = connect_guarded().await?;
        let result = call_allowlisted_backend_route_on(&mut ws, &route, args, limit).await;
        close(&mut ws).await;
        result
    })
    .await
}

async fn connect_guarded() -> Result<Socket, Failure> {
    super::standard::check_guarded_connect_backoff(std::time::Instant::now())?;
    let result = timeout(READ_TIMEOUT, connect())
        .await
        .map_err(|_| Failure::Timeout)
        .and_then(|inner| inner);
    super::standard::record_guarded_connect_outcome(&result, false, std::time::Instant::now());
    result
}

pub(in super::super) async fn inspect() -> Result<Snapshot, Failure> {
    protected(async {
        super::standard::check_guarded_connect_backoff(std::time::Instant::now())?;
        let result = timeout(READ_TIMEOUT, async {
            let mut socket = connect().await?;
            let result = Wire {
                socket: &mut socket,
                expected: None,
                observed: false,
                ignore_unsolicited_lifecycle_events: false,
            }
            .snapshot()
            .await;
            close(&mut socket).await;
            result
        })
        .await
        .map_err(|_| Failure::Timeout)
        .and_then(|inner| inner);
        super::standard::record_guarded_connect_outcome(&result, false, std::time::Instant::now());
        result
    })
    .await
}

async fn protected<T>(query: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    if !super::standard::HostSafetyPolicy::local_surface() {
        return Err(Failure::Session);
    }
    let _lease = CONNECTION.try_lock().map_err(|_| Failure::Busy)?;
    query.with_subscriber(tracing::subscriber::NoSubscriber::default()).await
}

async fn close(socket: &mut Socket) {
    let _ = timeout(Duration::from_millis(300), socket.close(None)).await;
}

enum Request<'a> {
    Version,
    Plugins,
    Order,
    Hidden,
    Disabled,
    Alphabetical,
    Write(&'a Change),
}

impl Request<'_> {
    fn is_read_only(&self) -> bool {
        !matches!(self, Self::Write(_))
    }

    fn route(&self) -> &'static str {
        match self {
            Self::Version => "updater/get_version_info",
            Self::Plugins => "loader/get_plugins",
            Self::Order | Self::Hidden | Self::Disabled | Self::Alphabetical => "utilities/settings/get",
            Self::Write(change) => match change {
                Change::Order(_) | Change::Hidden(_) | Change::Alphabetical(_) => "utilities/settings/set",
                Change::Lifecycle(target) => match target.operation {
                    Operation::Enable => "utilities/enable_plugin",
                    Operation::Disable => "utilities/disable_plugin",
                    Operation::Reload => "loader/reload_plugin",
                },
            },
        }
    }

    fn message(self, id: u64) -> Value {
        let route = self.route();
        let args = match self {
            Self::Version => json!([]),
            Self::Plugins => return inventory_call(id),
            Self::Order => json!(["pluginOrder", []]),
            Self::Hidden => json!(["hiddenPlugins", []]),
            Self::Disabled => json!(["disabled_plugins", []]),
            Self::Alphabetical => json!(["sortPlugins", false]),
            Self::Write(change) => match change {
                Change::Order(names) => json!(["pluginOrder", names]),
                Change::Hidden(names) => json!(["hiddenPlugins", names]),
                Change::Alphabetical(enabled) => json!(["sortPlugins", enabled]),
                Change::Lifecycle(target) => json!([target.name]),
            },
        };
        json!({"type":0, "id":id, "route":route, "args":args})
    }
}

fn names(value: Value) -> Result<Vec<String>, Failure> {
    let names: Vec<String> = serde_json::from_value(value).map_err(|_| Failure::Invalid)?;
    let mut seen = HashSet::new();
    if names.len() > MAX_NAMES || names.iter().any(|n| !valid_label(n) || !seen.insert(n)) {
        return Err(Failure::Invalid);
    }
    Ok(names)
}

struct Wire<'a> {
    socket: &'a mut Socket,
    expected: Option<&'a Target>,
    observed: bool,
    ignore_unsolicited_lifecycle_events: bool,
}

impl Wire<'_> {
    async fn snapshot(&mut self) -> Result<Snapshot, Failure> {
        let info = self.call_read_only(Request::Version).await?;
        let version = info["current"]
            .as_str()
            .filter(|s| valid_label(s))
            .ok_or(Failure::Version)?
            .to_owned();
        let loaded = decode_inventory(self.call_read_only(Request::Plugins).await?)?;
        if loaded.len() > MAX_PLUGINS {
            return Err(Failure::Invalid);
        }
        let settings = Settings {
            order: names(self.call_read_only(Request::Order).await?)?,
            hidden: names(self.call_read_only(Request::Hidden).await?)?,
            disabled: names(self.call_read_only(Request::Disabled).await?)?,
            alphabetical: self
                .call_read_only(Request::Alphabetical)
                .await?
                .as_bool()
                .ok_or(Failure::Invalid)?,
        };
        let memory_disabled = loaded.iter().map(|p| (p.name.clone(), p.disabled)).collect();
        let mut plugins: Vec<_> = loaded
            .into_iter()
            .map(|plugin| Entry {
                hidden: settings.hidden.contains(&plugin.name),
                disabled: plugin.disabled || settings.disabled.contains(&plugin.name),
                name: plugin.name,
                version: plugin.version,
            })
            .collect();
        if settings.alphabetical {
            // Approximate the JS localeCompare ordering without modifying
            // the persisted manual order. The host can apply locale collation.
            plugins.sort_by_cached_key(|p| p.name.to_lowercase());
        } else {
            plugins.sort_by_cached_key(|p| settings.order.iter().position(|n| *n == p.name));
        }
        Ok(Snapshot {
            version,
            plugins,
            memory_disabled,
            settings,
        })
    }

    async fn call_read_only(&mut self, request: Request<'_>) -> Result<Value, Failure> {
        if !request.is_read_only() || !super::is_read_only_probe_route(request.route()) {
            return Err(Failure::Rejected);
        }
        self.call(request).await
    }

    async fn call(&mut self, request: Request<'_>) -> Result<Value, Failure> {
        let id = request_id();
        let text = request.message(id).to_string();
        if text.len() > LIMIT {
            return Err(Failure::Invalid);
        }
        self.socket
            .send(Message::Text(text.into()))
            .await
            .map_err(|_| Failure::Interrupted)?;
        loop {
            if let Some(result) = self.receive(Some(id)).await? {
                return Ok(result);
            }
        }
    }

    async fn receive(&mut self, active: Option<u64>) -> Result<Option<Value>, Failure> {
        let text = match self.socket.next().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_))) => {
                self.socket.flush().await.map_err(|_| Failure::Interrupted)?;
                return Ok(None);
            }
            Some(Ok(Message::Pong(_))) => return Ok(None),
            _ => return Err(Failure::Interrupted),
        };
        let mut msg: Value = serde_json::from_str(&text).map_err(|_| Failure::Invalid)?;
        let kind = msg["type"].as_i64().ok_or(Failure::Invalid)?;
        if kind == 5 {
            if matches!(
                msg["event"].as_str(),
                Some("loader/import_plugin" | "loader/unload_plugin" | "loader/disable_plugin")
            ) {
                if self.ignore_unsolicited_lifecycle_events && self.expected.is_none() {
                    return Ok(None);
                }
                let target = self.expected.ok_or(Failure::Interrupted)?;
                let event = if target.operation == Operation::Disable {
                    "loader/disable_plugin"
                } else {
                    "loader/import_plugin"
                };
                // A normal v3 reload may announce the old instance unloading
                // before the replacement is imported. This is not confirmation.
                if !self.observed && target.operation == Operation::Reload
                    && msg["event"] == "loader/unload_plugin" && msg["args"][0] == target.name
                {
                    return Ok(None);
                }
                if self.observed
                    || msg["event"] != event
                    || msg["args"][0] != target.name
                    || (target.operation != Operation::Disable && msg["args"][1] != target.version)
                {
                    // Another lifecycle event makes causality unknowable. Disarm the
                    // receipt and gather readback only; a later event cannot redeem it.
                    self.expected = None;
                    self.observed = false;
                    return Ok(None);
                }
                self.observed = true;
            }
            return Ok(None);
        }
        let Some(raw_id) = msg.get("id").filter(|v| !v.is_null()) else {
            // Tolerate benign id-less broadcasts/notifications from Decky
            // Loader v3.3.1, while still rejecting malformed id-less replies.
            if matches!(kind, 1 | -1 | 2) {
                return Err(Failure::Invalid);
            }
            return Ok(None);
        };
        let id = raw_id.as_u64().ok_or(Failure::Invalid)?;
        if active != Some(id) {
            return Ok(None);
        }
        let result = match kind {
            1 if msg.get("result").is_some() => Ok(Some(msg["result"].take())),
            -1 => Err(Failure::Rejected),
            2 => Err(Failure::Interrupted),
            _ => return Err(Failure::Invalid),
        };
        self.socket
            .send(Message::Text(acknowledge(id).to_string().into()))
            .await
            .map_err(|_| Failure::Interrupted)?;
        result
    }
}

#[cfg(test)]
pub(in super::super) mod tests;

#[cfg(test)]
mod stage_inventory_receipt_tests {
    use super::*;

    fn inventory(version: &str, names: &[&str]) -> Snapshot {
        Snapshot {
            version: version.to_owned(),
            memory_disabled: names.iter().map(|n| ((*n).to_owned(), true)).collect(),
            plugins: names.iter().map(|name| Entry {
                name: (*name).to_owned(), version: None, hidden: false, disabled: true,
            }).collect(),
            settings: Settings { order: vec![], hidden: vec![], disabled: vec![], alphabetical: false },
        }
    }

    #[test]
    fn lifecycle_receipts_require_the_matching_event_exact_persistence_and_unchanged_siblings() {
        for operation in [Operation::Enable, Operation::Disable, Operation::Reload] {
            let mut before = inventory("v3.3.1", &["Selected", "Sibling"]);
            let original = operation == Operation::Enable;
            before.memory_disabled.insert("Selected".into(), original);
            before.plugins[0].disabled = original;
            before.plugins[0].version = Some("1".into());
            if original { before.settings.disabled.push("Selected".into()); }
            let mut after = before.clone();
            let disabled = operation == Operation::Disable;
            after.settings.disabled = if disabled { vec!["Selected".into()] } else { Vec::new() };
            after.plugins[0].disabled = disabled;
            after.memory_disabled.insert("Selected".into(), disabled);
            let target = Target { operation, name: "Selected".into(), version: "1".into(), root: false, api: Some(1) };
            let plan = Plan { before, change: Change::Lifecycle(target) };
            assert!(matches!(plan.confirm_runtime_receipt(after.clone(), true), Outcome::Verified(_)));
            assert!(matches!(plan.confirm_runtime_receipt(after.clone(), false), Outcome::ReadbackMismatch(_)));
            let mut lag = after.clone();
            lag.memory_disabled.insert("Selected".into(), !disabled);
            let result = plan.confirm_runtime_receipt(lag, true);
            assert!(if disabled { matches!(result, Outcome::Verified(_)) } else { matches!(result, Outcome::ReadbackMismatch(_)) });
            let mut sibling = after.clone();
            sibling.memory_disabled.insert("Sibling".into(), false);
            assert!(matches!(plan.confirm_runtime_receipt(sibling, true), Outcome::ReadbackMismatch(_)));
            let mut settings_drift = after.clone();
            settings_drift.settings.hidden.push("Sibling".into());
            assert!(matches!(plan.confirm_runtime_receipt(settings_drift, true), Outcome::ReadbackMismatch(_)));
            let mut bad_version = after.clone();
            bad_version.version = "v3.3.0".into();
            assert!(matches!(plan.confirm_runtime_receipt(bad_version, true), Outcome::ReadbackMismatch(_)));
            after.memory_disabled.remove("Selected");
            assert!(matches!(plan.confirm_runtime_receipt(after, true), Outcome::ReadbackMismatch(_)));
        }
    }

    // Raw, in-process WS peers: never resolve a loader address or touch the handheld.
    // get_plugins deliberately stays false for the selected plugin in both directions.
    #[tokio::test]
    async fn qa_v8_static_get_plugins_round_trip_and_fail_closed_replays() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;

        async fn next(peer: &mut Socket) -> Value {
            let frame = peer.next().await.unwrap().unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }
        async fn send(peer: &mut Socket, value: Value) {
            peer.send(Message::Text(value.to_string().into())).await.unwrap();
        }
        async fn expect(peer: &mut Socket, route: &str, args: Value) -> u64 {
            let value = next(peer).await;
            let id = value["id"].as_u64().unwrap();
            assert_eq!(value, json!({"type":0,"id":id,"route":route,"args":args}));
            id
        }
        async fn reply(peer: &mut Socket, id: u64, result: Value) {
            send(peer, json!({"type":1,"id":id,"result":result})).await;
            assert_eq!(next(peer).await, json!({"type":3,"id":id}));
        }
        async fn snapshot(peer: &mut Socket, s: &Snapshot) {
            let raw: Vec<_> = s.plugins.iter().filter_map(|p| {
                s.memory_disabled.get(&p.name).map(|bit| {
                    json!({"name":p.name,"version":p.version,"load_type":1,"disabled":bit})
                })
            }).collect();
            for (route, args, result) in [
                ("updater/get_version_info", json!([]), json!({"current":s.version})),
                ("loader/get_plugins", json!([]), json!(raw)),
                ("utilities/settings/get", json!(["pluginOrder",[]]), json!(s.settings.order)),
                ("utilities/settings/get", json!(["hiddenPlugins",[]]), json!(s.settings.hidden)),
                ("utilities/settings/get", json!(["disabled_plugins",[]]), json!(s.settings.disabled)),
                ("utilities/settings/get", json!(["sortPlugins",false]), json!(s.settings.alphabetical)),
            ] {
                let id = expect(peer, route, args).await;
                reply(peer, id, result).await;
            }
        }

        #[derive(Copy, Clone)]
        enum Event { Match, Missing, WrongTarget }

        async fn replay(before: &Snapshot, after: &Snapshot, op: Operation, event: Event) -> Outcome {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
            let (client, server) = (client.unwrap(), server.unwrap().0);
            client.set_nodelay(true).unwrap();
            server.set_nodelay(true).unwrap();
            let mut socket = Socket::from_raw_socket(client, Role::Client, None).await;
            let mut peer = Socket::from_raw_socket(server, Role::Server, None).await;
            let target = Target { operation: op, name:"Selected".into(), version:"1".into(), root:false, api:Some(1) };
            let plan = Plan { before: before.clone(), change: Change::Lifecycle(target) };
            let server = async {
                snapshot(&mut peer, before).await;
                let (route, ext, args) = match op {
                    Operation::Disable => ("utilities/disable_plugin", "loader/disable_plugin", json!(["Selected"])),
                    Operation::Enable => ("utilities/enable_plugin", "loader/import_plugin", json!(["Selected","1"])),
                    Operation::Reload => ("loader/reload_plugin", "loader/import_plugin", json!(["Selected","1"])),
                };
                let id = expect(&mut peer, route, json!(["Selected"])).await;
                match event {
                    Event::Match => send(&mut peer, json!({"type":5,"event":ext,"args":args})).await,
                    Event::WrongTarget => send(&mut peer, json!({"type":5,"event":ext,"args":["Sibling"]})).await,
                    Event::Missing => {},
                }
                reply(&mut peer, id, Value::Null).await;
                snapshot(&mut peer, after).await;
            };
            let run = plan.apply_on(&mut socket, async { Ok(()) }, Duration::from_secs(3), Duration::from_millis(100));
            let (outcome, ()) = timeout(Duration::from_secs(5), async { tokio::join!(run, server) })
                .await.expect("offline lifecycle replay stalled");
            outcome.unwrap()
        }

        let mut enabled = inventory("v3.3.1", &["Selected", "Sibling"]);
        for p in &mut enabled.plugins { p.version = Some("1".into()); p.disabled = false; }
        for bit in enabled.memory_disabled.values_mut() { *bit = false; }
        let mut disabled = enabled.clone();
        disabled.settings.disabled.push("Selected".into());
        disabled.plugins[0].disabled = true;
        let Outcome::Verified(receipt) = replay(&enabled, &disabled, Operation::Disable, Event::Match).await else {
            panic!("verified event and exact persisted disable must win over the stale target bit");
        };
        assert_eq!(receipt, disabled);
        let Outcome::Verified(back) = replay(&receipt, &enabled, Operation::Enable, Event::Match).await else {
            panic!("exact import and persisted enable did not round trip");
        };
        assert_eq!(back, enabled);
        assert!(matches!(replay(&back, &enabled, Operation::Reload, Event::Match).await, Outcome::Verified(_)));
        assert!(matches!(replay(&enabled, &disabled, Operation::Disable, Event::Missing).await, Outcome::ReadbackMismatch(_)));
        assert!(matches!(replay(&enabled, &disabled, Operation::Disable, Event::WrongTarget).await, Outcome::ReadbackMismatch(_)));
        assert!(matches!(replay(&enabled, &enabled, Operation::Disable, Event::Match).await, Outcome::ReadbackMismatch(_)));
        let mut drift = disabled.clone();
        drift.memory_disabled.insert("Sibling".into(), true);
        assert!(matches!(replay(&enabled, &drift, Operation::Disable, Event::Match).await, Outcome::ReadbackMismatch(_)));
        drift = disabled.clone();
        drift.settings.hidden.push("Sibling".into());
        assert!(matches!(replay(&enabled, &drift, Operation::Disable, Event::Match).await, Outcome::ReadbackMismatch(_)));
        drift = disabled;
        drift.memory_disabled.remove("Selected");
        assert!(matches!(replay(&enabled, &drift, Operation::Disable, Event::Match).await, Outcome::ReadbackMismatch(_)));

        // Even a pre-built plan for the protected plugin cannot emit a single WS frame.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
        let mut socket = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut peer = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        for op in [Operation::Enable, Operation::Disable, Operation::Reload] {
            let plan = Plan { before: enabled.clone(), change: Change::Lifecycle(Target {
                operation: op, name: "Odin3 NPU Power".into(), version: "1".into(), root: false, api: Some(1),
            }) };
            assert!(matches!(plan.apply_on(&mut socket, async { Ok(()) }, READ_TIMEOUT, EVENT_TIMEOUT).await,
                Err(Failure::Rejected)));
        }
        assert!(timeout(Duration::from_millis(25), peer.next()).await.is_err());
    }

    #[test]
    fn unprivileged_lifecycle_can_stop_but_not_activate_root_plugins() {
        for operation in [Operation::Enable, Operation::Disable, Operation::Reload] {
            let target = Target { operation, name: "Ordinary root fixture".into(), version: "1".into(), root: true, api: Some(1) };
            assert_eq!(target.check_policy(), if operation == Operation::Disable { Ok(()) } else { Err(Failure::Rejected) });
        }
    }

    #[test]
    fn protected_names_never_pass_final_lifecycle_gate_even_for_an_already_built_plan() {
        for name in ["Odin3 NPU Power", "odin3-npu-power"] {
            for operation in [Operation::Enable, Operation::Disable, Operation::Reload] {
                let target = Target { operation, name: name.into(), version: "0.1.1".into(), root: false, api: Some(1) };
                assert_eq!(target.check_policy(), Err(Failure::Rejected));
            }
        }
    }

    #[test]
    fn import_needs_exact_name_in_loader_inventory() {
        assert_eq!(verify_stage_membership(&inventory("v3.3.1", &["Fixture"]), "Fixture", true), Ok(()));
        for names in [&[][..], &["fixture"][..], &["Other"][..]] {
            assert_eq!(verify_stage_membership(&inventory("v3.3.1", names), "Fixture", true), Err(Failure::Unavailable));
        }
    }

    #[test]
    fn uninstall_needs_target_absent_not_empty_inventory() {
        for names in [&[][..], &["Other"][..], &["fixture"][..]] {
            assert_eq!(verify_stage_membership(&inventory("v3.3.1", names), "Fixture", false), Ok(()));
        }
        assert_eq!(verify_stage_membership(&inventory("v3.3.1", &["Fixture"]), "Fixture", false), Err(Failure::Unavailable));
    }

    // Ephemeral loopback peer, never the installed Loader. Each transcript
    // allows one lifecycle request, then only the six bounded inventory reads.
    #[tokio::test]
    async fn null_ack_is_followed_by_inventory_on_the_same_socket() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;
        const LIMIT_TEST: Duration = Duration::from_secs(4);

        for (op, name_in_loader, expected) in [
            (PostCommitSync::Import, "Fixture", Ok(())),
            (PostCommitSync::Import, "fixture", Err(Failure::Unavailable)),
            (PostCommitSync::Uninstall, "Other", Ok(())),
            (PostCommitSync::Uninstall, "Fixture", Err(Failure::Unavailable)),
        ] {
            timeout(LIMIT_TEST, async {
                let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                let (client, server) = tokio::join!(TcpStream::connect(listener.local_addr().unwrap()), listener.accept());
                let mut client = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
                let mut peer = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
                let (route, args) = if op == PostCommitSync::Import {
                    ("loader/import_plugins", json!([]))
                } else {
                    ("utilities/uninstall_plugin", json!(["Fixture"]))
                };
                let serve = async {
                    for (route, args, value) in [
                        (route, args, Value::Null),
                        ("updater/get_version_info", json!([]), json!({"current":"v3.3.1"})),
                        ("loader/get_plugins", json!([]), json!([{"name":name_in_loader,"version":"1","load_type":1,"disabled":false}])),
                        ("utilities/settings/get", json!(["pluginOrder", []]), json!([])),
                        ("utilities/settings/get", json!(["hiddenPlugins", []]), json!([])),
                        ("utilities/settings/get", json!(["disabled_plugins", []]), json!([])),
                        ("utilities/settings/get", json!(["sortPlugins", false]), json!(false)),
                    ] {
                        let frame = peer.next().await.unwrap().unwrap();
                        let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                        let id = request["id"].as_u64().unwrap();
                        assert_eq!(request, json!({"type":0,"id":id,"route":route,"args":args}));
                        peer.send(Message::Text(json!({"type":1,"id":id,"result":value}).to_string().into())).await.unwrap();
                        let ack = peer.next().await.unwrap().unwrap();
                        assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"type":3,"id":id}));
                    }
                };
                let (result, ()) = tokio::join!(verified_stage_commit_on(&mut client, op, "Fixture", "fixture", LIMIT_TEST), serve);
                assert_eq!(result, expected);
            }).await.expect("offline Loader transcript stalled");
        }
    }

    #[test]
    fn unsupported_loader_is_not_evidence_of_removal() {
        assert_eq!(verify_stage_membership(&inventory("v2.9.0", &[]), "Fixture", false), Err(Failure::Unavailable));
    }
}

#[cfg(test)]
mod version_compat_tests {
    use super::*;

    #[test]
    fn loader_version_accepts_v3_3_1_plus_and_rejects_older_or_other_majors() {
        for accepted in ["v3.3.1", "3.3.1", "v3.3.2", "3.3.9", "v3.4.0", "3.4.0", "v3.10.0-beta.1"] {
            assert!(is_supported_loader_version(accepted), "expected {accepted} to be accepted");
        }
        for rejected in ["v2.9.0", "2.9.0", "v3.3.0", "3.2.9", "v4.0.0", "3.3", "invalid", ""] {
            assert!(!is_supported_loader_version(rejected), "expected {rejected} to be rejected");
        }
    }

    #[test]
    fn allowlisted_backend_routes_reject_arbitrary_and_npu_reload() {
        for route in ALLOWLISTED_BACKEND_ROUTES {
            assert!(is_allowlisted_backend_route(route));
            assert!(validate_backend_call(route, &[]).is_ok());
        }
        for blocked in [
            "utilities/settings/set",
            "utilities/disable_plugin",
            "loader/unload_plugin",
            "arbitrary/route",
            "utilities/install_plugin",
            "utilities/install_plugins",
            "utilities/confirm_plugin_install",
            "utilities/cancel_plugin_install",
        ] {
            assert!(!is_allowlisted_backend_route(blocked));
            assert!(matches!(validate_backend_call(blocked, &[]), Err(Failure::Rejected)));
        }
        assert!(matches!(
            validate_backend_call("loader/reload_plugin", &[json!("Odin3 NPU Power")]),
            Err(Failure::Rejected)
        ));
        assert!(validate_backend_call("loader/reload_plugin", &[json!("Decky Clash ARM64")]).is_ok());
        assert!(matches!(
            validate_backend_call("loader/reload_plugin", &[json!("/run/vela-npu/power/mode")]),
            Err(Failure::Rejected)
        ));
    }
}

#[cfg(test)]
mod loader_health_tests {
    use super::*;

    fn snapshot_with_states(version: &str) -> Snapshot {
        let mut memory_disabled = std::collections::BTreeMap::new();
        memory_disabled.insert("EnabledPlugin".into(), false);
        memory_disabled.insert("DisabledPlugin".into(), true);
        memory_disabled.insert("SplitSavedDisabled".into(), false);
        memory_disabled.insert("SplitMemoryDisabled".into(), true);
        Snapshot {
            version: version.into(),
            plugins: vec![
                Entry {
                    name: "EnabledPlugin".into(),
                    version: Some("1.0.0".into()),
                    hidden: false,
                    disabled: false,
                },
                Entry {
                    name: "DisabledPlugin".into(),
                    version: Some("1.0.0".into()),
                    hidden: true,
                    disabled: true,
                },
                Entry {
                    name: "SplitSavedDisabled".into(),
                    version: Some("2.0.0".into()),
                    hidden: false,
                    disabled: true,
                },
                Entry {
                    name: "SplitMemoryDisabled".into(),
                    version: Some("3.0.0".into()),
                    hidden: false,
                    disabled: true,
                },
            ],
            memory_disabled,
            settings: Settings {
                order: vec![],
                hidden: vec!["DisabledPlugin".into()],
                disabled: vec!["DisabledPlugin".into(), "SplitSavedDisabled".into(), "UninstalledSaved".into()],
                alphabetical: false,
            },
        }
    }

    #[test]
    fn plugin_loader_state_distinguishes_consistent_split_mismatch_and_absent() {
        let snap = snapshot_with_states("v3.3.1");
        assert_eq!(
            snap.plugin_loader_state("EnabledPlugin", Some("1.0.0")),
            PluginLoaderState::EnabledConsistent
        );
        assert_eq!(
            snap.plugin_loader_state("EnabledPlugin", Some("2.0.0")),
            PluginLoaderState::VersionMismatch
        );
        assert_eq!(
            snap.plugin_loader_state("DisabledPlugin", Some("1.0.0")),
            PluginLoaderState::DisabledConsistent
        );
        assert_eq!(
            snap.plugin_loader_state("SplitSavedDisabled", Some("2.0.0")),
            PluginLoaderState::StateInconsistent {
                memory_disabled: false,
                saved_disabled: true,
            }
        );
        assert_eq!(
            snap.plugin_loader_state("SplitMemoryDisabled", Some("3.0.0")),
            PluginLoaderState::StateInconsistent {
                memory_disabled: true,
                saved_disabled: false,
            }
        );
        assert_eq!(
            snap.plugin_loader_state("AbsentPlugin", Some("1.0.0")),
            PluginLoaderState::NotListed
        );
    }

    #[test]
    fn loader_health_reports_counts_inconsistent_plugins_and_never_claims_backend_verified() {
        let snap = snapshot_with_states("v3.3.1");
        let health = snap.loader_health();
        assert_eq!(health.loader_version, "v3.3.1");
        assert!(health.version_supported);
        assert_eq!(health.total_plugins, 4);
        assert_eq!(health.enabled_plugins, 1);
        assert_eq!(health.disabled_plugins, 1);
        assert_eq!(health.hidden_plugins, 1);
        assert_eq!(
            health.inconsistent_plugins,
            vec!["SplitMemoryDisabled".to_owned(), "SplitSavedDisabled".to_owned()]
        );
        assert!(
            !health.backend_health_verified,
            "Loader catalog metadata must never claim verified backend health"
        );

        let unsupported = snapshot_with_states("v3.3.0").loader_health();
        assert!(!unsupported.version_supported);
        assert!(!unsupported.backend_health_verified);
    }
}
