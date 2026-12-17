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
            Self::WriteFailed(err) => err.clone(),
        }
    }
}

/// Validate that the local Steam screenshot root exists, is a regular
/// directory, and contains no symlink or non-directory component along the
/// target screenshot path.
pub(super) fn validate_local_target(
    steam_root: &Path,
    account_id: u32,
    app_id: AppId,
    logged_in: bool,
    demo: bool,
) -> Result<PathBuf, TargetError> {
    if demo || !logged_in || account_id == 0 || app_id == 0 {
        return Err(TargetError::SessionUnavailable);
    }
    if !steam_root.is_absolute() {
        return Err(TargetError::RootUnavailable);
    }
    let root_meta = std::fs::symlink_metadata(steam_root).map_err(|_| TargetError::RootUnavailable)?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(TargetError::UnsafePath);
    }
    let target = client::ingame::screenshots_dir(steam_root, account_id, app_id);
    let Ok(rel) = target.strip_prefix(steam_root) else {
        return Err(TargetError::UnsafePath);
    };
    let mut cursor = steam_root.to_path_buf();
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
    Ok(target)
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
    let _target = validate_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_rgb(steam_root, account_id, app_id, width, height, rgb)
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
    let _target = validate_local_target(steam_root, account_id, app_id, logged_in, demo)?;
    client::ingame::save_screenshot_png(steam_root, account_id, app_id, png)
        .map_err(TargetError::WriteFailed)
}

/// Sway binding command emitted by `--odin-sway` for global F12 screenshots.
#[cfg(any(test, target_os = "linux"))]
pub(super) const SWAY_SCREENSHOT_COMMAND: &str = "nop aurora-screenshot";

/// Match a Sway `binding` IPC event (`0x80000005`) produced by our F12 binding.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn is_sway_screenshot_binding(event: &serde_json::Value) -> bool {
    event["change"].as_str() == Some("run")
        && event["binding"]["command"].as_str() == Some(SWAY_SCREENSHOT_COMMAND)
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

        // Demo, logged-out, zero account, or zero app_id are rejected cleanly.
        assert_eq!(validate_local_target(root, 123, 440, false, false), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 123, 440, true, true), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 0, 440, true, false), Err(TargetError::SessionUnavailable));
        assert_eq!(validate_local_target(root, 123, 0, true, false), Err(TargetError::SessionUnavailable));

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
}
