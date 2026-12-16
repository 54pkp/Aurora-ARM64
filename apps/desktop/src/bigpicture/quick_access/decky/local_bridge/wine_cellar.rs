//! Permission-gated Wine Cellar write planner and validator for K09/P05b.
//!
//! Read-only remains the strict default (`WritePolicy::ReadOnly`). Even when
//! `AURORA_DECKY_WINE_CELLAR_WRITE=1` is explicitly enabled in a verified
//! non-demo/non-fixture session, every incoming `Task` frame is:
//! 1. parsed into one of the four typed compatibility-tool operations
//!    (`SelectAppTool`, `SetGlobalDefault`, `InstallTool`, `RemoveTool`);
//! 2. validated against active-tool protection, missing/invalid tool fallback
//!    detection, and strict `compatibilitytools.d` path confinement;
//! 3. checked against an exact per-operation K07 permission grant (never
//!    reusing `local_bridge_read` or wildcarding arguments);
//! 4. rebuilt from validated host types before touching local config,
//!    `compatibilitytools.d`, or the verified loopback backend.

use super::declaration::{self, Declaration};
use super::protocol;
use client::compat::{
    ActiveSession, CompatToolEntry, CompatWriteAction, CompatWriteContext, CompatWriteError,
    CompatWritePlan, ToolChoice, WritePolicy, detect_missing_configured_tools,
    find_installed_tool, pick_fallback_tool, plan_compat_write,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Explicit opt-in switch for Wine Cellar write planning. Absent or anything
/// other than `"1"` keeps the local bridge strictly read-only.
pub(super) const WRITE_ENV: &str = "AURORA_DECKY_WINE_CELLAR_WRITE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskParseError {
    Oversize,
    Malformed,
    UnsupportedTask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TaskValidationError {
    Parse(TaskParseError),
    Policy(CompatWriteError),
}

/// Read-only is the strict default. Fixtures, demos and preview sessions can
/// never enable Wine Cellar writes.
pub(super) fn write_policy(fixture: bool, bridge_ok: bool, env: Option<&str>) -> WritePolicy {
    if !fixture && bridge_ok && env == Some("1") {
        WritePolicy::PermissionGated
    } else {
        WritePolicy::ReadOnly
    }
}

fn app_id(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|id| *id != 0)
}

fn parse_select_app(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "appid" | "tool")) {
        return Err(TaskParseError::Malformed);
    }
    let app_id = task
        .get("appid")
        .and_then(app_id)
        .ok_or(TaskParseError::Malformed)?;
    let choice = match task.get("tool") {
        None | Some(Value::Null) => ToolChoice::Default,
        Some(Value::String(s)) if s.is_empty() => ToolChoice::Default,
        Some(Value::String(s)) if s == client::NATIVE => ToolChoice::Native,
        Some(Value::String(s)) if s == client::DEFAULT_PROTON => ToolChoice::DefaultProton,
        Some(Value::String(s)) => ToolChoice::Named(s.clone()),
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::SelectAppTool { app_id, choice })
}

fn parse_set_global_default(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "tool")) {
        return Err(TaskParseError::Malformed);
    }
    let tool = match task.get("tool") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::SetGlobalDefault { tool })
}

fn parse_install(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "install")) {
        return Err(TaskParseError::Malformed);
    }
    let install = task
        .get("install")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    if install.keys().any(|k| {
        !matches!(
            k.as_str(),
            "flavor" | "release" | "directory_name" | "overwrite"
        )
    }) {
        return Err(TaskParseError::Malformed);
    }
    let flavor = install
        .get("flavor")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let release = install
        .get("release")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    let release_url = release
        .get("url")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let dir_name = match install.get("directory_name") {
        None | Some(Value::Null) => tag.clone(),
        Some(Value::String(s)) => s.clone(),
        _ => return Err(TaskParseError::Malformed),
    };
    let overwrite = match install.get("overwrite") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::InstallTool {
        flavor,
        tag,
        dir_name,
        release_url,
        overwrite,
    })
}

fn parse_remove(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "uninstall" | "tool"))
    {
        return Err(TaskParseError::Malformed);
    }
    let body = match (task.get("uninstall"), task.get("tool")) {
        (Some(Value::Object(obj)), None) | (None, Some(Value::Object(obj))) => obj,
        _ => return Err(TaskParseError::Malformed),
    };
    if body.keys().any(|k| {
        !matches!(
            k.as_str(),
            "tool_name" | "display_name" | "directory_name"
        )
    }) {
        return Err(TaskParseError::Malformed);
    }
    let dir_name = body
        .get("directory_name")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let tool_name = body
        .get("tool_name")
        .and_then(Value::as_str)
        .or_else(|| body.get("display_name").and_then(Value::as_str))
        .unwrap_or(&dir_name)
        .to_owned();
    Ok(CompatWriteAction::RemoveTool {
        tool_name,
        dir_name,
    })
}

/// Parse one page-originated Wine Cellar `Task` JSON frame into a typed
/// compatibility-tool write action. Rejects unknown/unsupported tasks, extra
/// fields, malformed JSON, and oversized payloads.
pub(super) fn parse_task(data: &str) -> Result<CompatWriteAction, TaskParseError> {
    if data.len() > protocol::MAX_CLIENT_FRAME {
        return Err(TaskParseError::Oversize);
    }
    let value: Value = serde_json::from_str(data).map_err(|_| TaskParseError::Malformed)?;
    let map = value.as_object().ok_or(TaskParseError::Malformed)?;
    if map.get("type").and_then(Value::as_str) != Some("Task")
        || map.keys().any(|k| k != "type" && k != "task")
    {
        return Err(TaskParseError::Malformed);
    }
    let task = map
        .get("task")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    let kind = task
        .get("type")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?;
    match kind {
        "SelectAppCompatibilityTool" => parse_select_app(task),
        "SetGlobalDefaultCompatibilityTool" => parse_set_global_default(task),
        "InstallCompatibilityTool" => parse_install(task),
        "UninstallCompatibilityTool" | "RemoveCompatibilityTool" => parse_remove(task),
        _ => Err(TaskParseError::UnsupportedTask),
    }
}

/// Build the trusted installed-tool catalog from Steam's filesystem when
/// available, enriched with the host snapshot's `compatTools` entries.
pub(super) fn installed_tools(
    snapshot_tools: Option<&Value>,
    steam_root: Option<&Path>,
) -> Vec<CompatToolEntry> {
    let mut entries: Vec<CompatToolEntry> = steam_root
        .map(|root| {
            local::compat::compat_tools(root)
                .iter()
                .map(CompatToolEntry::from)
                .collect()
        })
        .unwrap_or_default();
    if let Some(rows) = snapshot_tools.and_then(Value::as_array) {
        for row in rows {
            let Some(name) = row.get("strToolName").and_then(Value::as_str) else {
                continue;
            };
            let Some(display) = row.get("strDisplayName").and_then(Value::as_str) else {
                continue;
            };
            if find_installed_tool(&entries, name).is_none() {
                entries.push(CompatToolEntry {
                    name: name.to_owned(),
                    display: display.to_owned(),
                    dir: None,
                    valve_managed: false,
                });
            }
        }
    }
    entries
}

/// Derive active-tool protection state from the host's trusted snapshot `info`.
///
/// If `runtime` is omitted while `apps` is present (e.g., `Playback::Multiple`
/// or ambiguous launch state), fails closed by marking the session ambiguous.
pub(super) fn active_session_from_snapshot(
    info: &Value,
    installed: &[CompatToolEntry],
    global_default: Option<&str>,
    per_app: &BTreeMap<u32, String>,
) -> ActiveSession {
    let mut session = ActiveSession::idle();
    let runtime = info.get("runtime");
    let running = runtime
        .and_then(|r| r.get("running"))
        .and_then(Value::as_bool);
    let game = info.get("game").and_then(Value::as_object);

    if runtime.is_none() && info.get("apps").is_some() {
        return ActiveSession::ambiguous();
    }
    if running != Some(true) && game.is_none() {
        return session;
    }

    let running_app = game.and_then(|g| g.get("appid")).and_then(app_id);
    if let Some(id) = running_app {
        session.add_active_app(id);
    } else if running == Some(true) {
        session.mark_ambiguous();
        return session;
    }

    let snapshot_tool = game
        .and_then(|g| g.get("compat_tool"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let pinned_tool = running_app
        .and_then(|id| per_app.get(&id))
        .map(String::as_str)
        .filter(|s| !s.is_empty());

    if pinned_tool == Some(client::NATIVE) {
        return session;
    }

    let effective = snapshot_tool
        .or_else(|| pinned_tool.filter(|name| *name != client::DEFAULT_PROTON))
        .or(global_default.filter(|s| !s.is_empty()))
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
        session.mark_ambiguous();
    }
    session
}

/// Parse and validate one Wine Cellar write task against the host's trusted
/// compatibility context.
pub(super) fn validate_task(
    ctx: &CompatWriteContext,
    data: &str,
) -> Result<CompatWritePlan, TaskValidationError> {
    if ctx.policy == WritePolicy::ReadOnly {
        return Err(TaskValidationError::Policy(
            CompatWriteError::ReadOnlyRejected,
        ));
    }
    let action = parse_task(data).map_err(TaskValidationError::Parse)?;
    plan_compat_write(ctx, action).map_err(TaskValidationError::Policy)
}

/// Per-operation K07 grant lookup key bound to the declaration, endpoint,
/// protocol, exact write capability and canonical operation arguments.
pub(super) fn grant_key(
    declaration: &Declaration,
    plan: &CompatWritePlan,
) -> (&'static str, Vec<Value>) {
    let args = declaration::write_capability_args(
        declaration,
        plan.permission_capability(),
        &plan.permission_args(),
    );
    (plan.permission_method(), vec![args])
}

/// Rebuild a minimal, strictly validated backend `InstallCompatibilityTool`
/// frame from an approved `CompatWritePlan`. Never forwards raw client JSON.
pub(super) fn build_backend_install_task(plan: &CompatWritePlan) -> Option<String> {
    let CompatWriteAction::InstallTool {
        flavor,
        tag,
        dir_name,
        release_url,
        overwrite,
    } = &plan.action
    else {
        return None;
    };
    let envelope = json!({
        "type": "Task",
        "task": {
            "type": "InstallCompatibilityTool",
            "install": {
                "flavor": flavor,
                "directory_name": dir_name,
                "overwrite": overwrite,
                "release": {
                    "url": release_url,
                    "tag_name": tag,
                }
            }
        }
    });
    serde_json::to_string(&envelope).ok()
}

/// Build a bounded, safe host-authored Wine Cellar `Notification` JSON frame
/// for surfacing active-tool protection refusals and fallback notices.
pub(super) fn notification_envelope(message: &str) -> Option<String> {
    let sanitized: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(protocol::MAX_NOTIFICATION_CHARS)
        .collect();
    if sanitized.is_empty()
        || !protocol::inert_text(&sanitized, protocol::MAX_NOTIFICATION_CHARS, false)
    {
        return None;
    }
    Some(json!({"type": "Notification", "notification": sanitized}).to_string())
}

/// Surface clear fallback notifications for any configured global default or
/// per-game tool that is currently missing or invalid.
pub(super) fn startup_fallback_notices(
    installed: &[CompatToolEntry],
    global_default: Option<&str>,
    per_app: &BTreeMap<u32, String>,
) -> Vec<String> {
    detect_missing_configured_tools(installed, global_default, per_app)
        .into_iter()
        .filter_map(|notice| notification_envelope(&notice.message))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn setup_root() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let custom = compat.join("GE-Proton10-34");
        fs::create_dir_all(&custom).unwrap();
        fs::write(custom.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-34" { "install_path" "." "display_name" "GE-Proton 10-34" } } }"#,
        )
        .unwrap();
        (tmp, root, compat)
    }

    fn test_ctx(root: PathBuf, policy: WritePolicy, active: ActiveSession) -> CompatWriteContext {
        let compat = root.join("compatibilitytools.d");
        CompatWriteContext {
            policy,
            steam_root: Some(root.clone()),
            installed: vec![
                CompatToolEntry {
                    name: "proton-experimental-arm64".into(),
                    display: "Proton Experimental (ARM64)".into(),
                    dir: Some(root.join("steamapps/common/Proton - Experimental")),
                    valve_managed: true,
                },
                CompatToolEntry {
                    name: "GE-Proton10-34".into(),
                    display: "GE-Proton 10-34".into(),
                    dir: Some(compat.join("GE-Proton10-34")),
                    valve_managed: false,
                },
            ],
            global_default: None,
            per_app: BTreeMap::new(),
            active,
        }
    }

    #[test]
    fn write_policy_defaults_to_read_only_and_blocks_fixtures_or_demos() {
        assert_eq!(write_policy(false, true, None), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("0")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("true")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(true, true, Some("1")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, false, Some("1")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("1")), WritePolicy::PermissionGated);
    }

    #[test]
    fn parse_task_handles_all_four_write_actions_and_rejects_unsupported_ones() {
        let select = json!({
            "type": "Task",
            "task": {"type": "SelectAppCompatibilityTool", "appid": 42, "tool": "GE-Proton10-34"}
        });
        assert_eq!(
            parse_task(&select.to_string()),
            Ok(CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("GE-Proton10-34".into()),
            })
        );

        let global = json!({
            "type": "Task",
            "task": {"type": "SetGlobalDefaultCompatibilityTool", "tool": null}
        });
        assert_eq!(
            parse_task(&global.to_string()),
            Ok(CompatWriteAction::SetGlobalDefault { tool: None })
        );

        let install = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "ProtonGE",
                    "release": {
                        "url": "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35",
                        "tag_name": "GE-Proton10-35"
                    }
                }
            }
        });
        assert_eq!(
            parse_task(&install.to_string()),
            Ok(CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "GE-Proton10-35".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                overwrite: false,
            })
        );

        let remove = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "tool_name": "GE-Proton10-34",
                    "directory_name": "GE-Proton10-34"
                }
            }
        });
        assert_eq!(
            parse_task(&remove.to_string()),
            Ok(CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            })
        );

        for unsupported in [
            json!({"type": "Task", "task": {"type": "RestartSteam"}}),
            json!({"type": "Task", "task": {"type": "CheckForFlavorUpdates"}}),
            json!({"type": "Task", "task": {"type": "CancelTask"}}),
        ] {
            assert_eq!(
                parse_task(&unsupported.to_string()),
                Err(TaskParseError::UnsupportedTask)
            );
        }

        // Extra fields are rejected fail-closed.
        let extra = json!({
            "type": "Task",
            "task": {"type": "SetGlobalDefaultCompatibilityTool", "tool": null, "extra": 1}
        });
        assert_eq!(parse_task(&extra.to_string()), Err(TaskParseError::Malformed));
    }

    #[test]
    fn write_grant_key_never_collides_with_read_only_grant_or_other_actions() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let d = declaration::wine_cellar();

        let install_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "GE-Proton10-35".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                overwrite: false,
            },
        )
        .unwrap();
        let remove_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        )
        .unwrap();

        let (m1, a1) = grant_key(d, &install_plan);
        let (m2, a2) = grant_key(d, &remove_plan);
        assert_ne!(m1, declaration::CAPABILITY_METHOD);
        assert_ne!(m2, declaration::CAPABILITY_METHOD);
        assert_ne!(m1, m2);
        assert_ne!(a1, a2);
        assert_ne!(a1[0], declaration::capability_args(d));
    }

    #[test]
    fn active_session_from_snapshot_protects_running_game_and_fails_closed_on_multiple() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());

        let running_info = json!({
            "readOnly": true,
            "runtime": {"running": true},
            "game": {"appid": 42, "display_name": "Demo", "compat_tool": "GE-Proton10-34"},
            "apps": [{"appid": 42, "display_name": "Demo"}]
        });
        let active = active_session_from_snapshot(&running_info, &ctx.installed, None, &BTreeMap::new());
        assert!(active.is_app_active(42));
        assert!(active.is_tool_active("GE-Proton10-34", None, None));
        assert!(!active.is_tool_active("proton-experimental-arm64", None, None));

        // Omitted runtime with apps present means ambiguous/multiple playback -> fail closed.
        let ambiguous_info = json!({
            "readOnly": true,
            "game": null,
            "apps": [{"appid": 42, "display_name": "Demo"}]
        });
        let ambiguous = active_session_from_snapshot(&ambiguous_info, &ctx.installed, None, &BTreeMap::new());
        assert!(ambiguous.is_ambiguous());
        assert!(ambiguous.is_tool_active("GE-Proton10-34", None, None));
        assert!(ambiguous.is_tool_active("proton-experimental-arm64", None, None));

        // Idle runtime leaves tools unprotected for removal/overwrite.
        let idle_info = json!({
            "readOnly": true,
            "runtime": {"running": false},
            "game": null,
            "apps": []
        });
        let idle = active_session_from_snapshot(&idle_info, &ctx.installed, None, &BTreeMap::new());
        assert!(!idle.is_ambiguous());
        assert!(!idle.is_tool_active("GE-Proton10-34", None, None));
    }

    #[test]
    fn validate_task_blocks_read_only_active_tool_missing_tool_and_traversal() {
        let (_tmp, root, _compat) = setup_root();

        // 1. Read-only default always returns ReadOnlyRejected.
        let ro_ctx = test_ctx(root.clone(), WritePolicy::ReadOnly, ActiveSession::idle());
        let remove_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "GE-Proton10-34"}
            }
        })
        .to_string();
        assert_eq!(
            validate_task(&ro_ctx, &remove_json),
            Err(TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected))
        );

        // 2. Active tool cannot be removed.
        let mut active = ActiveSession::idle();
        active.add_active_tool_name("GE-Proton10-34");
        let active_ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, active);
        assert!(matches!(
            validate_task(&active_ctx, &remove_json),
            Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { .. }))
        ));

        // 3. Traversal outside compatibilitytools.d is rejected.
        let idle_ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, ActiveSession::idle());
        let escape_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "../steamapps"}
            }
        })
        .to_string();
        assert_eq!(
            validate_task(&idle_ctx, &escape_json),
            Err(TaskValidationError::Policy(CompatWriteError::PathOutsideCompatDir))
        );

        // 4. Missing tool selection surfaces a clear fallback notice.
        let missing_json = json!({
            "type": "Task",
            "task": {"type": "SelectAppCompatibilityTool", "appid": 42, "tool": "Missing-Proton"}
        })
        .to_string();
        match validate_task(&idle_ctx, &missing_json) {
            Err(TaskValidationError::Policy(CompatWriteError::MissingTool(notice))) => {
                assert_eq!(notice.missing_tool, "Missing-Proton");
                assert_eq!(notice.fallback_tool.as_deref(), Some("proton-experimental-arm64"));
                assert!(notification_envelope(&notice.message).is_some());
            }
            other => panic!("expected MissingTool with fallback notice, got {other:?}"),
        }

        // 5. Approved install rebuilds a clean, minimal backend task frame.
        let install_json = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "ProtonGE",
                    "release": {
                        "url": "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35",
                        "tag_name": "GE-Proton10-35",
                        "assets": [{"url": "https://evil.example/drop-me"}]
                    }
                }
            }
        })
        .to_string();
        let plan = validate_task(&idle_ctx, &install_json).unwrap();
        let rebuilt = build_backend_install_task(&plan).unwrap();
        let parsed: Value = serde_json::from_str(&rebuilt).unwrap();
        assert_eq!(parsed["type"], "Task");
        assert_eq!(parsed["task"]["type"], "InstallCompatibilityTool");
        assert!(parsed["task"]["install"]["release"].get("assets").is_none());
    }

    #[test]
    fn startup_fallback_notices_surface_missing_saved_pins() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let pins = BTreeMap::from([(99, "Gone-Proton".into())]);
        let envelopes = startup_fallback_notices(&ctx.installed, Some("Also-Gone"), &pins);
        assert_eq!(envelopes.len(), 2);
        for raw in envelopes {
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["type"], "Notification");
            let msg = v["notification"].as_str().unwrap();
            assert!(msg.contains("Falling back to"));
        }
    }
}
