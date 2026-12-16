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
        self.active_dirs.insert(stored);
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
            let effective = pinned
                .filter(|name| *name != crate::DEFAULT_PROTON)
                .or(global_default.filter(|name| !name.is_empty()))
                .or_else(|| pick_fallback_tool(installed, None).map(|t| t.name.as_str()));
            if let Some(name) = effective {
                session.add_active_tool_name(name);
                if let Some(entry) = find_installed_tool(installed, name) {
                    session.add_active_tool_name(&entry.name);
                    session.add_active_tool_name(&entry.display);
                    if let Some(dir) = &entry.dir {
                        session.add_active_tool_dir(dir);
                    }
                }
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

fn has_unsafe_unicode(text: &str) -> bool {
    text.chars().any(|c| {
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
    })
}

/// Validate a Steam compatibility tool internal identifier.
pub fn is_valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_BYTES
        && !name.contains("..")
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Validate a single directory leaf name inside `compatibilitytools.d`.
/// Rejects path traversal, separators, null bytes, leading dots/dashes,
/// control/bidi characters, and reserved names.
pub fn is_valid_dir_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > MAX_TOOL_NAME_BYTES
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.starts_with('-')
        || name.contains(['/', '\\', '\0', ':'])
        || name.contains("..")
        || has_unsafe_unicode(name)
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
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
    !path.split('/').any(|segment| {
        segment == "." || segment == ".." || segment.eq_ignore_ascii_case("%2e%2e")
    })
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

/// Find an installed compatibility tool by exact (case-insensitive) internal name.
pub fn find_installed_tool<'a>(
    installed: &'a [CompatToolEntry],
    name: &str,
) -> Option<&'a CompatToolEntry> {
    installed
        .iter()
        .find(|tool| tool.name.eq_ignore_ascii_case(name))
}

/// Pick the best available fallback compatibility tool from `installed`,
/// optionally excluding a tool name that is missing or about to be removed.
pub fn pick_fallback_tool<'a>(
    installed: &'a [CompatToolEntry],
    exclude_name: Option<&str>,
) -> Option<&'a CompatToolEntry> {
    let rank = |tool: &CompatToolEntry| -> (u8, u8, u32) {
        let lower = tool.name.to_ascii_lowercase();
        let arm = u8::from(
            lower.contains("arm64")
                || lower.contains("aarch64")
                || tool.display.to_ascii_lowercase().contains("arm64"),
        );
        if matches!(
            lower.as_str(),
            "proton_experimental" | "proton-experimental-arm64"
        ) {
            return (arm, 3, 0);
        }
        let stripped = lower.strip_suffix("-arm64").unwrap_or(&lower);
        if let Some(major) = stripped
            .strip_prefix("proton_")
            .and_then(|v| v.parse::<u32>().ok())
        {
            return (arm, 2, major);
        }
        (arm, u8::from(tool.valve_managed), 0)
    };
    installed
        .iter()
        .filter(|tool| {
            is_valid_tool_name(&tool.name)
                && exclude_name.is_none_or(|ex| !tool.name.eq_ignore_ascii_case(ex))
        })
        .max_by_key(|tool| rank(tool))
}

fn build_fallback_notice(
    missing_tool: &str,
    fallback: Option<&CompatToolEntry>,
    affected_apps: Vec<AppId>,
    affects_global_default: bool,
    reason: &str,
) -> FallbackNotice {
    let (fallback_tool, fallback_display, suffix) = match fallback {
        Some(tool) => (
            Some(tool.name.clone()),
            Some(tool.display.clone()),
            format!(
                "Falling back to '{}' ({}).",
                tool.display, tool.name
            ),
        ),
        None => (
            None,
            None,
            "No fallback Proton/Wine compatibility tool is installed; install a compatibility tool before launching.".to_owned(),
        ),
    };
    let message = format!("{reason} {suffix}");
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
    let fallback = pick_fallback_tool(installed, Some(requested));
    if !is_valid_tool_name(requested) {
        let notice = build_fallback_notice(
            requested,
            fallback,
            Vec::new(),
            false,
            &format!("Compatibility tool '{requested}' is invalid."),
        );
        return ToolHealth::MissingOrInvalid(notice);
    }
    if let Some(found) = find_installed_tool(installed, requested) {
        ToolHealth::Available {
            canonical_name: found.name.clone(),
            display_name: found.display.clone(),
        }
    } else {
        let notice = build_fallback_notice(
            requested,
            fallback,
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
            let steam_root = ctx
                .steam_root
                .as_deref()
                .ok_or(CompatWriteError::UnverifiedCompatRoot)?;
            let target = confine_compat_tool_path(steam_root, &dir_name)?;
            if target.exists && !overwrite {
                return Err(CompatWriteError::ToolAlreadyExists(dir_name));
            }
            if target.exists || ctx.active.is_ambiguous() {
                if ctx
                    .active
                    .is_tool_active(&tag, Some(&dir_name), Some(&target.path))
                {
                    return Err(CompatWriteError::ActiveToolInUse {
                        tool: tag,
                        reason: "tool is active in a running game or launch session".to_owned(),
                    });
                }
                for entry in &ctx.installed {
                    let same_dir = entry
                        .dir
                        .as_deref()
                        .is_some_and(|d| d == target.path || fs::canonicalize(d).ok().as_deref() == Some(target.path.as_path()));
                    if same_dir
                        && ctx
                            .active
                            .is_tool_active(&entry.name, Some(&dir_name), entry.dir.as_deref())
                    {
                        return Err(CompatWriteError::ActiveToolInUse {
                            tool: entry.name.clone(),
                            reason: "target directory belongs to a tool in active use".to_owned(),
                        });
                    }
                }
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
            if let Some(entry) = find_installed_tool(&ctx.installed, &tool_name)
                && entry.valve_managed
            {
                return Err(CompatWriteError::ProtectedSystemTool(entry.name.clone()));
            }
            let steam_root = ctx
                .steam_root
                .as_deref()
                .ok_or(CompatWriteError::UnverifiedCompatRoot)?;
            let target = confine_compat_tool_path(steam_root, &dir_name)?;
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
            let canonical_name = find_installed_tool(&ctx.installed, &tool_name)
                .map(|entry| entry.name.clone())
                .unwrap_or_else(|| tool_name.clone());
            // Refuse deleting a Valve or system-managed tool even if a crafted
            // request supplied another directory name.
            for entry in &ctx.installed {
                if entry.valve_managed && entry.name.eq_ignore_ascii_case(&canonical_name) {
                    return Err(CompatWriteError::ProtectedSystemTool(entry.name.clone()));
                }
            }
            if ctx
                .active
                .is_tool_active(&canonical_name, Some(&dir_name), Some(&target.path))
            {
                return Err(CompatWriteError::ActiveToolInUse {
                    tool: canonical_name,
                    reason: "tool is currently in use by a running game or active launch session"
                        .to_owned(),
                });
            }
            // Check whether saved global default or non-running games pin this tool
            // so we surface an explicit fallback notice before removal.
            let affects_global = ctx
                .global_default
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(&canonical_name) || g.eq_ignore_ascii_case(&dir_name));
            let affected_apps: Vec<AppId> = ctx
                .per_app
                .iter()
                .filter(|(_, pinned)| {
                    pinned.eq_ignore_ascii_case(&canonical_name)
                        || pinned.eq_ignore_ascii_case(&dir_name)
                })
                .map(|(&app_id, _)| app_id)
                .collect();
            let fallback_notice = if affects_global || !affected_apps.is_empty() {
                let fallback = pick_fallback_tool(&ctx.installed, Some(&canonical_name));
                Some(build_fallback_notice(
                    &canonical_name,
                    fallback,
                    affected_apps,
                    affects_global,
                    &format!("Removing '{canonical_name}' affects saved compatibility selections."),
                ))
            } else {
                None
            };
            Ok(CompatWritePlan {
                action: CompatWriteAction::RemoveTool {
                    tool_name: canonical_name,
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

/// Apply a validated and explicitly approved local compatibility selection
/// (`SelectAppTool` or `SetGlobalDefault`).
pub fn apply_local_selection(
    plan: &CompatWritePlan,
    approval: &WriteApproval,
    active: &ActiveSession,
) -> Result<(), CompatWriteError> {
    verify_approval(plan, approval)?;
    match &plan.action {
        CompatWriteAction::SelectAppTool { app_id, choice } => {
            if active.is_app_active(*app_id) {
                return Err(CompatWriteError::ActiveToolInUse {
                    tool: format!("app:{app_id}"),
                    reason: format!("app {app_id} became active before selection was applied"),
                });
            }
            let value = match choice {
                ToolChoice::Default => None,
                ToolChoice::Native => Some(crate::NATIVE.to_owned()),
                ToolChoice::DefaultProton => Some(crate::DEFAULT_PROTON.to_owned()),
                ToolChoice::Named(name) => Some(name.clone()),
            };
            crate::set_app_proton(*app_id, value);
            Ok(())
        }
        CompatWriteAction::SetGlobalDefault { tool } => {
            crate::set_proton_override(tool.clone());
            Ok(())
        }
        CompatWriteAction::InstallTool { .. } | CompatWriteAction::RemoveTool { .. } => {
            Err(CompatWriteError::PermissionRequired {
                method: plan.permission_method(),
            })
        }
    }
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
    let CompatWriteAction::RemoveTool {
        tool_name,
        dir_name,
    } = &plan.action
    else {
        return Err(CompatWriteError::PermissionRequired {
            method: plan.permission_method(),
        });
    };
    let target = confine_compat_tool_path(steam_root, dir_name)?;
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
    fs::remove_dir_all(&target.path).map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
    Ok(plan.fallback_notice.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
