//! Permission-gated compatibility tool management and safety validation.
//!
//! Read-only is the strict default. Write operations (per-game tool selection,
//! global default selection, custom tool install/overwrite, and custom tool
//! removal) must pass explicit policy, active-session protection, missing/invalid
//! tool detection with clear fallback notices, strict `compatibilitytools.d`
//! path confinement (no traversal or symlinks), and per-operation permission
//! verification before any mutation runs.

use model::AppId;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

const MAX_TOOL_NAME_BYTES: usize = 96;
const MAX_URL_BYTES: usize = 2048;
const MAX_WALK_DEPTH: usize = 16;
const MAX_WALK_ENTRIES: usize = 8192;

const INSTALLABLE_FLAVORS: [&str; 4] = [
    "ProtonGE",
    "Luxtorpeda",
    "Boxtron",
    "SteamTinkerLaunch",
];

const GITHUB_HOSTS: [&str; 5] = [
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "raw.githubusercontent.com",
];

/// Write-access mode for compatibility tool management.
/// Read-only is always the strict default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WritePolicy {
    #[default]
    ReadOnly,
    PermissionGated,
}

/// Summary of an installed compatibility tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatToolEntry {
    pub name: String,
    pub display: String,
    pub dir: Option<PathBuf>,
    pub valve_managed: bool,
}

impl From<&local::compat::CompatTool> for CompatToolEntry {
    fn from(tool: &local::compat::CompatTool) -> Self {
        Self {
            name: tool.name.clone(),
            display: tool.display.clone(),
            dir: Some(tool.dir.clone()),
            valve_managed: tool.app_id.is_some(),
        }
    }
}

/// Per-game compatibility tool selection target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolChoice {
    /// Clear the per-game override and inherit the global or automatic default.
    Default,
    /// Force the game's native Linux build (`@native`).
    Native,
    /// Force Windows execution using the default Proton (`@proton`).
    DefaultProton,
    /// Force a specific registered compatibility tool by internal name.
    Named(String),
}

/// Supported Wine Cellar / compatibility tool write actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompatWriteAction {
    SelectAppTool {
        app_id: AppId,
        choice: ToolChoice,
    },
    SetGlobalDefault {
        tool: Option<String>,
    },
    InstallTool {
        flavor: String,
        tag: String,
        dir_name: String,
        release_url: String,
        overwrite: bool,
    },
    RemoveTool {
        tool_name: String,
        dir_name: String,
    },
}

impl CompatWriteAction {
    /// A physical named selection needs the same registration for both scopes.
    /// Clearing the global choice and per-game mode choices do not name a tool.
    pub fn named_selection(&self) -> Option<&str> {
        match self {
            Self::SelectAppTool { choice: ToolChoice::Named(name), .. }
            | Self::SetGlobalDefault { tool: Some(name) } => Some(name),
            _ => None,
        }
    }
}

/// Snapshot of games and compatibility tools currently in active use.
///
/// When `ambiguous` is true (e.g., multiple running launches or an active
/// Windows game whose compatibility tool cannot be definitively determined),
/// destructive actions fail closed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveSession {
    active_apps: BTreeSet<AppId>,
    active_tools: BTreeSet<String>,
    active_dirs: BTreeSet<PathBuf>,
    ambiguous: bool,
}

impl ActiveSession {
    pub fn idle() -> Self {
        Self::default()
    }

    pub fn ambiguous() -> Self {
        Self {
            ambiguous: true,
            ..Self::default()
        }
    }

    pub fn mark_ambiguous(&mut self) {
        self.ambiguous = true;
    }

    pub fn add_active_app(&mut self, app_id: AppId) {
        if app_id != 0 {
            self.active_apps.insert(app_id);
        }
    }

    pub fn add_active_tool_name(&mut self, name: &str) {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            self.active_tools.insert(trimmed.to_ascii_lowercase());
        }
    }

    pub fn add_active_tool_dir(&mut self, dir: &Path) {
        if let Some(leaf) = dir.file_name().and_then(|n| n.to_str()) {
            self.add_active_tool_name(leaf);
        }
        let stored = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if let Some(leaf) = stored.file_name().and_then(|n| n.to_str()) {
            self.add_active_tool_name(leaf);
        }
        self.active_dirs.insert(stored);
    }

    fn add_installed_entry(&mut self, entry: &CompatToolEntry) {
        self.add_active_tool_name(&entry.name);
        self.add_active_tool_name(&safe_display_label(entry));
        if let Some(dir) = &entry.dir {
            self.add_active_tool_dir(dir);
        }
    }

    pub fn is_ambiguous(&self) -> bool {
        self.ambiguous
    }

    pub fn is_app_active(&self, app_id: AppId) -> bool {
        self.ambiguous || (app_id != 0 && self.active_apps.contains(&app_id))
    }

    /// True when the named/located tool is in use by any running game or active
    /// launch session, or when active-session state is ambiguous (fail closed).
    pub fn is_tool_active(
        &self,
        tool_name: &str,
        dir_name: Option<&str>,
        dir_path: Option<&Path>,
    ) -> bool {
        if self.ambiguous {
            return true;
        }
        let lowered = tool_name.trim().to_ascii_lowercase();
        if !lowered.is_empty() && self.active_tools.contains(&lowered) {
            return true;
        }
        if let Some(dir_leaf) = dir_name {
            let leaf_lower = dir_leaf.trim().to_ascii_lowercase();
            if !leaf_lower.is_empty() && self.active_tools.contains(&leaf_lower) {
                return true;
            }
        }
        if let Some(path) = dir_path {
            if let Some(leaf) = path.file_name().and_then(|n| n.to_str())
                && self.active_tools.contains(&leaf.to_ascii_lowercase())
            {
                return true;
            }
            if self.active_dirs.contains(path) {
                return true;
            }
            if let Ok(canon) = fs::canonicalize(path)
                && self.active_dirs.contains(&canon)
            {
                return true;
            }
        }
        false
    }

    /// Derive active-tool protection state from `client::State` and known pins.
    pub fn from_client_state(
        state: &crate::State,
        installed: &[CompatToolEntry],
        global_default: Option<&str>,
        per_app: &BTreeMap<AppId, String>,
    ) -> Self {
        let mut session = Self::idle();
        for app_id in [state.playing, state.launching].into_iter().flatten() {
            if app_id == 0 {
                continue;
            }
            session.add_active_app(app_id);
            let pinned = per_app
                .get(&app_id)
                .map(String::as_str)
                .filter(|name| !name.is_empty());
            if pinned == Some(crate::NATIVE) {
                continue;
            }
            let pinned_request = pinned.filter(|name| *name != crate::DEFAULT_PROTON);
            let effective = if let Some(name) = pinned_request {
                find_installed_tool(installed, name)
                    .or_else(|| pick_fallback_tool(installed, Some(name)))
            } else {
                match global_default
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && *name != crate::NATIVE)
                {
                    Some(global) if global != crate::DEFAULT_PROTON => {
                        find_installed_tool(installed, global)
                            .or_else(|| pick_fallback_tool(installed, Some(global)))
                    }
                    _ => pick_fallback_tool(installed, None),
                }
            };
            if let Some(entry) = effective {
                session.add_installed_entry(entry);
            } else {
                // Active session exists but we cannot identify which tool it uses.
                session.mark_ambiguous();
            }
        }
        session
    }
}

/// Clear, structured fallback notice surfaced whenever a requested or configured
/// compatibility tool is invalid, missing, or about to be removed while pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FallbackNotice {
    pub missing_tool: String,
    pub fallback_tool: Option<String>,
    pub fallback_display: Option<String>,
    pub affected_apps: Vec<AppId>,
    pub affects_global_default: bool,
    pub message: String,
}

impl std::fmt::Display for FallbackNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Result of checking whether a requested compatibility tool is available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolHealth {
    Available {
        canonical_name: String,
        display_name: String,
    },
    MissingOrInvalid(FallbackNotice),
}

/// All validation and policy failures for Wine Cellar compatibility tool writes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CompatWriteError {
    #[error("Compatibility tool management is read-only. Explicit write permission is required.")]
    ReadOnlyRejected,
    #[error("Explicit per-operation permission is required for {method}.")]
    PermissionRequired { method: &'static str },
    #[error("Invalid Steam application ID.")]
    InvalidAppId,
    #[error("Invalid compatibility tool name: {0}")]
    InvalidToolName(String),
    #[error("The selected tool is no longer the same eligible registration. Refresh Wine Cellar and review the choice again.")]
    SelectionRegistrationChanged,
    #[error("Unsupported compatibility tool flavor: {0}")]
    InvalidFlavor(String),
    #[error("Invalid or untrusted release URL.")]
    InvalidReleaseUrl,
    #[error("{0}")]
    MissingTool(FallbackNotice),
    #[error("Cannot modify compatibility tool '{tool}' because it is currently in use: {reason}")]
    ActiveToolInUse { tool: String, reason: String },
    #[error("Compatibility tool '{0}' is already installed. Explicit overwrite is required.")]
    ToolAlreadyExists(String),
    #[error("Cannot remove Valve or system-managed compatibility tool '{0}'.")]
    ProtectedSystemTool(String),
    #[error("Target path must stay strictly inside Steam compatibilitytools.d.")]
    PathOutsideCompatDir,
    #[error("Symlinks are not permitted inside Steam compatibilitytools.d.")]
    SymlinkRejected,
    #[error("Steam compatibilitytools.d directory could not be verified.")]
    UnverifiedCompatRoot,
    #[error("Filesystem operation failed: {0}")]
    IoFailed(String),
}

/// Host-owned validation inputs for planning a compatibility tool write.
#[derive(Clone, Debug)]
pub struct CompatWriteContext {
    pub policy: WritePolicy,
    pub steam_root: Option<PathBuf>,
    pub installed: Vec<CompatToolEntry>,
    pub global_default: Option<String>,
    pub per_app: BTreeMap<AppId, String>,
    pub active: ActiveSession,
}

impl Default for CompatWriteContext {
    fn default() -> Self {
        Self {
            policy: WritePolicy::ReadOnly,
            steam_root: None,
            installed: Vec::new(),
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        }
    }
}

/// Explicit per-operation approval token bound to one exact method and exact
/// canonical JSON arguments. Defaults to `Denied`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WriteApproval {
    #[default]
    Denied,
    Approved {
        method: String,
        args: Value,
    },
}

impl WriteApproval {
    pub fn for_plan(plan: &CompatWritePlan) -> Self {
        Self::Approved {
            method: plan.permission_method().to_owned(),
            args: plan.permission_args(),
        }
    }
}

/// A validated, permission-bindable write plan ready for native confirmation
/// and gated execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompatWritePlan {
    pub action: CompatWriteAction,
    pub confined_path: Option<PathBuf>,
    pub fallback_notice: Option<FallbackNotice>,
}

impl CompatWritePlan {
    /// Synthetic K07 method name for this exact write operation.
    pub fn permission_method(&self) -> &'static str {
        match self.action {
            CompatWriteAction::SelectAppTool { .. } => "wine_cellar_select_app_tool",
            CompatWriteAction::SetGlobalDefault { .. } => "wine_cellar_set_global_default",
            CompatWriteAction::InstallTool { .. } => "wine_cellar_install_tool",
            CompatWriteAction::RemoveTool { .. } => "wine_cellar_remove_tool",
        }
    }

    /// Stable capability identifier bound into per-operation consent records.
    pub fn permission_capability(&self) -> &'static str {
        match self.action {
            CompatWriteAction::SelectAppTool { .. } => "wine_cellar.local.write.select_app_tool",
            CompatWriteAction::SetGlobalDefault { .. } => "wine_cellar.local.write.set_global_default",
            CompatWriteAction::InstallTool { .. } => "wine_cellar.local.write.install_tool",
            CompatWriteAction::RemoveTool { .. } => "wine_cellar.local.write.remove_tool",
        }
    }

    /// Exact canonical JSON arguments for per-operation permission binding.
    /// There are no wildcards.
    pub fn permission_args(&self) -> Value {
        match &self.action {
            CompatWriteAction::SelectAppTool { app_id, choice } => {
                let tool = match choice {
                    ToolChoice::Default => Value::Null,
                    ToolChoice::Native => json!(crate::NATIVE),
                    ToolChoice::DefaultProton => json!(crate::DEFAULT_PROTON),
                    ToolChoice::Named(name) => json!(name),
                };
                json!({
                    "action": "select_app_tool",
                    "appid": app_id,
                    "tool": tool,
                })
            }
            CompatWriteAction::SetGlobalDefault { tool } => json!({
                "action": "set_global_default",
                "tool": tool,
            }),
            CompatWriteAction::InstallTool {
                flavor,
                tag,
                dir_name,
                release_url,
                overwrite,
            } => json!({
                "action": "install_tool",
                "dir_name": dir_name,
                "flavor": flavor,
                "overwrite": overwrite,
                "release_url": release_url,
                "tag": tag,
            }),
            CompatWriteAction::RemoveTool {
                tool_name,
                dir_name,
            } => json!({
                "action": "remove_tool",
                "dir_name": dir_name,
                "tool_name": tool_name,
            }),
        }
    }

    /// Human-readable native review disclosure for this exact operation.
    pub fn disclosure(&self) -> String {
        let base = match &self.action {
            CompatWriteAction::SelectAppTool { app_id, choice } => match choice {
                ToolChoice::Default => {
                    format!("Reset compatibility tool for app {app_id} to automatic default.")
                }
                ToolChoice::Native => {
                    format!("Select native Linux runtime for app {app_id}.")
                }
                ToolChoice::DefaultProton => {
                    format!("Select default Proton for app {app_id}.")
                }
                ToolChoice::Named(name) => {
                    format!("Select compatibility tool '{name}' for app {app_id}.")
                }
            },
            CompatWriteAction::SetGlobalDefault { tool: Some(name) } => {
                format!("Set global default compatibility tool to '{name}'.")
            }
            CompatWriteAction::SetGlobalDefault { tool: None } => {
                "Reset global default compatibility tool to automatic selection.".to_owned()
            }
            CompatWriteAction::InstallTool {
                flavor,
                tag,
                dir_name,
                overwrite,
                ..
            } => {
                if *overwrite {
                    format!("Overwrite {flavor} compatibility tool '{tag}' in compatibilitytools.d/{dir_name}.")
                } else {
                    format!("Install {flavor} compatibility tool '{tag}' into compatibilitytools.d/{dir_name}.")
                }
            }
            CompatWriteAction::RemoveTool {
                tool_name,
                dir_name,
            } => {
                format!("Remove custom compatibility tool '{tool_name}' from compatibilitytools.d/{dir_name}.")
            }
        };
        if let Some(notice) = &self.fallback_notice {
            format!("{base} {}", notice.message)
        } else {
            base
        }
    }
}

/// Result of verifying a target path strictly inside `compatibilitytools.d`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfinedTarget {
    pub compat_root: PathBuf,
    pub path: PathBuf,
    pub exists: bool,
}

fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        )
}

fn has_unsafe_unicode(text: &str) -> bool {
    text.chars().any(is_unsafe_char)
}

fn sanitize_display_text(text: &str) -> String {
    text.chars().filter(|c| !is_unsafe_char(*c)).collect()
}

fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && bytes[3].is_ascii_digit()
}

/// Validate a Steam compatibility tool internal identifier.
pub fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_BYTES
        && !name.contains("..")
        && !name.ends_with('.')
        && !is_reserved_device_name(name)
        && !is_malformed_proton_version_name(name)
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Validate a single directory leaf name inside `compatibilitytools.d`.
/// Rejects path traversal, separators, null bytes, leading dots/dashes,
/// trailing dots/whitespace, control/bidi characters, and reserved names.
pub fn is_valid_dir_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > MAX_TOOL_NAME_BYTES
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.starts_with('-')
        || name.ends_with('.')
        || name.chars().next().is_some_and(char::is_whitespace)
        || name.chars().last().is_some_and(char::is_whitespace)
        || name.contains(['/', '\\', '\0', ':'])
        || name.contains("..")
        || has_unsafe_unicode(name)
        || is_reserved_device_name(name)
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_once(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hi = hex_value(*bytes.get(index + 1)?)?;
            let lo = hex_value(*bytes.get(index + 2)?)?;
            out.push((hi << 4) | lo);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn url_segment_is_unsafe(segment: &str) -> bool {
    let mut current = segment.to_owned();
    for _ in 0..2 {
        if current == "." || current == ".." || current.contains(['/', '\\', '\0']) {
            return true;
        }
        match percent_decode_once(&current) {
            Some(decoded) => {
                if decoded == current {
                    break;
                }
                current = decoded;
            }
            None => return true,
        }
    }
    current == "." || current == ".." || current.contains(['/', '\\', '\0'])
}

/// Validate an allowlisted HTTPS GitHub release/asset URL for Wine Cellar installs.
pub fn is_valid_release_url(value: &str) -> bool {
    if value.len() > MAX_URL_BYTES
        || value.len() <= "https://".len()
        || !value.starts_with("https://")
    {
        return false;
    }
    if value.contains('#')
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'\\' || b == b' ')
    {
        return false;
    }
    let rest = &value["https://".len()..];
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if port.is_some_and(|port| port != "443") || host.is_empty() {
        return false;
    }
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return false;
    }
    let host = host.to_ascii_lowercase();
    if !GITHUB_HOSTS.contains(&host.as_str()) {
        return false;
    }
    let path = &rest[end..];
    let path = path.split('?').next().unwrap_or(path);
    !path.split('/').any(url_segment_is_unsafe)
}

fn is_malformed_proton_version_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let stripped = lower
        .strip_suffix("-arm64")
        .or_else(|| lower.strip_suffix("_arm64"))
        .unwrap_or(&lower);
    let Some(rest) = stripped.strip_prefix("proton_") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if rest == "experimental" || rest == "hotfix" {
        return false;
    }
    match rest.parse::<u32>() {
        Ok(major) => major == 0,
        Err(_) => {
            rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
                || rest.starts_with('-')
                || rest.starts_with('+')
        }
    }
}

fn is_safe_tool_dir(dir: &Path) -> bool {
    if dir.as_os_str().is_empty() {
        return false;
    }
    if dir
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    if dir
        .components()
        .all(|component| matches!(component, Component::RootDir | Component::Prefix(_)))
    {
        return false;
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) => !meta.file_type().is_symlink() && meta.is_dir(),
        Err(err) if err.kind() == ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn is_well_formed_tool_entry(tool: &CompatToolEntry) -> bool {
    is_valid_tool_name(&tool.name)
        && !tool.display.trim().is_empty()
        && !has_unsafe_unicode(&tool.display)
        && !is_malformed_proton_version_name(&tool.name)
        && tool.dir.as_deref().is_none_or(is_safe_tool_dir)
}

fn safe_display_label(tool: &CompatToolEntry) -> String {
    let display = tool.display.trim();
    if display.is_empty() || has_unsafe_unicode(display) {
        tool.name.clone()
    } else {
        display.to_owned()
    }
}

fn dedup_name_key(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("proton") {
        lower.replace('-', "_")
    } else {
        lower
    }
}

fn normalized_dir_key(dir: &Path) -> PathBuf {
    fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

fn unique_installed_tools<'a>(installed: &'a [CompatToolEntry]) -> Vec<&'a CompatToolEntry> {
    let mut seen_names = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut unique = Vec::new();
    for tool in installed
        .iter()
        .filter(|tool| is_well_formed_tool_entry(tool))
    {
        let name_key = dedup_name_key(&tool.name);
        if seen_names.contains(&name_key) {
            continue;
        }
        let dir_key = tool.dir.as_deref().map(normalized_dir_key);
        if let Some(key) = &dir_key
            && seen_dirs.contains(key)
        {
            continue;
        }
        seen_names.insert(name_key);
        if let Some(key) = dir_key {
            seen_dirs.insert(key);
        }
        unique.push(tool);
    }
    unique
}

fn fallback_rank(tool: &CompatToolEntry) -> (u8, u8, u32) {
    let lower = tool.name.to_ascii_lowercase();
    let display_lower = tool.display.to_ascii_lowercase();
    let arm = u8::from(
        lower.contains("arm64")
            || lower.contains("aarch64")
            || display_lower.contains("arm64")
            || display_lower.contains("aarch64"),
    );
    if matches!(
        lower.as_str(),
        "proton_experimental"
            | "proton-experimental-arm64"
            | "proton_experimental_arm64"
            | "proton-experimental"
    ) {
        return (arm, 3, 0);
    }
    let stripped = lower
        .strip_suffix("-arm64")
        .or_else(|| lower.strip_suffix("_arm64"))
        .unwrap_or(&lower);
    if let Some(major) = stripped
        .strip_prefix("proton_")
        .and_then(|version| version.parse::<u32>().ok())
        .filter(|major| *major > 0)
    {
        return (arm, 2, major);
    }
    (arm, u8::from(tool.valve_managed), 0)
}

/// Verify and return the canonical `<steam_root>/compatibilitytools.d` directory.
/// Refuses missing/non-directory roots and refuses symlinks at either `steam_root`
/// or `compatibilitytools.d`.
pub fn verified_compat_tools_dir(steam_root: &Path) -> Result<PathBuf, CompatWriteError> {
    if !steam_root.is_absolute() {
        return Err(CompatWriteError::UnverifiedCompatRoot);
    }
    let root_meta = fs::symlink_metadata(steam_root).map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
    if root_meta.file_type().is_symlink() {
        return Err(CompatWriteError::SymlinkRejected);
    }
    if !root_meta.is_dir() {
        return Err(CompatWriteError::UnverifiedCompatRoot);
    }
    let canon_root = fs::canonicalize(steam_root).map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
    let compat_dir = canon_root.join("compatibilitytools.d");
    let compat_meta = fs::symlink_metadata(&compat_dir).map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
    if compat_meta.file_type().is_symlink() {
        return Err(CompatWriteError::SymlinkRejected);
    }
    if !compat_meta.is_dir() {
        return Err(CompatWriteError::UnverifiedCompatRoot);
    }
    let canon_compat = fs::canonicalize(&compat_dir).map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
    if canon_compat.parent() != Some(canon_root.as_path())
        || canon_compat.file_name().and_then(|n| n.to_str()) != Some("compatibilitytools.d")
    {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    Ok(canon_compat)
}

fn verify_no_symlinks_under(
    dir: &Path,
    depth: usize,
    visited: &mut usize,
) -> Result<(), CompatWriteError> {
    if depth > MAX_WALK_DEPTH {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    let entries = fs::read_dir(dir).map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
    for entry in entries {
        *visited = visited.saturating_add(1);
        if *visited > MAX_WALK_ENTRIES {
            return Err(CompatWriteError::PathOutsideCompatDir);
        }
        let entry = entry.map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
        if meta.file_type().is_symlink() {
            return Err(CompatWriteError::SymlinkRejected);
        }
        if meta.is_dir() {
            verify_no_symlinks_under(&path, depth + 1, visited)?;
        }
    }
    Ok(())
}

/// Strictly confine `dir_name` to a single direct child directory inside
/// `<steam_root>/compatibilitytools.d`. Rejects traversal, symlinks (on root,
/// `compatibilitytools.d`, target directory, or any nested entry inside an
/// existing target directory), and non-directory files.
pub fn confine_compat_tool_path(
    steam_root: &Path,
    dir_name: &str,
) -> Result<ConfinedTarget, CompatWriteError> {
    if !is_valid_dir_name(dir_name) {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    let compat_root = verified_compat_tools_dir(steam_root)?;
    let candidate = compat_root.join(dir_name);
    if candidate.parent() != Some(compat_root.as_path()) {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    match fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CompatWriteError::SymlinkRejected);
            }
            if !meta.is_dir() {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            let canon = fs::canonicalize(&candidate).map_err(|_| CompatWriteError::PathOutsideCompatDir)?;
            if canon.parent() != Some(compat_root.as_path()) {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            let mut visited = 0usize;
            verify_no_symlinks_under(&canon, 0, &mut visited)?;
            Ok(ConfinedTarget {
                compat_root,
                path: canon,
                exists: true,
            })
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ConfinedTarget {
            compat_root,
            path: candidate,
            exists: false,
        }),
        Err(err) => Err(CompatWriteError::IoFailed(err.to_string())),
    }
}

/// Shallow non-symlink confinement for `<steam_root>/compatibilitytools.d/<dir_name>`.
/// Verifies `steam_root`, `compatibilitytools.d`, and the direct child tool directory
/// are all non-symlink directories whose canonical parent is `compat_root`, without
/// recursively rejecting legitimate internal symlinks (e.g. `.so` links) or large
/// file trees (> 8,192 entries) inside real Proton / GE-Proton installations.
/// Used for read-only discovery, non-overwrite existence checks, and confined
/// non-following removal (`plan_compat_write(RemoveTool)` + `execute_confined_remove`,
/// where `fs::remove_dir_all` uses `O_NOFOLLOW`/`unlinkat` on Unix and non-following
/// removal on Windows). Overwriting into an existing tool directory continues using
/// [`confine_compat_tool_path`].
pub fn confine_compat_tool_dir_shallow(
    steam_root: &Path,
    dir_name: &str,
) -> Result<ConfinedTarget, CompatWriteError> {
    if !is_valid_dir_name(dir_name) {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    let compat_root = verified_compat_tools_dir(steam_root)?;
    let candidate = compat_root.join(dir_name);
    if candidate.parent() != Some(compat_root.as_path()) {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    match fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CompatWriteError::SymlinkRejected);
            }
            if !meta.is_dir() {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            let canon = fs::canonicalize(&candidate).map_err(|_| CompatWriteError::PathOutsideCompatDir)?;
            if canon.parent() != Some(compat_root.as_path()) {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            Ok(ConfinedTarget {
                compat_root,
                path: canon,
                exists: true,
            })
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ConfinedTarget {
            compat_root,
            path: candidate,
            exists: false,
        }),
        Err(err) => Err(CompatWriteError::IoFailed(err.to_string())),
    }
}

/// Find an installed compatibility tool by exact (case-insensitive) internal name.
pub fn find_installed_tool<'a>(
    installed: &'a [CompatToolEntry],
    name: &str,
) -> Option<&'a CompatToolEntry> {
    installed
        .iter()
        .find(|tool| is_well_formed_tool_entry(tool) && tool.name.eq_ignore_ascii_case(name))
}

/// Pick the best available fallback compatibility tool from `installed`,
/// optionally excluding a tool name that is missing or about to be removed.
pub fn pick_fallback_tool<'a>(
    installed: &'a [CompatToolEntry],
    exclude_name: Option<&str>,
) -> Option<&'a CompatToolEntry> {
    let excluded: Vec<&str> = exclude_name.into_iter().collect();
    pick_fallback_tool_excluding(installed, &excluded)
}

fn pick_fallback_tool_excluding<'a>(
    installed: &'a [CompatToolEntry],
    excluded: &[&str],
) -> Option<&'a CompatToolEntry> {
    let excluded_keys: BTreeSet<String> = excluded
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .flat_map(|name| [name.to_ascii_lowercase(), dedup_name_key(name)])
        .collect();
    unique_installed_tools(installed)
        .into_iter()
        .filter(|tool| {
            let lower = tool.name.trim().to_ascii_lowercase();
            let dedup = dedup_name_key(&tool.name);
            !excluded_keys.contains(&lower) && !excluded_keys.contains(&dedup)
        })
        .max_by_key(|tool| fallback_rank(*tool))
}

fn build_fallback_notice(
    missing_tool: &str,
    fallback: Option<&CompatToolEntry>,
    affected_apps: Vec<AppId>,
    affects_global_default: bool,
    reason: &str,
) -> FallbackNotice {
    let (fallback_tool, fallback_display, suffix) = match fallback {
        Some(tool) => {
            let display = safe_display_label(tool);
            (
                Some(tool.name.clone()),
                Some(display.clone()),
                format!("Falling back to '{display}' ({}).", tool.name),
            )
        }
        None => (
            None,
            None,
            "No fallback Proton/Wine compatibility tool is installed; install a compatibility tool before launching.".to_owned(),
        ),
    };
    let message = format!("{} {suffix}", sanitize_display_text(reason));
    FallbackNotice {
        missing_tool: missing_tool.to_owned(),
        fallback_tool,
        fallback_display,
        affected_apps,
        affects_global_default,
        message,
    }
}

/// Inspect a requested compatibility tool against the installed catalog.
/// Never fails silently: invalid or missing tools return a `FallbackNotice`.
pub fn inspect_tool_selection(
    requested: &str,
    installed: &[CompatToolEntry],
) -> ToolHealth {
    // Ranking and deduplicating a fallback is unnecessary for a valid installed pin.
    let fallback = || pick_fallback_tool(installed, Some(requested));
    if !is_valid_tool_name(requested) {
        let notice = build_fallback_notice(
            requested,
            fallback(),
            Vec::new(),
            false,
            &format!("Compatibility tool '{requested}' is invalid."),
        );
        return ToolHealth::MissingOrInvalid(notice);
    }
    if let Some(found) = find_installed_tool(installed, requested) {
        ToolHealth::Available {
            canonical_name: found.name.clone(),
            display_name: safe_display_label(found),
        }
    } else {
        let notice = build_fallback_notice(
            requested,
            fallback(),
            Vec::new(),
            false,
            &format!("Compatibility tool '{requested}' is not installed or is missing."),
        );
        ToolHealth::MissingOrInvalid(notice)
    }
}

/// Detect any saved global default or per-game compatibility tool pins that now
/// point to an invalid or missing tool, returning explicit fallback notices.
pub fn detect_missing_configured_tools(
    installed: &[CompatToolEntry],
    global_default: Option<&str>,
    per_app: &BTreeMap<AppId, String>,
) -> Vec<FallbackNotice> {
    let mut grouped: BTreeMap<String, (String, bool, Vec<AppId>)> = BTreeMap::new();
    if let Some(global) = global_default.filter(|name| !name.is_empty())
        && matches!(
            inspect_tool_selection(global, installed),
            ToolHealth::MissingOrInvalid(_)
        )
    {
        grouped
            .entry(global.to_ascii_lowercase())
            .or_insert_with(|| (global.to_owned(), false, Vec::new()))
            .1 = true;
    }
    for (&app_id, tool_name) in per_app {
        if tool_name.is_empty()
            || tool_name == crate::NATIVE
            || tool_name == crate::DEFAULT_PROTON
        {
            continue;
        }
        if matches!(
            inspect_tool_selection(tool_name, installed),
            ToolHealth::MissingOrInvalid(_)
        ) {
            grouped
                .entry(tool_name.to_ascii_lowercase())
                .or_insert_with(|| (tool_name.clone(), false, Vec::new()))
                .2
                .push(app_id);
        }
    }
    grouped
        .into_values()
        .map(|(missing, affects_global_default, affected_apps)| {
            let fallback = pick_fallback_tool(installed, Some(&missing));
            let reason = if affects_global_default && !affected_apps.is_empty() {
                format!(
                    "Configured global default and per-game compatibility tool '{missing}' is missing or invalid."
                )
            } else if affects_global_default {
                format!(
                    "Configured global default compatibility tool '{missing}' is missing or invalid."
                )
            } else {
                format!(
                    "Configured per-game compatibility tool '{missing}' is missing or invalid."
                )
            };
            build_fallback_notice(
                &missing,
                fallback,
                affected_apps,
                affects_global_default,
                &reason,
            )
        })
        .collect()
}

fn path_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn path_leaf_matches(path: &Path, name: &str) -> bool {
    path.file_name()
        .and_then(|leaf| leaf.to_str())
        .is_some_and(|leaf| leaf.eq_ignore_ascii_case(name))
}

fn installed_entry_matches_target(
    entry: &CompatToolEntry,
    tool_name: &str,
    dir_name: Option<&str>,
    dir_path: Option<&Path>,
) -> bool {
    if entry.name.eq_ignore_ascii_case(tool_name) {
        return true;
    }
    if let Some(dir_name) = dir_name
        && entry.name.eq_ignore_ascii_case(dir_name)
    {
        return true;
    }
    let Some(entry_dir) = entry.dir.as_deref() else {
        return false;
    };
    if let Some(dir_name) = dir_name
        && path_leaf_matches(entry_dir, dir_name)
    {
        return true;
    }
    dir_path.is_some_and(|target| path_equivalent(entry_dir, target))
}

fn protected_valve_tool(
    installed: &[CompatToolEntry],
    tool_name: &str,
    dir_name: Option<&str>,
    dir_path: Option<&Path>,
) -> Option<String> {
    installed
        .iter()
        .find(|entry| {
            entry.valve_managed
                && (entry.name.eq_ignore_ascii_case(tool_name)
                    || dir_name.is_some_and(|dir| entry.name.eq_ignore_ascii_case(dir))
                    || dir_path.is_some_and(|target| {
                        entry
                            .dir
                            .as_deref()
                            .is_some_and(|dir| path_equivalent(dir, target))
                    })
                    || dir_name.is_some_and(|dir| {
                        entry
                            .dir
                            .as_deref()
                            .is_some_and(|path| path_leaf_matches(path, dir))
                    }))
        })
        .map(|entry| entry.name.clone())
}

fn active_conflict_tool(
    ctx: &CompatWriteContext,
    tool_name: &str,
    dir_name: Option<&str>,
    dir_path: Option<&Path>,
) -> Option<String> {
    if ctx.active.is_tool_active(tool_name, dir_name, dir_path) {
        if let Some(entry) = ctx.installed.iter().find(|entry| {
            installed_entry_matches_target(entry, tool_name, dir_name, dir_path)
        }) && ctx
            .active
            .is_tool_active(&entry.name, dir_name, entry.dir.as_deref())
        {
            return Some(entry.name.clone());
        }
        return Some(tool_name.to_owned());
    }
    for entry in &ctx.installed {
        if installed_entry_matches_target(entry, tool_name, dir_name, dir_path)
            && ctx
                .active
                .is_tool_active(&entry.name, dir_name, entry.dir.as_deref())
        {
            return Some(entry.name.clone());
        }
    }
    // Derive each active app's effective tool from saved pins/global default so
    // uninstall/overwrite cannot race a game that is already using the tool.
    for &app_id in &ctx.active.active_apps {
        if app_id == 0 {
            continue;
        }
        let pinned = ctx
            .per_app
            .get(&app_id)
            .map(String::as_str)
            .filter(|name| !name.is_empty());
        if pinned == Some(crate::NATIVE) {
            continue;
        }
        let requested = pinned.filter(|name| *name != crate::DEFAULT_PROTON);
        let effective_name = if let Some(name) = requested {
            find_installed_tool(&ctx.installed, name)
                .map(|entry| entry.name.clone())
                .or_else(|| {
                    pick_fallback_tool(&ctx.installed, Some(name))
                        .map(|entry| entry.name.clone())
                })
        } else {
            match ctx
                .global_default
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != crate::NATIVE)
            {
                Some(global) if global != crate::DEFAULT_PROTON => {
                    find_installed_tool(&ctx.installed, global)
                        .map(|entry| entry.name.clone())
                        .or_else(|| {
                            pick_fallback_tool(&ctx.installed, Some(global))
                                .map(|entry| entry.name.clone())
                        })
                }
                _ => pick_fallback_tool(&ctx.installed, None)
                    .map(|entry| entry.name.clone()),
            }
        };
        let Some(effective_name) = effective_name else {
            // An active app exists but its tool cannot be determined: fail closed.
            return Some(tool_name.to_owned());
        };
        if effective_name.eq_ignore_ascii_case(tool_name) {
            return Some(effective_name);
        }
        if let Some(dir_name) = dir_name
            && effective_name.eq_ignore_ascii_case(dir_name)
        {
            return Some(effective_name);
        }
        if let Some(entry) = find_installed_tool(&ctx.installed, &effective_name)
            && installed_entry_matches_target(entry, tool_name, dir_name, dir_path)
        {
            return Some(entry.name.clone());
        }
    }
    None
}

/// Private Play admits only a preference edit for its single, checked AppID.
/// Global overrides and filesystem/install backend mutations cannot be validated
/// from this private context without consulting (or weakening) ordinary pins.
pub fn ensure_local_selection_scope(action: &CompatWriteAction) -> Result<(), CompatWriteError> {
    if crate::store::qa_play_active()
        && !matches!(action, CompatWriteAction::SelectAppTool { .. })
    {
        return Err(CompatWriteError::IoFailed(
            "Private Play QA permits only the admitted app's compatibility selection; global, install and remove writes are disabled.".into()
        ));
    }
    Ok(())
}

/// Validate a Wine Cellar compatibility tool write action and produce an
/// explicit, permission-bindable `CompatWritePlan`.
///
/// Enforces:
/// 1. Strict read-only default (`WritePolicy::ReadOnly` -> `ReadOnlyRejected`).
/// 2. Active-tool protection (refuses deleting/overwriting any tool in use by a
///    running game or active launch session, and refuses changing a running
///    game's compatibility tool).
/// 3. Missing/invalid tool detection with explicit `FallbackNotice`.
/// 4. Strict path confinement inside Steam `compatibilitytools.d` (no traversal
///    or symlinks, and no deletion of Valve/system-managed Proton tools).
pub fn plan_compat_write(
    ctx: &CompatWriteContext,
    action: CompatWriteAction,
) -> Result<CompatWritePlan, CompatWriteError> {
    if ctx.policy == WritePolicy::ReadOnly {
        return Err(CompatWriteError::ReadOnlyRejected);
    }
    ensure_local_selection_scope(&action)?;
    match action {
        CompatWriteAction::SelectAppTool { app_id, choice } => {
            if app_id == 0 {
                return Err(CompatWriteError::InvalidAppId);
            }
            if ctx.active.is_app_active(app_id) {
                let tool_label = match &choice {
                    ToolChoice::Named(name) => name.clone(),
                    ToolChoice::Default => "default".to_owned(),
                    ToolChoice::Native => crate::NATIVE.to_owned(),
                    ToolChoice::DefaultProton => crate::DEFAULT_PROTON.to_owned(),
                };
                return Err(CompatWriteError::ActiveToolInUse {
                    tool: tool_label,
                    reason: format!("app {app_id} has an active game or launch session"),
                });
            }
            let canonical_choice = match choice {
                ToolChoice::Default => ToolChoice::Default,
                ToolChoice::Native => ToolChoice::Native,
                ToolChoice::DefaultProton => ToolChoice::DefaultProton,
                ToolChoice::Named(name) => match inspect_tool_selection(&name, &ctx.installed) {
                    ToolHealth::Available { canonical_name, .. } => {
                        ToolChoice::Named(canonical_name)
                    }
                    ToolHealth::MissingOrInvalid(mut notice) => {
                        notice.affected_apps = vec![app_id];
                        return Err(CompatWriteError::MissingTool(notice));
                    }
                },
            };
            Ok(CompatWritePlan {
                action: CompatWriteAction::SelectAppTool {
                    app_id,
                    choice: canonical_choice,
                },
                confined_path: None,
                fallback_notice: None,
            })
        }
        CompatWriteAction::SetGlobalDefault { tool } => {
            let canonical = match tool {
                None => None,
                Some(name) => match inspect_tool_selection(&name, &ctx.installed) {
                    ToolHealth::Available { canonical_name, .. } => Some(canonical_name),
                    ToolHealth::MissingOrInvalid(mut notice) => {
                        notice.affects_global_default = true;
                        return Err(CompatWriteError::MissingTool(notice));
                    }
                },
            };
            Ok(CompatWritePlan {
                action: CompatWriteAction::SetGlobalDefault { tool: canonical },
                confined_path: None,
                fallback_notice: None,
            })
        }
        CompatWriteAction::InstallTool {
            flavor,
            tag,
            dir_name,
            release_url,
            overwrite,
        } => {
            if !INSTALLABLE_FLAVORS.contains(&flavor.as_str()) {
                return Err(CompatWriteError::InvalidFlavor(flavor));
            }
            if !is_valid_tool_name(&tag) {
                return Err(CompatWriteError::InvalidToolName(tag));
            }
            if !is_valid_release_url(&release_url) {
                return Err(CompatWriteError::InvalidReleaseUrl);
            }
            if !is_valid_dir_name(&dir_name) {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            let steam_root = ctx
                .steam_root
                .as_deref()
                .ok_or(CompatWriteError::UnverifiedCompatRoot)?;
            let target = if overwrite {
                confine_compat_tool_path(steam_root, &dir_name)?
            } else {
                confine_compat_tool_dir_shallow(steam_root, &dir_name)?
            };
            if target.exists && !overwrite {
                return Err(CompatWriteError::ToolAlreadyExists(dir_name));
            }
            // Deduplicate Proton/custom tools by internal name: installing a
            // second copy of an already-installed tool into another directory
            // would create ambiguous duplicate registrations.
            if let Some(existing) = ctx.installed.iter().find(|entry| {
                is_well_formed_tool_entry(entry)
                    && entry.name.eq_ignore_ascii_case(&tag)
                    && entry.dir.as_deref().is_none_or(|dir| {
                        dir != target.path.as_path() && !path_equivalent(dir, &target.path)
                    })
            }) {
                return Err(CompatWriteError::ToolAlreadyExists(existing.name.clone()));
            }
            if let Some(protected) =
                protected_valve_tool(&ctx.installed, &tag, Some(&dir_name), Some(&target.path))
            {
                return Err(CompatWriteError::ProtectedSystemTool(protected));
            }
            if let Some(tool) =
                active_conflict_tool(ctx, &tag, Some(&dir_name), Some(&target.path))
            {
                return Err(CompatWriteError::ActiveToolInUse {
                    tool,
                    reason: "tool or target directory is active in a running game or launch session"
                        .to_owned(),
                });
            }
            Ok(CompatWritePlan {
                action: CompatWriteAction::InstallTool {
                    flavor,
                    tag,
                    dir_name,
                    release_url,
                    overwrite,
                },
                confined_path: Some(target.path),
                fallback_notice: None,
            })
        }
        CompatWriteAction::RemoveTool {
            tool_name,
            dir_name,
        } => {
            if !is_valid_tool_name(&tool_name) {
                return Err(CompatWriteError::InvalidToolName(tool_name));
            }
            if !is_valid_dir_name(&dir_name) {
                return Err(CompatWriteError::PathOutsideCompatDir);
            }
            if let Some(protected) =
                protected_valve_tool(&ctx.installed, &tool_name, None, None)
            {
                return Err(CompatWriteError::ProtectedSystemTool(protected));
            }
            let steam_root = ctx
                .steam_root
                .as_deref()
                .ok_or(CompatWriteError::UnverifiedCompatRoot)?;
            let target = confine_compat_tool_dir_shallow(steam_root, &dir_name)?;
            if !target.exists {
                let fallback = pick_fallback_tool(&ctx.installed, Some(&tool_name));
                let notice = build_fallback_notice(
                    &tool_name,
                    fallback,
                    Vec::new(),
                    false,
                    &format!(
                        "Compatibility tool '{tool_name}' was not found in compatibilitytools.d/{dir_name}."
                    ),
                );
                return Err(CompatWriteError::MissingTool(notice));
            }
            let target_entries: Vec<&CompatToolEntry> = ctx
                .installed
                .iter()
                .filter(|entry| {
                    entry
                        .dir
                        .as_deref()
                        .is_some_and(|dir| {
                            dir == target.path
                                || path_equivalent(dir, &target.path)
                                || path_leaf_matches(dir, &dir_name)
                        })
                        || entry.name.eq_ignore_ascii_case(&dir_name)
                })
                .collect();
            let requested_canonical = find_installed_tool(&ctx.installed, &tool_name)
                .map(|entry| entry.name.clone())
                .unwrap_or_else(|| tool_name.clone());
            let removed_name = find_installed_tool(&ctx.installed, &tool_name)
                .filter(|entry| {
                    entry.dir.as_deref().is_none_or(|dir| {
                        dir == target.path || path_equivalent(dir, &target.path)
                    })
                })
                .map(|entry| entry.name.clone())
                .or_else(|| {
                    target_entries
                        .iter()
                        .copied()
                        .find(|entry| is_well_formed_tool_entry(entry))
                        .map(|entry| entry.name.clone())
                })
                .unwrap_or_else(|| requested_canonical.clone());
            // Refuse deleting a Valve or system-managed tool even if a crafted
            // request supplied another tool name or directory.
            if let Some(protected) = protected_valve_tool(
                &ctx.installed,
                &removed_name,
                Some(&dir_name),
                Some(&target.path),
            ) {
                return Err(CompatWriteError::ProtectedSystemTool(protected));
            }
            if let Some(tool) =
                active_conflict_tool(ctx, &removed_name, Some(&dir_name), Some(&target.path))
            {
                return Err(CompatWriteError::ActiveToolInUse {
                    tool,
                    reason: "tool is currently in use by a running game or active launch session"
                        .to_owned(),
                });
            }
            // Check whether saved global default or non-running games pin this tool
            // so we surface an explicit fallback notice before removal.
            let mut identities: BTreeSet<String> = BTreeSet::new();
            identities.insert(removed_name.clone());
            identities.insert(requested_canonical);
            identities.insert(tool_name.clone());
            identities.insert(dir_name.clone());
            for entry in &target_entries {
                identities.insert(entry.name.clone());
            }
            let identity_matches = |value: &str| {
                identities
                    .iter()
                    .any(|identity| identity.eq_ignore_ascii_case(value))
            };
            let affects_global = ctx
                .global_default
                .as_deref()
                .is_some_and(identity_matches);
            let affected_apps: Vec<AppId> = ctx
                .per_app
                .iter()
                .filter(|(_, pinned)| identity_matches(pinned))
                .map(|(&app_id, _)| app_id)
                .collect();
            let fallback_notice = if affects_global || !affected_apps.is_empty() {
                let excluded: Vec<&str> =
                    identities.iter().map(String::as_str).collect();
                let fallback = pick_fallback_tool_excluding(&ctx.installed, &excluded);
                Some(build_fallback_notice(
                    &removed_name,
                    fallback,
                    affected_apps,
                    affects_global,
                    &format!("Removing '{removed_name}' affects saved compatibility selections."),
                ))
            } else {
                None
            };
            Ok(CompatWritePlan {
                action: CompatWriteAction::RemoveTool {
                    tool_name: removed_name,
                    dir_name,
                },
                confined_path: Some(target.path),
                fallback_notice,
            })
        }
    }
}

/// Verify that `approval` explicitly matches this exact write plan's method and
/// canonical JSON arguments.
pub fn verify_approval(
    plan: &CompatWritePlan,
    approval: &WriteApproval,
) -> Result<(), CompatWriteError> {
    match approval {
        WriteApproval::Approved { method, args }
            if method == plan.permission_method() && args == &plan.permission_args() =>
        {
            Ok(())
        }
        _ => Err(CompatWriteError::PermissionRequired {
            method: plan.permission_method(),
        }),
    }
}

pub const WINE_CELLAR_NEEDS_ARM64: bool = cfg!(all(target_os = "linux", target_arch = "aarch64"));

/// Shared final gate. Never touch the preference before a named registration
/// is verified against the current effective root; a clear must not scan at all.
fn commit_wine_cellar_named_or_default(
    name: Option<&str>,
    witnessed: Option<&crate::runtime_config::WineCellarRegistration>,
    needs_registration: bool,
    current_catalog: impl FnOnce() -> Option<crate::runtime_config::GlobalCompatCatalog>,
    write: impl FnOnce(Option<String>) -> Result<(), CompatWriteError>,
) -> Result<(), CompatWriteError> {
    if let Some(name) = name {
        if !is_valid_tool_name(name) {
            return Err(CompatWriteError::InvalidToolName(name.to_owned()));
        }
        if needs_registration {
            let reviewed = witnessed.ok_or(CompatWriteError::SelectionRegistrationChanged)?;
            let live = current_catalog().ok_or(CompatWriteError::SelectionRegistrationChanged)?;
            if !reviewed.is_current(name, &live) {
                return Err(CompatWriteError::SelectionRegistrationChanged);
            }
        }
    }
    write(name.map(str::to_owned))
}

/// Keep the old choice on any failure: the write closure is reached only
/// after an exact current registration check. Mode choices never read a registry.
pub(crate) fn commit_wine_cellar_game_choice(
    choice: &ToolChoice,
    witnessed: Option<&crate::runtime_config::WineCellarRegistration>,
    needs_registration: bool,
    current_catalog: impl FnOnce() -> Option<crate::runtime_config::GlobalCompatCatalog>,
    write: impl FnOnce(Option<String>) -> Result<(), CompatWriteError>,
) -> Result<(), CompatWriteError> {
    let value = match choice {
        ToolChoice::Default => None,
        ToolChoice::Native => Some(crate::NATIVE.to_owned()),
        ToolChoice::DefaultProton => Some(crate::DEFAULT_PROTON.to_owned()),
        ToolChoice::Named(name) => return commit_wine_cellar_named_or_default(
            Some(name), witnessed, needs_registration, current_catalog, write,
        ),
    };
    write(value)
}

/// Apply a validated and explicitly approved local compatibility selection
/// (`SelectAppTool` or `SetGlobalDefault`).
pub fn apply_local_selection(
    plan: &CompatWritePlan,
    approval: &WriteApproval,
    active: &ActiveSession,
    review_root: Option<&Path>,
    registration: Option<&crate::runtime_config::WineCellarRegistration>,
) -> Result<(), CompatWriteError> {
    verify_approval(plan, approval)?;
    ensure_local_selection_scope(&plan.action)?;
    match &plan.action {
        CompatWriteAction::SelectAppTool { app_id, choice } => {
            if active.is_app_active(*app_id) {
                return Err(CompatWriteError::ActiveToolInUse {
                    tool: format!("app:{app_id}"),
                    reason: format!("app {app_id} became active before selection was applied"),
                });
            }
            commit_wine_cellar_game_choice(choice, registration, WINE_CELLAR_NEEDS_ARM64,
                || crate::runtime_config::wine_cellar_current_catalog(review_root),
                |value| crate::try_set_app_proton(*app_id, value)
                    .map_err(|error| CompatWriteError::IoFailed(error.to_string())),
            )
        }
        CompatWriteAction::SetGlobalDefault { tool } => commit_wine_cellar_named_or_default(
            tool.as_deref(), registration, WINE_CELLAR_NEEDS_ARM64,
            || crate::runtime_config::wine_cellar_current_catalog(review_root),
            |value| { crate::set_proton_override(value); Ok(()) },
        ),
        CompatWriteAction::InstallTool { .. } | CompatWriteAction::RemoveTool { .. } => {
            Err(CompatWriteError::PermissionRequired {
                method: plan.permission_method(),
            })
        }
    }
}

/// Native-only readback of a successful local selection. Binding identifies
/// the AppID and private parent generation, not the requested tool value.
/// It is not a write approval or a receipt of durable ordinary persistence.
pub struct LocalSelectionReadback {
    source: LocalSelectionSource,
}

enum LocalSelectionSource {
    OrdinaryApp(AppId),
    OrdinaryGlobal,
    PrivateApp(crate::runtime_config::PrivateCompatReadback),
}

impl LocalSelectionReadback {
    pub fn bind(action: &CompatWriteAction) -> std::io::Result<Self> {
        use LocalSelectionSource::*;
        let private = crate::store::qa_play_active();
        let source = match action {
            CompatWriteAction::SelectAppTool { app_id, .. } if private =>
                PrivateApp(crate::runtime_config::PrivateCompatReadback::bind(*app_id)?),
            CompatWriteAction::SelectAppTool { app_id, .. } => OrdinaryApp(*app_id),
            CompatWriteAction::SetGlobalDefault { .. } if !private => OrdinaryGlobal,
            _ => return Err(ErrorKind::PermissionDenied.into()),
        };
        Ok(Self { source })
    }

    /// A private observation must be revalidated on every call, and a
    /// previously ordinary selection must not be reused after scope admission.
    pub fn allows_ordinary_cache(&self) -> bool {
        !matches!(&self.source, LocalSelectionSource::PrivateApp(_))
            && !crate::store::qa_play_active()
    }

    /// Ok(None) is an actual default/reset in the bound scope. Err is unknown;
    /// it may not be compared as None or retried by consulting ordinary pins.
    pub fn read(&self) -> std::io::Result<Option<String>> {
        use LocalSelectionSource::*;
        let value = match &self.source {
            PrivateApp(binding) => return binding.read(),
            _ if crate::store::qa_play_active() => return Err(ErrorKind::PermissionDenied.into()),
            OrdinaryApp(app_id) => crate::app_protons().get(app_id).cloned(),
            OrdinaryGlobal => crate::proton_override(),
        };
        if crate::store::qa_play_active() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(value)
    }
}

/// Refresh the selection values used by Wine Cellar's host context. Ordinary
/// sessions retain their exact prior maps. Private Play may only contribute an
/// explicitly identified, currently validated AppID from the parent's snapshot;
/// previously cached keys are candidates only, never authoritative values.
pub fn refresh_local_selection_context(ctx: &mut CompatWriteContext, app_id: Option<AppId>) {
    if !crate::store::qa_play_active() {
        let per_app = crate::app_protons();
        let global_default = crate::proton_override();
        if !crate::store::qa_play_active() {
            ctx.per_app = per_app;
            ctx.global_default = global_default;
            return;
        }
    }
    let candidates: BTreeSet<_> = ctx.per_app.keys().copied().chain(app_id).collect();
    ctx.per_app.clear();
    ctx.global_default = None;
    for app in candidates {
        if let Ok(Some(value)) = crate::runtime_config::PrivateCompatReadback::bind(app)
            .and_then(|binding| binding.read())
        {
            ctx.per_app.insert(app, value);
        }
    }
    // An omitted/invalid candidate is not evidence of a reset. Native
    // readback still uses the fallible, AppID-bound observation.
}

/// Execute a validated and explicitly approved custom compatibility tool removal.
/// Re-verifies active-tool protection and strict `compatibilitytools.d` path
/// confinement immediately before removing the directory.
pub fn execute_confined_remove(
    plan: &CompatWritePlan,
    approval: &WriteApproval,
    active: &ActiveSession,
    steam_root: &Path,
) -> Result<Option<FallbackNotice>, CompatWriteError> {
    verify_approval(plan, approval)?;
    ensure_local_selection_scope(&plan.action)?;
    let CompatWriteAction::RemoveTool {
        tool_name,
        dir_name,
    } = &plan.action
    else {
        return Err(CompatWriteError::PermissionRequired {
            method: plan.permission_method(),
        });
    };
    let target = confine_compat_tool_dir_shallow(steam_root, dir_name)?;
    if !target.exists {
        let notice = build_fallback_notice(
            tool_name,
            None,
            Vec::new(),
            false,
            &format!("Compatibility tool '{tool_name}' is already missing."),
        );
        return Err(CompatWriteError::MissingTool(notice));
    }
    if plan.confined_path.as_deref() != Some(target.path.as_path()) {
        return Err(CompatWriteError::PathOutsideCompatDir);
    }
    if active.is_tool_active(tool_name, Some(dir_name), Some(&target.path)) {
        return Err(CompatWriteError::ActiveToolInUse {
            tool: tool_name.clone(),
            reason: "tool became active before removal".to_owned(),
        });
    }
    if !active.active_apps.is_empty()
        && active.active_tools.is_empty()
        && active.active_dirs.is_empty()
    {
        return Err(CompatWriteError::ActiveToolInUse {
            tool: tool_name.clone(),
            reason: "active game session exists but its compatibility tool could not be determined"
                .to_owned(),
        });
    }
    // `steam_root`, `compatibilitytools.d`, and `target.path` are all verified
    // non-symlink directories immediately above, and Rust's `remove_dir_all`
    // uses `O_NOFOLLOW`/`unlinkat` on Unix (and non-following removal on
    // Windows) so internal Proton `.so`/Wine symlinks are unlinked without
    // ever descending into or deleting any target outside `target.path`.
    fs::remove_dir_all(&target.path).map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
    Ok(plan.fallback_notice.clone())
}

/// ARM64 integration fixtures use the real discovery/attestation path; the
/// payload is an inert synthetic ELF header specimen, never executable code.
/// The fixture root is explicitly bound to a fresh, isolated subprocess HOME
/// and is never the caller's Steam, compatibilitytools.d or QA play directory.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn register_private_selection_fixtures(root: &Path, names: &[&str]) {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

    let home = PathBuf::from(std::env::var_os("HOME").expect("isolated child HOME"));
    assert_eq!(home.parent(), Some(Path::new("/tmp")));
    assert_eq!(home.canonicalize().unwrap(), home);
    assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    // Preserve the explicit-root fixture contract for callers that exercise
    // that mode. Private Cloud admission, however, requires STEAM_ROOT to
    // be entirely absent; its fixture uses the actual default HOME resolver.
    let expected = match std::env::var_os("STEAM_ROOT") {
        Some(explicit) => {
            let expected = home.join("fixture-steam");
            assert_eq!(Path::new(&explicit), expected.as_path());
            expected
        }
        None => home.join(".local/share/Steam"),
    };
    assert_eq!(root, expected.as_path());
    assert!(!root.exists(), "fixture registry must be fresh");
    let mut dirs = fs::DirBuilder::new();
    dirs.mode(0o700).recursive(true);
    dirs.create(root.join("steamapps/common")).unwrap();
    let compat = root.join("compatibilitytools.d");
    dirs.create(&compat).unwrap();

    let mut elf = [0u8; 120]; // ELF64 header + one bounded program-header slot.
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    elf[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    for name in names {
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')));
        let dir = compat.join(name);
        dirs.create(&dir).unwrap();
        let vdf = format!(r#""compatibilitytools" {{ "compat_tools" {{ "{name}" {{ "install_path" "." }} }} }}"#);
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(dir.join("compatibilitytool.vdf")).unwrap().write_all(vdf.as_bytes()).unwrap();
        // Read-only discovery witnesses the header and file length. It has
        // no actual instructions, load segment, or executable permissions.
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(dir.join("proton")).unwrap().write_all(&elf).unwrap();
    }
    assert_eq!(local::find_steam_root().as_deref(), Some(root));
    let entries = local::compat::compat_tools_in(root, [compat.clone()]);
    assert_eq!(entries.len(), names.len());
    for name in names {
        let entry = entries.iter().find(|entry| entry.name == *name).expect("real fixture registration");
        assert_eq!(entry.dir.canonicalize().unwrap(), compat.join(name));
        assert_eq!(entry.commandline().unwrap().0.canonicalize().unwrap(), compat.join(name).join("proton"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_wine_cellar_global_commit_requires_witness_but_clear_does_not_scan() {
        let mut saved = Some("previous".to_owned());
        let result = commit_wine_cellar_named_or_default(Some("fixture-proton"), None, true,
            || panic!("no witness: do not scan"), |value| { saved = value; Ok(()) });
        assert_eq!(result, Err(CompatWriteError::SelectionRegistrationChanged));
        assert_eq!(saved.as_deref(), Some("previous"));
        commit_wine_cellar_named_or_default(None, None, true,
            || panic!("clear must not scan"), |value| { saved = value; Ok(()) }).unwrap();
        assert!(saved.is_none());
    }

    fn sample_tools(compat_root: &Path) -> Vec<CompatToolEntry> {
        vec![
            CompatToolEntry {
                name: "proton-experimental-arm64".into(),
                display: "Proton Experimental (ARM64)".into(),
                dir: Some(compat_root.parent().unwrap().join("steamapps/common/Proton - Experimental")),
                valve_managed: true,
            },
            CompatToolEntry {
                name: "GE-Proton10-34".into(),
                display: "GE-Proton 10-34".into(),
                dir: Some(compat_root.join("GE-Proton10-34")),
                valve_managed: false,
            },
        ]
    }

    fn setup_steam_root() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let tool_dir = compat.join("GE-Proton10-34");
        fs::create_dir_all(&tool_dir).unwrap();
        fs::write(tool_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        (tmp, root, compat)
    }

    /// The real checked setter and observer share the same admitted parent
    /// snapshot. Isolate process-lifetime scope and ordinary pins from every
    /// other test, using only a fresh synthetic /tmp directory and no login.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w124_local_selection_checked_private_write_and_readback() {
        use std::{ffi::OsStr, io::Write as _, os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _}};
        const CHILD: &str = "AURORA_TEST_W124_COMPAT_READBACK";
        const FILTER: &str = "compat::tests::w124_local_selection_checked_private_write_and_readback";
        const APP: AppId = 4_000_000_124;
        let Some(path) = std::env::var_os(CHILD) else {
            let root = tempfile::Builder::new().prefix("agy-qa-w124-").tempdir_in("/tmp").unwrap();
            let home = tempfile::Builder::new().prefix("aurora-w124-compat-home-").tempdir_in("/tmp").unwrap();
            for path in [root.path(), home.path()] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", FILTER, "--test-threads=1", "--nocapture"])
                .env_clear()
                .env(CHILD, root.path())
                .env("HOME", home.path())
                .env("XDG_CONFIG_HOME", home.path())
                .env("XDG_DATA_HOME", home.path().join("fixture-data"))
                // Cloud mode has no Steam override, not even an empty one.
                // Discovery uses the first default HOME Steam candidate.
                .env("TMPDIR", home.path())
                .env("AURORA_ODIN_SESSION", "1")
                .env("AURORA_QA_STATE_FILE", root.path().join("state.json"))
                .env("AURORA_PERSISTENCE_PATH", root.path().join("qa-app.ron"))
                .output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("W124_COMPAT_READBACK_OK"));
            return;
        };
        let root = Path::new(&path);
        assert_eq!(root.parent(), Some(Path::new("/tmp")));
        assert!(root.file_name().unwrap().to_str().unwrap().starts_with("agy-qa-w124-"));
        assert_eq!(root.canonicalize().unwrap(), root);
        assert_eq!(root.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        let home = PathBuf::from(std::env::var_os("HOME").expect("isolated fixture HOME"));
        assert_ne!(home.as_path(), root);
        assert_eq!(home.parent(), Some(Path::new("/tmp")));
        assert!(home.file_name().unwrap().to_str().unwrap().starts_with("aurora-w124-compat-home-"));
        assert_eq!(home.canonicalize().unwrap(), home);
        assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::env::var_os("XDG_CONFIG_HOME").as_deref(), Some(home.as_os_str()));
        assert_eq!(std::env::var_os("XDG_DATA_HOME").as_deref(), Some(home.join("fixture-data").as_os_str()));
        assert_eq!(std::env::temp_dir(), home);
        assert!(std::env::var_os("STEAM_ROOT").is_none());
        assert!(fs::read_dir(root).unwrap().next().is_none());
        assert!(fs::read_dir(&home).unwrap().next().is_none());
        let base = crate::store::config_dir_for_read();
        assert!(base.starts_with(&home) && !base.exists() && !base.starts_with(root));
        register_private_selection_fixtures(&home.join(".local/share/Steam"), &["fixture-same", "fixture-private"]);
        assert!(std::env::var_os("STEAM_ROOT").is_none());

        let action = |app_id, choice| CompatWriteAction::SelectAppTool { app_id, choice };
        let apply = |action| {
            let plan = CompatWritePlan { action, confined_path: None, fallback_notice: None };
            let root = home.join(".local/share/Steam");
            let registered = plan.action.named_selection().and_then(|name| {
                crate::runtime_config::wine_cellar_current_catalog(Some(&root))
                    .and_then(|catalog| catalog.wine_cellar_registration(name))
            });
            apply_local_selection(&plan, &WriteApproval::for_plan(&plan), &ActiveSession::idle(),
                Some(&root), registered.as_ref())
        };
        let named = || ToolChoice::Named("fixture-same".into());
        apply(action(APP, named())).unwrap();
        let global_action = CompatWriteAction::SetGlobalDefault { tool: Some("fixture-same".into()) };
        apply(global_action.clone()).unwrap();
        let ordinary = LocalSelectionReadback::bind(&action(APP, named())).unwrap();
        let ordinary_other = LocalSelectionReadback::bind(&action(APP + 1, ToolChoice::Default)).unwrap();
        let ordinary_global = LocalSelectionReadback::bind(&global_action).unwrap();
        assert!(ordinary.allows_ordinary_cache());
        assert_eq!(ordinary.read().unwrap().as_deref(), Some("fixture-same"));
        assert_eq!(ordinary_other.read().unwrap(), None); // never inherits the global pin
        assert_eq!(ordinary_global.read().unwrap().as_deref(), Some("fixture-same"));
        let old_map = crate::app_protons();
        let old_global = crate::proton_override();
        let mut context = CompatWriteContext { policy: WritePolicy::PermissionGated, ..Default::default() };
        refresh_local_selection_context(&mut context, Some(APP));
        assert_eq!(context.per_app, old_map);
        assert_eq!(context.global_default, old_global);
        let install = CompatWriteAction::InstallTool {
            flavor: "ProtonGE".into(), tag: "fixture".into(), dir_name: "fixture".into(),
            release_url: "https://github.com/example/fixture/releases/tag/fixture".into(), overwrite: false,
        };
        let remove = CompatWriteAction::RemoveTool { tool_name: "fixture".into(), dir_name: "fixture".into() };
        assert!(ensure_local_selection_scope(&install).is_ok());
        assert!(ensure_local_selection_scope(&remove).is_ok());
        let config = crate::runtime_config::config_path_in(&base, APP);
        assert!(!config.exists());

        let ron = root.join("qa-app.ron");
        let cloud = root.join("cloud");
        fs::DirBuilder::new().create(&cloud).unwrap();
        fs::set_permissions(&cloud, fs::Permissions::from_mode(0o700)).unwrap();
        let mut seed = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&ron).unwrap();
        seed.write_all(b"()").unwrap();
        drop(seed);
        let seed = fs::File::open(&ron).unwrap();
        assert_eq!(std::env::var_os("AURORA_PERSISTENCE_PATH").as_deref(), Some(ron.as_os_str()));
        let id = APP.to_string();
        assert!(std::env::var_os("STEAM_ROOT").is_none()); // Cloud scope, not Transfers
        crate::store::begin_qa_transfers(Some(&seed), None, Some(cloud.as_os_str()), Some(OsStr::new(&id))).unwrap();

        assert!(!ordinary.allows_ordinary_cache());
        assert!(ordinary.read().is_err());
        assert!(ordinary_other.read().is_err());
        assert!(ordinary_global.read().is_err());
        assert!(LocalSelectionReadback::bind(&global_action).is_err());
        refresh_local_selection_context(&mut context, Some(APP));
        assert!(context.per_app.is_empty() && context.global_default.is_none());
        for blocked in [global_action.clone(), CompatWriteAction::SetGlobalDefault { tool: None }, install.clone(), remove.clone()] {
            assert!(matches!(plan_compat_write(&context, blocked.clone()),
                Err(CompatWriteError::IoFailed(reason)) if reason.contains("Private Play QA")));
            assert!(matches!(apply(blocked),
                Err(CompatWriteError::IoFailed(reason)) if reason.contains("Private Play QA")));
        }
        let removal_plan = CompatWritePlan { action: remove, confined_path: Some(root.join("fixture")), fallback_notice: None };
        assert!(matches!(execute_confined_remove(&removal_plan, &WriteApproval::for_plan(&removal_plan),
            &ActiveSession::idle(), root), Err(CompatWriteError::IoFailed(reason)) if reason.contains("Private Play QA")));
        assert_eq!(crate::proton_override(), old_global);
        let private = LocalSelectionReadback::bind(&action(APP, named())).unwrap();
        assert!(!private.allows_ordinary_cache());
        assert_eq!(private.read().unwrap(), None); // stale ordinary same-name pin must not match
        const MISSING: &str = "aurora-w124-fixture-not-installed";
        let rejected = apply(action(APP, ToolChoice::Named(MISSING.into())));
        // ARM64 requires a current registration before entering the private
        // writer. Verify that writer's own rejection independently.
        assert!(matches!(rejected, Err(CompatWriteError::SelectionRegistrationChanged)));
        assert_eq!(private.read().unwrap(), None);
        let err = crate::try_set_app_proton(APP, Some(MISSING.into())).unwrap_err();
        assert!(err.to_string().contains("not installed"), "{err}");
        assert_eq!(private.read().unwrap(), None);
        apply(action(APP, named())).unwrap();
        assert_eq!(private.read().unwrap().as_deref(), Some("fixture-same"));
        for choice in [named(), ToolChoice::Default] {
            assert!(matches!(apply(action(APP + 1, choice)), Err(CompatWriteError::IoFailed(_))));
        }
        assert!(LocalSelectionReadback::bind(&action(APP + 1, ToolChoice::Default)).is_err());
        assert_eq!(private.read().unwrap().as_deref(), Some("fixture-same"));
        apply(action(APP, ToolChoice::Named("fixture-private".into()))).unwrap();
        refresh_local_selection_context(&mut context, Some(APP));
        assert_eq!(context.per_app, BTreeMap::from([(APP, "fixture-private".to_owned())]));
        assert!(context.global_default.is_none());
        refresh_local_selection_context(&mut context, None);
        assert_eq!(context.per_app, BTreeMap::from([(APP, "fixture-private".to_owned())]));
        apply(action(APP, ToolChoice::Default)).unwrap();
        refresh_local_selection_context(&mut context, Some(APP));
        assert!(context.per_app.is_empty() && context.global_default.is_none());
        assert_eq!(private.read().unwrap(), None); // valid, explicit reset

        // A second hard link invalidates only the synthetic pinned seed.
        fs::hard_link(&ron, root.join("w124-fixture-alias")).unwrap();
        assert!(private.read().is_err()); // NOT Ok(None), even though last value was a reset.
        refresh_local_selection_context(&mut context, Some(APP));
        assert!(context.per_app.is_empty() && context.global_default.is_none());
        assert!(matches!(apply(global_action), Err(CompatWriteError::IoFailed(reason)) if reason.contains("Private Play QA")));
        assert_eq!(crate::proton_override(), old_global);
        assert!(LocalSelectionReadback::bind(&action(APP, ToolChoice::Default)).is_err());
        for choice in [named(), ToolChoice::Default] {
            assert!(matches!(apply(action(APP, choice)), Err(CompatWriteError::IoFailed(_))));
        }
        assert_eq!(crate::app_protons(), old_map);
        assert!(!config.exists());
        assert_eq!(fs::read(&ron).unwrap(), b"()");
        println!("W124_COMPAT_READBACK_OK");
    }

    #[test]
    fn read_only_is_strict_default_and_blocks_all_write_actions() {
        let (_tmp, root, compat) = setup_steam_root();
        let ctx = CompatWriteContext {
            steam_root: Some(root),
            installed: sample_tools(&compat),
            ..Default::default()
        };
        assert_eq!(ctx.policy, WritePolicy::ReadOnly);

        for action in [
            CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("GE-Proton10-34".into()),
            },
            CompatWriteAction::SetGlobalDefault {
                tool: Some("GE-Proton10-34".into()),
            },
            CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "GE-Proton10-35".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                overwrite: false,
            },
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        ] {
            assert_eq!(
                plan_compat_write(&ctx, action),
                Err(CompatWriteError::ReadOnlyRejected)
            );
        }
    }

    #[test]
    fn active_tool_protection_blocks_remove_overwrite_and_running_game_mutation() {
        let (_tmp, root, compat) = setup_steam_root();
        let mut active = ActiveSession::idle();
        active.add_active_app(100);
        active.add_active_tool_name("GE-Proton10-34");
        active.add_active_tool_dir(&compat.join("GE-Proton10-34"));

        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: sample_tools(&compat),
            global_default: None,
            per_app: BTreeMap::from([(100, "GE-Proton10-34".into())]),
            active,
        };

        // Refuses deleting the active tool (even with different casing).
        let remove_err = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "ge-proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        )
        .unwrap_err();
        assert!(matches!(remove_err, CompatWriteError::ActiveToolInUse { .. }));

        // Refuses overwriting the active tool.
        let overwrite_err = plan_compat_write(
            &ctx,
            CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-34".into(),
                overwrite: true,
            },
        )
        .unwrap_err();
        assert!(matches!(overwrite_err, CompatWriteError::ActiveToolInUse { .. }));

        // Refuses changing the running game's compatibility tool.
        let app_err = plan_compat_write(
            &ctx,
            CompatWriteAction::SelectAppTool {
                app_id: 100,
                choice: ToolChoice::Named("proton-experimental-arm64".into()),
            },
        )
        .unwrap_err();
        assert!(matches!(app_err, CompatWriteError::ActiveToolInUse { .. }));

        // Non-running game can still select a tool while app 100 runs.
        let other_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::SelectAppTool {
                app_id: 200,
                choice: ToolChoice::Named("proton-experimental-arm64".into()),
            },
        )
        .unwrap();
        assert_eq!(other_plan.permission_method(), "wine_cellar_select_app_tool");

        // Ambiguous playback state fails closed for destructive actions.
        let ambiguous_ctx = CompatWriteContext {
            active: ActiveSession::ambiguous(),
            ..ctx
        };
        assert!(matches!(
            plan_compat_write(
                &ambiguous_ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-34".into(),
                }
            ),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));
    }

    #[test]
    fn refreshed_catalog_after_card_removal_only_suggests_a_fallback() {
        let card_pin = "GE-Proton10-34";
        let mut catalog = sample_tools(Path::new("/fixture/compatibilitytools.d"));
        assert!(matches!(inspect_tool_selection(card_pin, &catalog), ToolHealth::Available { .. }));
        catalog.retain(|tool| tool.name != card_pin);
        let ToolHealth::MissingOrInvalid(notice) = inspect_tool_selection(card_pin, &catalog)
            else { panic!("missing removable tool must be diagnosed"); };
        assert_eq!(notice.fallback_tool.as_deref(), Some("proton-experimental-arm64"));
        assert_eq!(notice.missing_tool, card_pin);
        let ToolHealth::MissingOrInvalid(notice) = inspect_tool_selection(card_pin, &[])
            else { panic!("no installed tool"); };
        assert!(notice.fallback_tool.is_none());
    }

    #[test]
    fn missing_and_invalid_tools_surface_explicit_fallback_notices() {
        let (_tmp, root, compat) = setup_steam_root();
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root),
            installed: sample_tools(&compat),
            global_default: Some("Removed-Proton".into()),
            per_app: BTreeMap::from([(77, "Removed-Proton".into()), (88, "GE-Proton10-34".into())]),
            active: ActiveSession::idle(),
        };

        // Selecting a missing per-game tool surfaces a fallback notice naming Proton Experimental (ARM64).
        let err = plan_compat_write(
            &ctx,
            CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("GE-Proton9-99".into()),
            },
        )
        .unwrap_err();
        let CompatWriteError::MissingTool(notice) = err else {
            panic!("expected MissingTool, got {err:?}");
        };
        assert_eq!(notice.missing_tool, "GE-Proton9-99");
        assert_eq!(notice.fallback_tool.as_deref(), Some("proton-experimental-arm64"));
        assert_eq!(notice.affected_apps, vec![42]);
        assert!(notice.message.contains("Falling back to"));

        // Setting global default to an invalid tool name surfaces a clear fallback notice.
        let err = plan_compat_write(
            &ctx,
            CompatWriteAction::SetGlobalDefault {
                tool: Some("../evil".into()),
            },
        )
        .unwrap_err();
        let CompatWriteError::MissingTool(notice) = err else {
            panic!("expected MissingTool, got {err:?}");
        };
        assert!(notice.affects_global_default);
        assert!(notice.fallback_tool.is_some());

        // Detecting missing configured tools catches global + per-game pins.
        let notices = detect_missing_configured_tools(
            &ctx.installed,
            ctx.global_default.as_deref(),
            &ctx.per_app,
        );
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].missing_tool, "Removed-Proton");
        assert!(notices[0].affects_global_default);
        assert_eq!(notices[0].affected_apps, vec![77]);
        assert_eq!(
            notices[0].fallback_tool.as_deref(),
            Some("proton-experimental-arm64")
        );

        // Removing a pinned tool attaches a fallback notice to the validated plan.
        let remove_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        )
        .unwrap();
        let notice = remove_plan.fallback_notice.as_ref().unwrap();
        assert_eq!(notice.affected_apps, vec![88]);
        assert_eq!(
            notice.fallback_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
    }

    #[test]
    fn strict_path_confinement_blocks_traversal_and_protected_system_tools() {
        let (_tmp, root, compat) = setup_steam_root();
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: sample_tools(&compat),
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };

        for bad_dir in [
            "",
            ".",
            "..",
            "../steamapps",
            "a/b",
            "a\\b",
            ".hidden",
            "-flag",
            "tool\0name",
            "bad\u{202e}name",
        ] {
            assert_eq!(
                confine_compat_tool_path(&root, bad_dir),
                Err(CompatWriteError::PathOutsideCompatDir),
                "{bad_dir:?}"
            );
            assert_eq!(
                plan_compat_write(
                    &ctx,
                    CompatWriteAction::RemoveTool {
                        tool_name: "GE-Proton10-34".into(),
                        dir_name: bad_dir.into(),
                    }
                ),
                Err(CompatWriteError::PathOutsideCompatDir),
                "{bad_dir:?}"
            );
        }

        // Valve-managed Proton cannot be deleted through Wine Cellar.
        assert_eq!(
            plan_compat_write(
                &ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "proton-experimental-arm64".into(),
                    dir_name: "GE-Proton10-34".into(),
                }
            ),
            Err(CompatWriteError::ProtectedSystemTool(
                "proton-experimental-arm64".into()
            ))
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_in_compat_root_target_or_children_are_rejected() {
        use std::os::unix::fs::symlink;

        let (_tmp, root, compat) = setup_steam_root();
        let outside = root.parent().unwrap().join("outside");
        fs::create_dir_all(&outside).unwrap();

        // 1. Direct symlink target inside compatibilitytools.d
        symlink(&outside, compat.join("SymlinkTool")).unwrap();
        assert_eq!(
            confine_compat_tool_path(&root, "SymlinkTool"),
            Err(CompatWriteError::SymlinkRejected)
        );

        // 2. Nested symlink inside an existing tool directory
        symlink(&outside, compat.join("GE-Proton10-34").join("escape")).unwrap();
        assert_eq!(
            confine_compat_tool_path(&root, "GE-Proton10-34"),
            Err(CompatWriteError::SymlinkRejected)
        );

        // 3. Symlinked compatibilitytools.d root itself
        let alt_root = root.parent().unwrap().join("alt_steam");
        fs::create_dir_all(&alt_root).unwrap();
        symlink(&outside, alt_root.join("compatibilitytools.d")).unwrap();
        assert_eq!(
            verified_compat_tools_dir(&alt_root),
            Err(CompatWriteError::SymlinkRejected)
        );
    }

    #[test]
    fn permission_gated_execution_requires_exact_approval_and_rechecks_active_tools() {
        let (_tmp, root, compat) = setup_steam_root();
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: sample_tools(&compat),
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let plan = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        )
        .unwrap();

        // Denied or mismatched approval cannot execute.
        assert!(matches!(
            execute_confined_remove(&plan, &WriteApproval::Denied, &ActiveSession::idle(), &root),
            Err(CompatWriteError::PermissionRequired { .. })
        ));
        let wrong_approval = WriteApproval::Approved {
            method: plan.permission_method().to_owned(),
            args: json!({"action": "remove_tool", "dir_name": "Other", "tool_name": "Other"}),
        };
        assert!(matches!(
            execute_confined_remove(&plan, &wrong_approval, &ActiveSession::idle(), &root),
            Err(CompatWriteError::PermissionRequired { .. })
        ));

        // Tool becoming active between plan and execution still blocks deletion.
        let approval = WriteApproval::for_plan(&plan);
        let mut late_active = ActiveSession::idle();
        late_active.add_active_tool_name("GE-Proton10-34");
        assert!(matches!(
            execute_confined_remove(&plan, &approval, &late_active, &root),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));
        assert!(compat.join("GE-Proton10-34").is_dir());

        // With exact approval and idle session, confined removal succeeds.
        execute_confined_remove(&plan, &approval, &ActiveSession::idle(), &root).unwrap();
        assert!(!compat.join("GE-Proton10-34").exists());
    }

    #[test]
    fn confined_remove_handles_proton_internal_symlinks_and_large_trees_without_following_symlinks() {
        let (_tmp, root, compat) = setup_steam_root();
        let ge_dir = compat.join("GE-Proton11-19-aarch64");
        let lib_dir = ge_dir.join("files/lib");
        let share_dir = ge_dir.join("files/share/wine/nls");
        fs::create_dir_all(&lib_dir).unwrap();
        fs::create_dir_all(&share_dir).unwrap();
        fs::write(ge_dir.join("proton"), b"#!/usr/bin/env python3\n").unwrap();
        let real_so = lib_dir.join("libvkd3d.so.1");
        fs::write(&real_so, b"elf").unwrap();

        let outside = root.parent().unwrap().join("outside_sentinel");
        fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep.txt");
        fs::write(&sentinel, b"do-not-delete").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Legitimate internal `.so` symlink inside a real Proton build.
            symlink("libvkd3d.so.1", lib_dir.join("libvkd3d.so")).unwrap();
            // Even an external symlink inside the tool dir must NEVER be followed on removal.
            symlink(&outside, ge_dir.join("files/share/external_link")).unwrap();
            // Direct top-level symlink inside compatibilitytools.d must still fail closed.
            symlink(&outside, compat.join("SymlinkTool")).unwrap();
        }

        // Exceed `MAX_WALK_ENTRIES` (8192) to mirror real Proton file counts (~15k+ files).
        for bucket in 0..84 {
            let sub = share_dir.join(format!("b{bucket:02}"));
            fs::create_dir_all(&sub).unwrap();
            for item in 0..100 {
                fs::write(sub.join(format!("f{item:02}")), b"").unwrap();
            }
        }

        let mut installed = sample_tools(&compat);
        installed.push(CompatToolEntry {
            name: "GE-Proton11-19-aarch64".into(),
            display: "GE-Proton11-19-aarch64".into(),
            dir: Some(ge_dir.clone()),
            valve_managed: false,
        });
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed,
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };

        // Non-overwrite install against an existing real Proton dir reports ToolAlreadyExists.
        assert_eq!(
            plan_compat_write(
                &ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "GE-Proton11-19-aarch64".into(),
                    dir_name: "GE-Proton11-19-aarch64".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton11-19".into(),
                    overwrite: false,
                }
            ),
            Err(CompatWriteError::ToolAlreadyExists(
                "GE-Proton11-19-aarch64".into()
            ))
        );

        #[cfg(unix)]
        assert_eq!(
            plan_compat_write(
                &ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "SymlinkTool".into(),
                    dir_name: "SymlinkTool".into(),
                }
            ),
            Err(CompatWriteError::SymlinkRejected)
        );

        let plan = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton11-19-aarch64".into(),
                dir_name: "GE-Proton11-19-aarch64".into(),
            },
        )
        .expect("real Proton directory with internal symlinks and >8192 files must plan cleanly");
        let approval = WriteApproval::for_plan(&plan);
        execute_confined_remove(&plan, &approval, &ActiveSession::idle(), &root)
            .expect("confined removal must delete real Proton directory cleanly");

        assert!(!ge_dir.exists(), "target Proton directory must be removed");
        assert!(compat.join("GE-Proton10-34").is_dir(), "sibling tool must remain intact");
        assert_eq!(
            fs::read(&sentinel).unwrap(),
            b"do-not-delete",
            "removal must never follow symlinks outside the confined tool directory"
        );
    }

    #[test]
    fn from_client_state_tracks_running_and_launching_sessions() {
        let (_tmp, _root, compat) = setup_steam_root();
        let tools = sample_tools(&compat);
        let mut state = crate::State::default();
        state.launching = Some(55);
        let pins = BTreeMap::from([(55, "GE-Proton10-34".into())]);
        let session = ActiveSession::from_client_state(&state, &tools, None, &pins);
        assert!(session.is_app_active(55));
        assert!(!session.is_app_active(56));
        assert!(session.is_tool_active("GE-Proton10-34", None, None));
        assert!(!session.is_tool_active("proton-experimental-arm64", None, None));
    }

    #[test]
    fn tool_dir_and_url_validation_rejects_traversal_and_malformed_versions() {
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "a/b",
            "a\\b",
            "C:evil",
            ".hidden",
            "-flag",
            "tool\0name",
            "bad\u{202e}name",
            "CON",
            "nul.txt",
            "COM1",
            "LPT9",
            "tool.",
            "proton_",
            "proton_0",
            "proton_-1",
            "proton_999999999999999999999",
        ] {
            assert!(!is_valid_tool_name(bad), "tool name {bad:?}");
        }
        let too_long = "a".repeat(MAX_TOOL_NAME_BYTES + 1);
        assert!(!is_valid_tool_name(&too_long));
        for good in [
            "proton_11",
            "proton_11-arm64",
            "proton_experimental_arm64",
            "proton-experimental-arm64",
            "GE-Proton10-34",
            "proton-cachyos-11.0-arm64",
            "tool_1+2",
        ] {
            assert!(is_valid_tool_name(good), "tool name {good:?}");
        }

        for bad_dir in [
            "",
            ".",
            "..",
            "../steamapps",
            "a/b",
            "a\\b",
            ".hidden",
            "-flag",
            "tool\0name",
            "bad\u{202e}name",
            "CON",
            "nul.txt",
            "COM1",
            "trailing.",
            "trailing ",
            " leading",
            "a..b",
        ] {
            assert!(!is_valid_dir_name(bad_dir), "dir name {bad_dir:?}");
        }
        let too_long_dir = "b".repeat(MAX_TOOL_NAME_BYTES + 1);
        assert!(!is_valid_dir_name(&too_long_dir));
        for good_dir in [
            "GE-Proton10-34",
            "Proton10.0",
            "tool_1+2",
            "Wine Cellar Tool",
        ] {
            assert!(is_valid_dir_name(good_dir), "dir name {good_dir:?}");
        }

        for bad_url in [
            "http://github.com/a/b",
            "https://github.com.evil.example/a",
            "https://user@github.com/a",
            "https://github.com:8443/a",
            "https://github.com/a/../b",
            "https://github.com/%2e%2e/b",
            "https://github.com/%2E./b",
            "https://github.com/a%2fb",
            "https://github.com/%zz",
            "https://github.com/a#fragment",
            "https://github.com/bad\npath",
        ] {
            assert!(!is_valid_release_url(bad_url), "url {bad_url:?}");
        }
        for good_url in [
            "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35",
            "https://github.com/org/repo/releases/download/v1/tool%20name.tar.gz?x=1",
            "https://objects.githubusercontent.com/release/asset.zip",
        ] {
            assert!(is_valid_release_url(good_url), "url {good_url:?}");
        }
    }

    #[test]
    fn malformed_entries_are_ignored_and_duplicate_proton_tools_are_deduped() {
        let (_tmp, _root, compat) = setup_steam_root();
        let not_a_dir = compat.join("NotADir");
        fs::write(&not_a_dir, b"not a directory").unwrap();
        assert_eq!(
            confine_compat_tool_path(_root.as_path(), "NotADir"),
            Err(CompatWriteError::PathOutsideCompatDir)
        );

        let valid_ge = CompatToolEntry {
            name: "GE-Proton10-34".into(),
            display: "GE-Proton 10-34".into(),
            dir: Some(compat.join("GE-Proton10-34")),
            valve_managed: false,
        };
        let duplicate_ge = CompatToolEntry {
            name: "ge-proton10-34".into(),
            display: "Duplicate GE".into(),
            dir: Some(compat.join("GE-Elsewhere")),
            valve_managed: true,
        };
        let malformed = vec![
            CompatToolEntry {
                name: "Escape-Proton".into(),
                display: "Escape".into(),
                dir: Some(PathBuf::from("..").join("outside")),
                valve_managed: false,
            },
            CompatToolEntry {
                name: "proton_999999999999999999999".into(),
                display: "Overflow Proton".into(),
                dir: Some(compat.join("GE-Proton10-34")),
                valve_managed: true,
            },
            CompatToolEntry {
                name: "GE-Proton10-35".into(),
                display: "   ".into(),
                dir: Some(compat.join("GE-Proton10-34")),
                valve_managed: false,
            },
            CompatToolEntry {
                name: "GE-Proton10-36".into(),
                display: "bad\u{202e}label".into(),
                dir: Some(compat.join("GE-Proton10-34")),
                valve_managed: false,
            },
            CompatToolEntry {
                name: "File-Tool".into(),
                display: "File Tool".into(),
                dir: Some(not_a_dir.clone()),
                valve_managed: false,
            },
        ];

        let mut installed = malformed.clone();
        installed.push(valid_ge.clone());
        installed.push(duplicate_ge);

        assert_eq!(find_installed_tool(&installed, "Escape-Proton"), None);
        assert_eq!(find_installed_tool(&installed, "File-Tool"), None);
        assert_eq!(find_installed_tool(&installed, "GE-Proton10-35"), None);
        assert_eq!(
            find_installed_tool(&installed, "GE-Proton10-36").is_none(),
            true
        );
        let selected = find_installed_tool(&installed, "GE-Proton10-34").unwrap();
        assert_eq!(selected.display, "GE-Proton 10-34");

        let fallback = pick_fallback_tool(&installed, None).unwrap();
        assert_eq!(fallback.name, "GE-Proton10-34");
        assert_eq!(fallback.display, "GE-Proton 10-34");

        let notice = inspect_tool_selection("Escape-Proton", &installed);
        assert!(matches!(notice, ToolHealth::MissingOrInvalid(_)));
        let notice = inspect_tool_selection("proton_999999999999999999999", &installed);
        assert!(matches!(notice, ToolHealth::MissingOrInvalid(_)));

        let duplicate_only = vec![
            valid_ge.clone(),
            CompatToolEntry {
                name: "GE-Proton10-34".into(),
                display: "Second Copy".into(),
                dir: Some(compat.join("GE-Other")),
                valve_managed: true,
            },
        ];
        assert_eq!(
            pick_fallback_tool(&duplicate_only, None).unwrap().display,
            "GE-Proton 10-34"
        );

        let notices = detect_missing_configured_tools(
            &installed,
            Some("proton_999999999999999999999"),
            &BTreeMap::new(),
        );
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].fallback_tool.as_deref(),
            Some("GE-Proton10-34")
        );
    }

    #[test]
    fn active_game_pins_block_remove_and_overwrite_without_active_session_helpers() {
        let (_tmp, root, compat) = setup_steam_root();
        let valve_dir = compat.join("ValveProton");
        fs::create_dir_all(&valve_dir).unwrap();
        let installed = vec![
            CompatToolEntry {
                name: "GE-Proton10-34".into(),
                display: "GE-Proton 10-34".into(),
                dir: Some(compat.join("GE-Proton10-34")),
                valve_managed: false,
            },
            CompatToolEntry {
                name: "proton_11".into(),
                display: "Proton 11".into(),
                dir: Some(valve_dir.clone()),
                valve_managed: true,
            },
        ];

        let mut active = ActiveSession::idle();
        active.add_active_app(100);
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: installed.clone(),
            global_default: None,
            per_app: BTreeMap::from([(100, "GE-Proton10-34".into())]),
            active,
        };
        assert!(matches!(
            plan_compat_write(
                &ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-34".into(),
                }
            ),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));
        assert!(matches!(
            plan_compat_write(
                &ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-34".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-34".into(),
                    overwrite: true,
                }
            ),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));

        let mut active_global = ActiveSession::idle();
        active_global.add_active_app(101);
        let global_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: installed.clone(),
            global_default: Some("GE-Proton10-34".into()),
            per_app: BTreeMap::new(),
            active: active_global,
        };
        assert!(matches!(
            plan_compat_write(
                &global_ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-34".into(),
                }
            ),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));

        let mut active_missing_pin = ActiveSession::idle();
        active_missing_pin.add_active_app(102);
        let fallback_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: vec![installed[0].clone()],
            global_default: None,
            per_app: BTreeMap::from([(102, "Removed-Proton".into())]),
            active: active_missing_pin,
        };
        assert!(matches!(
            plan_compat_write(
                &fallback_ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-34".into(),
                }
            ),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));

        let idle_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed,
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        // A crafted tool name cannot delete a Valve-managed directory via another folder name.
        assert_eq!(
            plan_compat_write(
                &idle_ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "ValveProton".into(),
                }
            ),
            Err(CompatWriteError::ProtectedSystemTool("proton_11".into()))
        );
        // Overwriting a Valve-managed directory inside compatibilitytools.d is refused.
        assert_eq!(
            plan_compat_write(
                &idle_ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "proton_11".into(),
                    dir_name: "ValveProton".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                    overwrite: true,
                }
            ),
            Err(CompatWriteError::ProtectedSystemTool("proton_11".into()))
        );
        // Duplicate installs of the same Proton/custom tool into another folder are refused.
        assert_eq!(
            plan_compat_write(
                &idle_ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "GE-Proton10-34".into(),
                    dir_name: "GE-Proton10-35".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-34".into(),
                    overwrite: false,
                }
            ),
            Err(CompatWriteError::ToolAlreadyExists("GE-Proton10-34".into()))
        );
    }

    #[test]
    fn from_client_state_handles_missing_invalid_and_native_pins() {
        let (_tmp, _root, compat) = setup_steam_root();
        let tools = sample_tools(&compat);
        let mut state = crate::State::default();
        state.playing = Some(7);

        let invalid_pins = BTreeMap::from([(7, "../evil".into())]);
        let session = ActiveSession::from_client_state(&state, &tools, None, &invalid_pins);
        assert!(session.is_app_active(7));
        assert!(session.is_tool_active("proton-experimental-arm64", None, None));
        assert!(!session.is_tool_active("GE-Proton10-34", None, None));

        let missing_pins = BTreeMap::from([(7, "GE-Proton9-99".into())]);
        let session = ActiveSession::from_client_state(&state, &tools, None, &missing_pins);
        assert!(session.is_tool_active("proton-experimental-arm64", None, None));
        assert!(!session.is_tool_active("GE-Proton10-34", None, None));

        let session = ActiveSession::from_client_state(
            &state,
            &tools,
            Some("Gone-Proton"),
            &BTreeMap::new(),
        );
        assert!(session.is_tool_active("proton-experimental-arm64", None, None));

        let empty: Vec<CompatToolEntry> = Vec::new();
        let session = ActiveSession::from_client_state(
            &state,
            &empty,
            None,
            &BTreeMap::new(),
        );
        assert!(session.is_ambiguous());
        assert!(session.is_tool_active("anything", None, None));

        let native_pins = BTreeMap::from([(7, crate::NATIVE.to_owned())]);
        let session =
            ActiveSession::from_client_state(&state, &empty, None, &native_pins);
        assert!(!session.is_ambiguous());
        assert!(!session.is_tool_active("anything", None, None));
    }

    #[test]
    fn read_only_default_and_invalid_inputs_fail_closed_before_mutation() {
        assert_eq!(WritePolicy::default(), WritePolicy::ReadOnly);
        assert_eq!(WriteApproval::default(), WriteApproval::Denied);
        let default_ctx = CompatWriteContext::default();
        assert_eq!(default_ctx.policy, WritePolicy::ReadOnly);
        assert!(default_ctx.steam_root.is_none());
        assert!(default_ctx.installed.is_empty());
        assert!(default_ctx.active.is_ambiguous() == false);

        for action in [
            CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("../evil".into()),
            },
            CompatWriteAction::SetGlobalDefault {
                tool: Some("GE-Proton10-34".into()),
            },
            CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "../escape".into(),
                release_url: "http://evil.example/tool".into(),
                overwrite: true,
            },
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "../escape".into(),
            },
        ] {
            assert_eq!(
                plan_compat_write(&default_ctx, action),
                Err(CompatWriteError::ReadOnlyRejected)
            );
        }

        let gated_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            ..Default::default()
        };
        assert_eq!(
            plan_compat_write(
                &gated_ctx,
                CompatWriteAction::RemoveTool {
                    tool_name: "GE-Proton10-34".into(),
                    dir_name: "../escape".into(),
                }
            ),
            Err(CompatWriteError::PathOutsideCompatDir)
        );
        assert_eq!(
            plan_compat_write(
                &gated_ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "GE-Proton10-35".into(),
                    dir_name: "..".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                    overwrite: false,
                }
            ),
            Err(CompatWriteError::PathOutsideCompatDir)
        );
        assert!(matches!(
            plan_compat_write(
                &gated_ctx,
                CompatWriteAction::InstallTool {
                    flavor: "UnknownFlavor".into(),
                    tag: "GE-Proton10-35".into(),
                    dir_name: "GE-Proton10-35".into(),
                    release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                    overwrite: false,
                }
            ),
            Err(CompatWriteError::InvalidFlavor(_))
        ));
        assert_eq!(
            plan_compat_write(
                &gated_ctx,
                CompatWriteAction::InstallTool {
                    flavor: "ProtonGE".into(),
                    tag: "GE-Proton10-35".into(),
                    dir_name: "GE-Proton10-35".into(),
                    release_url: "https://github.com/a/%2e%2e/b".into(),
                    overwrite: false,
                }
            ),
            Err(CompatWriteError::InvalidReleaseUrl)
        );

        let invalid_app_plan = CompatWritePlan {
            action: CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("../evil".into()),
            },
            confined_path: None,
            fallback_notice: None,
        };
        let approval = WriteApproval::for_plan(&invalid_app_plan);
        assert_eq!(
            apply_local_selection(&invalid_app_plan, &approval, &ActiveSession::idle(), None, None),
            Err(CompatWriteError::InvalidToolName("../evil".into()))
        );
        let invalid_global_plan = CompatWritePlan {
            action: CompatWriteAction::SetGlobalDefault {
                tool: Some("..".into()),
            },
            confined_path: None,
            fallback_notice: None,
        };
        let approval = WriteApproval::for_plan(&invalid_global_plan);
        assert_eq!(
            apply_local_selection(&invalid_global_plan, &approval, &ActiveSession::idle(), None, None),
            Err(CompatWriteError::InvalidToolName("..".into()))
        );
        let active_plan = CompatWritePlan {
            action: CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Default,
            },
            confined_path: None,
            fallback_notice: None,
        };
        let approval = WriteApproval::for_plan(&active_plan);
        let mut active = ActiveSession::idle();
        active.add_active_app(42);
        assert!(matches!(
            apply_local_selection(&active_plan, &approval, &active, None, None),
            Err(CompatWriteError::ActiveToolInUse { .. })
        ));
    }
}
