use i18n::t;
use model::AppId;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

const MAX_RECEIPTS: usize = 16;

/// Capture receipts stay strictly local unless the user explicitly initiates an
/// upload elsewhere. Capture never auto-uploads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadDisposition {
    LocalOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReceiptOutcome {
    Saved { path: Option<PathBuf> },
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScreenshotReceipt {
    pub(super) app_id: AppId,
    pub(super) account_id: u32,
    pub(super) outcome: ReceiptOutcome,
    pub(super) upload: UploadDisposition,
}

#[derive(Default)]
pub(super) struct ReceiptLog {
    entries: VecDeque<ScreenshotReceipt>,
}

impl ReceiptLog {
    pub(super) fn record_saved(&mut self, app_id: AppId, account_id: u32, path: Option<PathBuf>) {
        self.push(ScreenshotReceipt {
            app_id,
            account_id,
            outcome: ReceiptOutcome::Saved { path },
            upload: UploadDisposition::LocalOnly,
        });
    }

    pub(super) fn record_failed(&mut self, app_id: AppId, account_id: u32, reason: impl Into<String>) {
        self.push(ScreenshotReceipt {
            app_id,
            account_id,
            outcome: ReceiptOutcome::Failed { reason: reason.into() },
            upload: UploadDisposition::LocalOnly,
        });
    }

    fn push(&mut self, receipt: ScreenshotReceipt) {
        if self.entries.len() >= MAX_RECEIPTS {
            self.entries.pop_front();
        }
        self.entries.push_back(receipt);
    }

    pub(super) fn latest_for(&self, app_id: AppId, account_id: u32) -> Option<&ScreenshotReceipt> {
        self.entries
            .iter()
            .rev()
            .find(|r| r.app_id == app_id && r.account_id == account_id)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TargetError {
    SessionUnavailable,
    RootUnavailable,
    UnsafePath,
    WriteFailed(String),
}

impl TargetError {
    pub(super) fn detail(&self) -> String {
        match self {
            Self::SessionUnavailable => t!("Active account and game required.").into(),
            Self::RootUnavailable => t!("Screenshot folder is unavailable.").into(),
            Self::UnsafePath => t!("Screenshot path is not a regular directory.").into(),
            Self::WriteFailed(err) => redact_host_paths(err),
        }
    }
}

/// Remove absolute Unix/Windows host filesystem paths from user-facing receipt
/// text so error messages and saved receipts never leak host directory trees.
pub(super) fn redact_host_paths(raw: &str) -> String {
    let mut out = Vec::new();
    for token in raw.split_whitespace() {
        let stripped = token.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '(' | ')' | '[' | ']' | ',' | ';' | ':'));
        let is_unix_path = stripped.starts_with('/') && stripped.len() > 1 && stripped[1..].contains('/');
        let is_home_path = stripped.starts_with("~/");
        let is_win_path = stripped.len() >= 3
            && stripped.as_bytes()[0].is_ascii_alphabetic()
            && stripped.as_bytes()[1] == b':'
            && matches!(stripped.as_bytes()[2], b'\\' | b'/');
        if is_unix_path || is_home_path || is_win_path {
            if let Some(name) = Path::new(stripped).file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()) {
                out.push(name.to_string());
            } else {
                out.push("[path]".to_string());
            }
        } else {
            out.push(token.to_string());
        }
    }
    out.join(" ")
}

/// Format a screenshot receipt for UI display without exposing host paths.
/// Returns `Some((text, is_error))` when the receipt should be rendered.
pub(super) fn format_receipt_summary(receipt: &ScreenshotReceipt) -> Option<(String, bool)> {
    match &receipt.outcome {
        ReceiptOutcome::Failed { reason } => {
            let redacted = redact_host_paths(reason);
            let detail = super::achievement_notifications::clean_toast_text(&redacted, 120);
            let text = if detail.is_empty() {
                t!("Couldn't save screenshot").to_string()
            } else {
                format!("{}: {detail}", t!("Couldn't save screenshot"))
            };
            Some((text, true))
        }
        ReceiptOutcome::Saved { path } => {
            if receipt.upload != UploadDisposition::LocalOnly {
                return None;
            }
            let name = path
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|n| super::achievement_notifications::clean_toast_text(n, 64))
                .filter(|n| !n.is_empty());
            let text = match name {
                Some(file) => format!("{}: {file}", t!("Screenshot saved")),
                None => t!("Screenshot saved").to_string(),
            };
            Some((text, false))
        }
    }
}

/// Resolve `steam_root`, safely following a symlink on `steam_root` itself
/// (e.g. `~/.steam/steam -> ~/.local/share/Steam`) while verifying the target
/// is an existing directory.
fn resolve_steam_root(steam_root: &Path) -> Result<PathBuf, TargetError> {
    if !steam_root.is_absolute() {
        return Err(TargetError::RootUnavailable);
    }
    let root_meta = std::fs::symlink_metadata(steam_root).map_err(|_| TargetError::RootUnavailable)?;
    if root_meta.file_type().is_symlink() {
        let resolved = std::fs::canonicalize(steam_root).map_err(|_| TargetError::RootUnavailable)?;
        let resolved_meta = std::fs::metadata(&resolved).map_err(|_| TargetError::RootUnavailable)?;
        if !resolved_meta.is_dir() {
            return Err(TargetError::UnsafePath);
        }
        return Ok(resolved);
    }
    if !root_meta.is_dir() {
        return Err(TargetError::UnsafePath);
    }
    Ok(steam_root.to_path_buf())
}

fn validate_and_resolve_local_target(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
) -> Result<(PathBuf, PathBuf), TargetError> {
    if demo || !logged_in || account_id == 0 {
        return Err(TargetError::SessionUnavailable);
    }
    let effective_root = resolve_steam_root(steam_root)?;
    let target = client::ingame::screenshots_dir(&effective_root, account_id, app_id);
    let Ok(rel) = target.strip_prefix(&effective_root) else {
        return Err(TargetError::UnsafePath);
    };
    let mut cursor = effective_root.clone();
    for comp in rel
        .components()
        .chain(std::iter::once(Component::Normal(OsStr::new("thumbnails"))))
    {
        let Component::Normal(part) = comp else {
            return Err(TargetError::UnsafePath);
        };
        cursor.push(part);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(TargetError::UnsafePath);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err(TargetError::RootUnavailable),
        }
    }
    Ok((effective_root, target))
}

/// Validate that the local Steam screenshot root exists (resolving a symlink on
/// `steam_root` itself, such as `~/.steam/steam`), is a directory, and contains
/// no symlink or non-directory component along `userdata/.../screenshots/`.
/// `app_id == 0` is permitted for Big Picture UI screenshots.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn validate_local_target(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
) -> Result<PathBuf, TargetError> {
    validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)
        .map(|(_, target)| target)
}

/// Persist a captured RGB screenshot strictly locally after verifying target
/// storage availability. Never initiates any network or cloud upload.
#[allow(clippy::too_many_arguments)]
pub(super) fn save_local_screenshot(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
    width: u32,
    height: u32,
    rgb: Vec<u8>,
) -> Result<PathBuf, TargetError> {
    let (effective_root, _target) =
        validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_rgb(&effective_root, account_id, app_id, width, height, rgb)
        .map_err(TargetError::WriteFailed)
}

/// Persist a captured PNG screenshot strictly locally after verifying target
/// storage availability. Never initiates any network or cloud upload.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn save_local_screenshot_png(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
    png: &[u8],
) -> Result<PathBuf, TargetError> {
    let (effective_root, _target) =
        validate_and_resolve_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_png(&effective_root, account_id, app_id, png)
        .map_err(TargetError::WriteFailed)
}

/// Sway binding command emitted by `--odin-sway` for global F12 screenshots.
#[cfg(test)]
const SWAY_SCREENSHOT_COMMAND: &str = "nop aurora-screenshot";

/// Strict static allowlist of Aurora actions accepted over Sway IPC
/// (`binding` `nop <token>` and `tick` events with `first == false`).
#[cfg(any(test, target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SwayIpcAction {
    Screenshot,
    Guide,
    QuickAccess,
    ToggleOsk,
    Up,
    Down,
    Left,
    Right,
    Accept,
    Back,
    Lb,
    Rb,
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_action_token(token: &str) -> Option<SwayIpcAction> {
    match token {
        "aurora-screenshot" => Some(SwayIpcAction::Screenshot),
        "aurora-guide" => Some(SwayIpcAction::Guide),
        "aurora-qam" => Some(SwayIpcAction::QuickAccess),
        "aurora-osk" => Some(SwayIpcAction::ToggleOsk),
        "aurora-up" => Some(SwayIpcAction::Up),
        "aurora-down" => Some(SwayIpcAction::Down),
        "aurora-left" => Some(SwayIpcAction::Left),
        "aurora-right" => Some(SwayIpcAction::Right),
        "aurora-accept" => Some(SwayIpcAction::Accept),
        "aurora-back" => Some(SwayIpcAction::Back),
        "aurora-lb" => Some(SwayIpcAction::Lb),
        "aurora-rb" => Some(SwayIpcAction::Rb),
        _ => None,
    }
}

/// Parse a Sway `binding` IPC event (`0x80000005`) matching our `nop aurora-*` allowlist.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_binding_event(event: &serde_json::Value) -> Option<SwayIpcAction> {
    if event["change"].as_str() != Some("run") {
        return None;
    }
    let token = event["binding"]["command"].as_str()?.strip_prefix("nop ")?;
    parse_sway_action_token(token)
}

/// Parse a Sway `tick` IPC event (`0x80000007`), strictly ignoring initial
/// subscription ticks (`first == true`) and any payload outside the allowlist.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn parse_sway_tick_event(event: &serde_json::Value) -> Option<SwayIpcAction> {
    if event["first"].as_bool() != Some(false) {
        return None;
    }
    parse_sway_action_token(event["payload"].as_str()?)
}

/// Match a Sway `binding` IPC event (`0x80000005`) produced by our F12 binding.
#[cfg(test)]
fn is_sway_screenshot_binding(event: &serde_json::Value) -> bool {
    parse_sway_binding_event(event) == Some(SwayIpcAction::Screenshot)
}

#[cfg(any(test, target_os = "linux"))]
fn wayland_tool_unavailable_err(err: impl std::fmt::Display) -> String {
    t!("Wayland screenshot tool unavailable: {err}", err = err)
}

#[cfg(any(test, target_os = "linux"))]
fn wayland_capture_failed_err(err: impl std::fmt::Display) -> String {
    t!("Wayland screenshot capture failed: {err}", err = err)
}

#[cfg(target_os = "linux")]
pub(super) fn capture_wayland_png_with(grim_bin: &OsStr) -> Result<Vec<u8>, String> {
    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    let output = std::process::Command::new(grim_bin)
        .args(["-t", "png", "-"])
        .output()
        .map_err(wayland_tool_unavailable_err)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            wayland_capture_failed_err(output.status)
        } else {
            wayland_capture_failed_err(msg)
        });
    }
    if !output.stdout.starts_with(PNG_MAGIC) {
        return Err(wayland_capture_failed_err("invalid PNG data"));
    }
    Ok(output.stdout)
}

#[cfg(target_os = "linux")]
pub(super) fn capture_wayland_screenshot_png() -> Result<Vec<u8>, String> {
    let bin = std::env::var_os("AURORA_GRIM_BIN")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| std::ffi::OsString::from("grim"));
    capture_wayland_png_with(bin.as_os_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_log_is_strictly_local_scoped_and_bounded() {
        let mut log = ReceiptLog::default();
        for i in 0..(MAX_RECEIPTS + 5) {
            log.record_saved(440, 1001, Some(PathBuf::from(format!("/tmp/shot_{i}.jpg"))));
        }
        assert_eq!(log.entries.len(), MAX_RECEIPTS);
        assert!(log.entries.iter().all(|r| r.upload == UploadDisposition::LocalOnly));
        assert!(log.latest_for(440, 1001).is_some());
        assert!(log.latest_for(730, 1001).is_none());
        assert!(log.latest_for(440, 2002).is_none());

        log.record_failed(730, 1001, "disk unavailable");
        let latest = log.latest_for(730, 1001).unwrap();
        assert_eq!(latest.upload, UploadDisposition::LocalOnly);
        assert_eq!(latest.outcome, ReceiptOutcome::Failed { reason: "disk unavailable".into() });

        log.clear();
        assert!(log.latest_for(440, 1001).is_none());
        assert!(log.latest_for(730, 1001).is_none());
    }

    #[test]
    fn target_validation_fails_cleanly_when_session_or_disk_dir_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Demo, logged-out, or zero account are rejected cleanly; app_id == 0 is allowed for Big Picture.
        assert_eq!(validate_local_target(root, 123, 440, false, false), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 123, 440, true, true), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 0, 440, true, false), Err(TargetError::SessionUnavailable));
        assert_eq!(
            validate_local_target(root, 123, 0, true, false),
            Ok(client::ingame::screenshots_dir(root, 123, 0))
        );

        // Relative or missing/unmounted root fails cleanly without creating directories.
        assert_eq!(validate_local_target(Path::new("relative/root"), 123, 440, true, false), Err(TargetError::RootUnavailable));
        let missing = root.join("unmounted-sd-card");
        assert_eq!(validate_local_target(&missing, 123, 440, true, false), Err(TargetError::RootUnavailable));
        assert!(!missing.exists());

        // A regular file occupying the root or an intermediate directory fails cleanly.
        let file_root = root.join("not-a-dir");
        std::fs::write(&file_root, b"x").unwrap();
        assert_eq!(validate_local_target(&file_root, 123, 440, true, false), Err(TargetError::UnsafePath));

        let blocked = root.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join("userdata"), b"file").unwrap();
        assert_eq!(validate_local_target(&blocked, 123, 440, true, false), Err(TargetError::UnsafePath));
    }

    #[test]
    fn save_local_screenshot_writes_locally_and_records_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = save_local_screenshot(root, 42, 570, true, false, 4, 4, vec![128; 4 * 4 * 3]).unwrap();
        assert!(path.is_file());
        assert!(path.starts_with(root));

        let mut log = ReceiptLog::default();
        log.record_saved(570, 42, Some(path.clone()));
        let receipt = log.latest_for(570, 42).unwrap();
        assert_eq!(receipt.upload, UploadDisposition::LocalOnly);
        assert_eq!(receipt.outcome, ReceiptOutcome::Saved { path: Some(path) });

        // Missing root fails cleanly without creating any directory.
        let missing = root.join("missing-drive");
        let err = save_local_screenshot(&missing, 42, 570, true, false, 4, 4, vec![0; 48]).unwrap_err();
        assert_eq!(err, TargetError::RootUnavailable);
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn target_validation_refuses_symlink_in_screenshot_path() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("userdata")).unwrap();
        assert_eq!(validate_local_target(&root, 42, 570, true, false), Err(TargetError::UnsafePath));
    }

    #[cfg(unix)]
    #[test]
    fn target_validation_resolves_symlinked_steam_root_while_rejecting_inner_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let real_root = dir.path().join("local-share-steam");
        let steam_link = dir.path().join("steam-symlink");
        std::fs::create_dir_all(&real_root).unwrap();
        symlink(&real_root, &steam_link).unwrap();

        let expected = client::ingame::screenshots_dir(&std::fs::canonicalize(&real_root).unwrap(), 42, 0);
        assert_eq!(validate_local_target(&steam_link, 42, 0, true, false), Ok(expected));

        // Broken symlink on steam_root fails cleanly with RootUnavailable.
        let broken_link = dir.path().join("broken-steam");
        symlink(dir.path().join("does-not-exist"), &broken_link).unwrap();
        assert_eq!(validate_local_target(&broken_link, 42, 570, true, false), Err(TargetError::RootUnavailable));

        // Symlink to a regular file fails cleanly with UnsafePath.
        let file_target = dir.path().join("regular-file");
        std::fs::write(&file_target, b"x").unwrap();
        let file_link = dir.path().join("file-steam");
        symlink(&file_target, &file_link).unwrap();
        assert_eq!(validate_local_target(&file_link, 42, 570, true, false), Err(TargetError::UnsafePath));

        // Inner symlink under resolved steam_root is still rejected.
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, real_root.join("userdata")).unwrap();
        assert_eq!(validate_local_target(&steam_link, 42, 570, true, false), Err(TargetError::UnsafePath));
    }

    #[test]
    fn save_local_screenshot_png_writes_png_registers_in_gallery_and_records_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let img = image::RgbImage::from_pixel(16, 12, image::Rgb([40, 120, 220]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let path = save_local_screenshot_png(root, 42, 70300, true, false, &png).unwrap();
        assert!(path.is_file());
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));
        assert!(path.starts_with(client::ingame::screenshots_dir(root, 42, 70300)));

        // Gallery immediately discovers the saved PNG and its thumbnail.
        let list = client::ingame::list_screenshots(root, 42, 70300);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, path);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        // Receipt log records local-only saved receipt for this app + account.
        let mut log = ReceiptLog::default();
        log.record_saved(70300, 42, Some(path.clone()));
        let receipt = log.latest_for(70300, 42).unwrap();
        assert_eq!(receipt.upload, UploadDisposition::LocalOnly);
        assert_eq!(receipt.outcome, ReceiptOutcome::Saved { path: Some(path) });

        // Corrupt PNG bytes fail cleanly without creating a gallery entry for another app.
        let err = save_local_screenshot_png(root, 42, 440, true, false, b"not-a-png").unwrap_err();
        assert!(matches!(err, TargetError::WriteFailed(_)));
        assert!(client::ingame::list_screenshots(root, 42, 440).is_empty());
    }

    #[test]
    fn sway_screenshot_binding_matcher_only_accepts_f12_run_event() {
        let valid = serde_json::json!({
            "change": "run",
            "binding": {
                "command": SWAY_SCREENSHOT_COMMAND,
                "symbol": "F12"
            }
        });
        assert!(is_sway_screenshot_binding(&valid));

        let wrong_change = serde_json::json!({
            "change": "other",
            "binding": { "command": SWAY_SCREENSHOT_COMMAND }
        });
        assert!(!is_sway_screenshot_binding(&wrong_change));

        let wrong_cmd = serde_json::json!({
            "change": "run",
            "binding": { "command": "fullscreen toggle" }
        });
        assert!(!is_sway_screenshot_binding(&wrong_cmd));
    }

    #[test]
    fn wayland_screenshot_errors_use_localized_templates() {
        let unavail = wayland_tool_unavailable_err("not found");
        assert!(unavail.contains("not found"));
        let failed = wayland_capture_failed_err("exit status: 1");
        assert!(failed.contains("exit status: 1"));
    }

    #[test]
    fn sway_ipc_parser_enforces_allowlist_and_ignores_first_tick() {
        let cases = [
            ("aurora-screenshot", SwayIpcAction::Screenshot),
            ("aurora-guide", SwayIpcAction::Guide),
            ("aurora-qam", SwayIpcAction::QuickAccess),
            ("aurora-osk", SwayIpcAction::ToggleOsk),
            ("aurora-up", SwayIpcAction::Up),
            ("aurora-down", SwayIpcAction::Down),
            ("aurora-left", SwayIpcAction::Left),
            ("aurora-right", SwayIpcAction::Right),
            ("aurora-accept", SwayIpcAction::Accept),
            ("aurora-back", SwayIpcAction::Back),
            ("aurora-lb", SwayIpcAction::Lb),
            ("aurora-rb", SwayIpcAction::Rb),
        ];
        for (token, expected) in cases {
            let tick = serde_json::json!({ "first": false, "payload": token });
            assert_eq!(parse_sway_tick_event(&tick), Some(expected));

            let first_tick = serde_json::json!({ "first": true, "payload": token });
            assert_eq!(parse_sway_tick_event(&first_tick), None);

            let binding = serde_json::json!({
                "change": "run",
                "binding": { "command": format!("nop {token}") }
            });
            assert_eq!(parse_sway_binding_event(&binding), Some(expected));
        }

        assert_eq!(parse_sway_tick_event(&serde_json::json!({ "payload": "aurora-guide" })), None);
        assert_eq!(parse_sway_tick_event(&serde_json::json!({ "first": false, "payload": "exec rm -rf /" })), None);
        assert_eq!(
            parse_sway_binding_event(&serde_json::json!({
                "change": "run",
                "binding": { "command": "aurora-guide" }
            })),
            None
        );
    }

    #[test]
    fn receipt_formatting_redacts_host_paths_and_uses_basenames_only() {
        let mut log = ReceiptLog::default();
        log.record_saved(
            440,
            1001,
            Some(PathBuf::from("/home/deck/.local/share/Steam/userdata/1001/760/remote/440/screenshots/shot_01.png")),
        );
        let saved = log.latest_for(440, 1001).unwrap();
        let (saved_text, is_err) = format_receipt_summary(saved).unwrap();
        assert!(!is_err);
        assert!(saved_text.contains("shot_01.png"));
        assert!(!saved_text.contains("/home/deck"));
        assert!(!saved_text.contains("userdata"));

        log.record_failed(
            440,
            1001,
            "permission denied writing /run/media/mmcblk0p1/Steam/shot_02.png",
        );
        let failed = log.latest_for(440, 1001).unwrap();
        let (failed_text, is_err) = format_receipt_summary(failed).unwrap();
        assert!(is_err);
        assert!(failed_text.contains("permission denied"));
        assert!(failed_text.contains("shot_02.png"));
        assert!(!failed_text.contains("/run/media/mmcblk0p1"));

        let win_redacted = redact_host_paths("failed at C:\\Users\\alice\\Shots\\img.png");
        assert!(!win_redacted.contains("C:\\Users\\alice"));
    }
}
