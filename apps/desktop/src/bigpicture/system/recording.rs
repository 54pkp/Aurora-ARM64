//! Steam Game Recording backend (SGM-08).
//!
//! Provides local-only manual and background ring-buffer game clip recording on
//! Linux Wayland/Sway (`wf-recorder` / PipeWire GStreamer fallback) and local
//! `ffmpeg` clip trimming. All configuration lives under
//! `$XDG_CONFIG_HOME/aurora/recording.json` and all media clips live strictly
//! under `$XDG_DATA_HOME/aurora/recordings/`. Never reads or mutates any Steam
//! directory or VDF file.

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(any(target_os = "linux", test))]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum allowed ring-buffer duration in minutes.
pub(crate) const MIN_BUFFER_MINUTES: u16 = 5;
/// Maximum allowed ring-buffer duration in minutes.
pub(crate) const MAX_BUFFER_MINUTES: u16 = 120;
/// Default ring-buffer duration in minutes.
pub(crate) const DEFAULT_BUFFER_MINUTES: u16 = 30;

/// Minimum allowed local recording storage quota in GiB.
pub(crate) const MIN_STORAGE_GB: u16 = 1;
/// Maximum allowed local recording storage quota in GiB.
pub(crate) const MAX_STORAGE_GB: u16 = 64;
/// Default local recording storage quota in GiB.
pub(crate) const DEFAULT_STORAGE_GB: u16 = 8;

/// Default quick-save recent clip duration in seconds.
pub(crate) const DEFAULT_CLIP_DURATION_SECS: u32 = 30;

const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;
const RING_SEGMENT_SECS: u32 = 15;
const RECORDING_CONFIG_FILENAME: &str = "recording.json";
const RECORDINGS_DIR_NAME: &str = "recordings";
const RING_SUBDIR_NAME: &str = ".ring";

/// Recording capture mode persisted in `$XDG_CONFIG_HOME/aurora/recording.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecordingMode {
    #[default]
    Off,
    Manual,
    Background,
}

/// Video encoding quality preset for local recordings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RecordingQuality {
    Low,
    #[default]
    Medium,
    High,
}

impl RecordingQuality {
    /// Target CRF value for H.264 software/VAAPI fallback encoding.
    pub(crate) const fn crf(self) -> &'static str {
        match self {
            Self::Low => "28",
            Self::Medium => "23",
            Self::High => "18",
        }
    }

    /// Approximate bitrate in kbps used for encoder hints and duration estimates.
    pub(crate) const fn bitrate_kbps(self) -> u32 {
        match self {
            Self::Low => 4_000,
            Self::Medium => 8_000,
            Self::High => 16_000,
        }
    }
}

/// Persisted Game Recording configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RecordingConfig {
    pub mode: RecordingMode,
    /// Rolling background buffer length in minutes, clamped to `5..=120`.
    pub buffer_minutes: u16,
    pub quality: RecordingQuality,
    /// Maximum local clip storage in GiB, clamped to `1..=64`.
    pub max_storage_gb: u16,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            mode: RecordingMode::Off,
            buffer_minutes: DEFAULT_BUFFER_MINUTES,
            quality: RecordingQuality::Medium,
            max_storage_gb: DEFAULT_STORAGE_GB,
        }
    }
}

impl RecordingConfig {
    /// Return a copy of this configuration with all numeric bounds clamped.
    pub(crate) const fn clamped(self) -> Self {
        Self {
            mode: self.mode,
            buffer_minutes: clamp_u16(self.buffer_minutes, MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES),
            quality: self.quality,
            max_storage_gb: clamp_u16(self.max_storage_gb, MIN_STORAGE_GB, MAX_STORAGE_GB),
        }
    }

    /// Maximum allowed recording storage quota in bytes.
    pub(crate) const fn max_storage_bytes(&self) -> u64 {
        let gb = clamp_u16(self.max_storage_gb, MIN_STORAGE_GB, MAX_STORAGE_GB) as u64;
        gb.saturating_mul(BYTES_PER_GIB)
    }

    /// Maximum number of rolling ring-buffer segments for `buffer_minutes`.
    pub(crate) const fn max_ring_segments(&self) -> usize {
        let mins = clamp_u16(self.buffer_minutes, MIN_BUFFER_MINUTES, MAX_BUFFER_MINUTES) as u32;
        let total_secs = mins.saturating_mul(60);
        let segs = total_secs.div_ceil(RING_SEGMENT_SECS);
        if segs == 0 { 1 } else { segs as usize }
    }
}

const fn clamp_u16(val: u16, min: u16, max: u16) -> u16 {
    if val < min {
        min
    } else if val > max {
        max
    } else {
        val
    }
}

/// Live recording lifecycle state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecordingState {
    Idle,
    Recording {
        started_unix_secs: u64,
        app_id: Option<u32>,
    },
    Saving,
    Unavailable {
        reason: &'static str,
    },
}

/// Inclusive-start / exclusive-end trim window in seconds for local clip export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClipTrimRange {
    pub start_secs: u32,
    pub end_secs: u32,
}

impl ClipTrimRange {
    /// Returns `true` when the trim range has a strictly positive duration.
    pub(crate) const fn is_valid(self) -> bool {
        self.end_secs > self.start_secs
    }

    /// Trimmed clip duration in seconds (`0` if invalid).
    pub(crate) const fn duration_secs(self) -> u32 {
        self.end_secs.saturating_sub(self.start_secs)
    }
}

/// Detected capture backend binary on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecorderBackend {
    #[cfg(any(target_os = "linux", test))]
    WfRecorder(PathBuf),
    #[cfg(any(target_os = "linux", test))]
    WlScreenrec(PathBuf),
    #[cfg(any(target_os = "linux", test))]
    PipeWireGStreamer(PathBuf),
}

/// Specific reason why local screen recording is unavailable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BackendUnavailableReason {
    #[default]
    Generic,
    #[cfg(any(target_os = "linux", test))]
    MissingPipeWirePlugin,
    #[cfg(any(target_os = "linux", test))]
    UnsupportedCompositor,
}

/// Cached off-thread probe result for encoder binaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BackendCaps {
    recorder: Option<RecorderBackend>,
    ffmpeg: Option<PathBuf>,
    unavailable_reason: BackendUnavailableReason,
}

impl BackendCaps {
    fn unavailable_reason_text(&self) -> &'static str {
        match self.unavailable_reason {
            BackendUnavailableReason::Generic => unavailable_reason(),
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::MissingPipeWirePlugin => {
                if i18n::language() == i18n::Lang::SimplifiedChinese {
                    "录制不可用：系统缺少 GStreamer pipewiresrc 插件"
                } else {
                    "Recording unavailable: GStreamer pipewiresrc plugin not installed"
                }
            }
            #[cfg(any(target_os = "linux", test))]
            BackendUnavailableReason::UnsupportedCompositor => {
                if i18n::language() == i18n::Lang::SimplifiedChinese {
                    "录制不可用：当前桌面不支持 Wayland 录屏且缺少 pipewiresrc 插件"
                } else {
                    "Recording unavailable: compositor lacks Wayland screencopy & pipewiresrc"
                }
            }
        }
    }
}

#[derive(Default)]
struct ProbeCell {
    done: bool,
    caps: BackendCaps,
}

static BACKEND_PROBE: OnceLock<Arc<Mutex<ProbeCell>>> = OnceLock::new();
static GLOBAL_MANAGER: OnceLock<Mutex<RecordingManager>> = OnceLock::new();
static CLIP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default)]
struct AsyncSaveStatus {
    ring_pruned: usize,
    ring_issue: Option<&'static str>,
    in_flight: usize,
    last_completed_clip: Option<PathBuf>,
    last_error: Option<&'static str>,
    pending_delivery: Option<Result<PathBuf, &'static str>>,
}

#[cfg(target_os = "linux")]
struct RingCapture {
    limits: Arc<Mutex<(usize,u64)>>,
    stop_flag: Arc<AtomicBool>,
    quality: RecordingQuality,
    children: Vec<std::process::Child>,
}

#[cfg(target_os = "linux")]
impl RingCapture {
    fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        for child in &mut self.children {
            stop_child_gracefully(child);
        }
        self.children.clear();
    }
}

#[cfg(target_os = "linux")]
impl Drop for RingCapture {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        for child in &mut self.children {
            stop_child_gracefully(child);
        }
        self.children.clear();
    }
}

fn unavailable_reason() -> &'static str {
    i18n::t!("Recording backend unavailable on this device")
}

#[cfg(target_os = "linux")]
fn capture_exited_reason() -> &'static str {
    if i18n::language() == i18n::Lang::SimplifiedChinese {
        "录制进程异常退出，当前设备无法采集画面"
    } else {
        "Recording process exited unexpectedly"
    }
}

/// Return the current UNIX timestamp in seconds.
pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Resolve `$XDG_CONFIG_HOME/aurora/recording.json` without touching Steam directories.
pub(crate) fn default_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base.join("aurora").join(RECORDING_CONFIG_FILENAME));
        }
    }
    directories::BaseDirs::new()
        .map(|d| d.config_dir().join("aurora").join(RECORDING_CONFIG_FILENAME))
}

/// Resolve `$XDG_DATA_HOME/aurora/recordings` without touching Steam directories.
pub(crate) fn default_recordings_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        let base = PathBuf::from(xdg);
        if base.is_absolute() {
            return Some(base.join("aurora").join(RECORDINGS_DIR_NAME));
        }
    }
    directories::BaseDirs::new()
        .map(|d| d.data_dir().join("aurora").join(RECORDINGS_DIR_NAME))
}

/// Start asynchronous off-thread detection of Linux capture/trimming binaries.
/// Safe to call repeatedly; only spawns one lightweight probe thread per process.
pub(crate) fn warm_backend_probe() {
    let _ = BACKEND_PROBE.get_or_init(|| {
        let cell = Arc::new(Mutex::new(ProbeCell::default()));
        let bg = Arc::clone(&cell);
        let spawn = std::thread::Builder::new()
            .name("aurora-rec-probe".into())
            .spawn(move || {
                let caps = detect_backends_sync();
                let mut guard = bg.lock().unwrap_or_else(|e| e.into_inner());
                guard.caps = caps;
                guard.done = true;
            });
        if spawn.is_err() {
            let caps = detect_backends_sync();
            let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
            guard.caps = caps;
            guard.done = true;
        }
        cell
    });
}

/// Capability metadata for passive shortcut help. Do not start the backend
/// probe, construct the global recording manager, or scan clips from paint.
pub(crate) fn cached_clip_export_supported() -> bool {
    BACKEND_PROBE.get().and_then(|cell| cell.try_lock().ok())
        .is_some_and(|probe| probe.done && probe.caps.ffmpeg.is_some())
}

fn cached_backend_caps() -> Option<BackendCaps> {
    let cell = BACKEND_PROBE.get()?;
    let guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    guard.done.then(|| guard.caps.clone())
}

fn resolve_backend_caps() -> BackendCaps {
    if let Some(caps) = cached_backend_caps() {
        return caps;
    }
    let caps = detect_backends_sync();
    if let Some(cell) = BACKEND_PROBE.get() {
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
        guard.caps = caps.clone();
        guard.done = true;
    }
    caps
}

fn detect_backends_sync() -> BackendCaps {
    #[cfg(target_os = "linux")]
    {
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let is_wlroots = std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty())
            || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty());
        let is_non_wlroots_wayland = wayland_display
            && !is_wlroots
            && std::env::var("XDG_CURRENT_DESKTOP")
                .ok()
                .is_some_and(|v| is_non_wlroots_desktop(&v));
        detect_backends_with(
            find_executable_in_path,
            gst_inspect_has_element,
            wayland_display,
            is_wlroots,
            is_non_wlroots_wayland,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        BackendCaps::default()
    }
}

#[cfg(any(target_os = "linux", test))]
fn is_non_wlroots_desktop(xdg_current_desktop: &str) -> bool {
    xdg_current_desktop.split(':').any(|part| {
        let token = part.trim();
        token.eq_ignore_ascii_case("KDE")
            || token.eq_ignore_ascii_case("PLASMA")
            || token.eq_ignore_ascii_case("GNOME")
    })
}

#[cfg(any(target_os = "linux", test))]
fn detect_backends_with<F, G>(
    mut find_bin: F,
    mut has_gst_element: G,
    wayland_display: bool,
    is_wlroots: bool,
    is_non_wlroots_wayland: bool,
) -> BackendCaps
where
    F: FnMut(&str) -> Option<PathBuf>,
    G: FnMut(&Path, &str) -> bool,
{
    let ffmpeg = find_bin("ffmpeg");
    let allow_wlroots = wayland_display && (is_wlroots || !is_non_wlroots_wayland);
    let wf_recorder = find_bin("wf-recorder");
    let wl_screenrec = find_bin("wl-screenrec");

    if allow_wlroots {
        if let Some(wf) = wf_recorder {
            return BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(wf)),
                ffmpeg,
                unavailable_reason: BackendUnavailableReason::Generic,
            };
        }
        if let Some(wls) = wl_screenrec {
            return BackendCaps {
                recorder: Some(RecorderBackend::WlScreenrec(wls)),
                ffmpeg,
                unavailable_reason: BackendUnavailableReason::Generic,
            };
        }
    }

    let skipped_wlroots_bin =
        !allow_wlroots && is_non_wlroots_wayland && (wf_recorder.is_some() || wl_screenrec.is_some());

    let mut missing_pipewire = false;
    if let (Some(gst_launch), Some(gst_inspect)) = (
        find_bin("gst-launch-1.0"),
        find_bin("gst-inspect-1.0"),
    ) {
        // Probe pipewiresrc first so systems missing the PipeWire GStreamer plugin
        // short-circuit immediately without spawning redundant inspect processes.
        if !has_gst_element(&gst_inspect, "pipewiresrc") {
            missing_pipewire = true;
        } else {
            let mux = if ffmpeg.is_some() {
                "matroskamux"
            } else {
                "mp4mux"
            };
            let all_present = has_gst_element(&gst_inspect, "videoconvert")
                && has_gst_element(&gst_inspect, "x264enc")
                && has_gst_element(&gst_inspect, "filesink")
                && has_gst_element(&gst_inspect, mux);
            if all_present {
                return BackendCaps {
                    recorder: Some(RecorderBackend::PipeWireGStreamer(gst_launch)),
                    ffmpeg,
                    unavailable_reason: BackendUnavailableReason::Generic,
                };
            }
        }
    }

    let unavailable_reason = if skipped_wlroots_bin {
        BackendUnavailableReason::UnsupportedCompositor
    } else if missing_pipewire {
        BackendUnavailableReason::MissingPipeWirePlugin
    } else {
        BackendUnavailableReason::Generic
    };

    BackendCaps {
        recorder: None,
        ffmpeg,
        unavailable_reason,
    }
}

#[cfg(target_os = "linux")]
fn gst_inspect_has_element(gst_inspect: &Path, element: &str) -> bool {
    std::process::Command::new(gst_inspect)
        .arg(element)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "linux")]
fn find_executable_in_path(binary: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let mut candidates = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }
    for fallback in ["/usr/bin", "/usr/local/bin"] {
        let p = PathBuf::from(fallback);
        if !candidates.iter().any(|existing| existing == &p) {
            candidates.push(p);
        }
    }
    for dir in candidates {
        let full = dir.join(binary);
        if let Ok(meta) = fs::metadata(&full)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
        {
            return Some(full);
        }
    }
    None
}

fn is_supported_clip_extension(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    let ext = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    ["mp4", "webm", "mkv"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn is_ring_segment_extension(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    let ext = path.extension().and_then(OsStr::to_str).unwrap_or_default();
    ["ts", "mkv", "mp4", "webm"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
}

/// Reject any `..` component or symlink along `path` (or its existing ancestors)
/// and verify that `path` is a regular supported clip file.
pub(crate) fn validate_clip_source_no_symlinks(path: &Path) -> Result<PathBuf, &'static str> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err("Clip path must be absolute");
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("Clip path must not traverse parent directories");
        }
    }
    if !is_supported_clip_extension(path) {
        return Err("Unsupported clip file extension");
    }

    // Walk every ancestor component to reject symlink directories/files.
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp.as_os_str());
        if matches!(comp, Component::RootDir | Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cur).map_err(|_| "Clip file not found")?;
        if meta.file_type().is_symlink() {
            return Err("Symlink traversal rejected");
        }
    }

    let meta = fs::symlink_metadata(path).map_err(|_| "Clip file not found")?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return Err("Clip source must be a non-empty regular file");
    }
    Ok(path.to_path_buf())
}

/// Ensure `dir` exists as a real directory (not a symlink).
fn ensure_safe_directory(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "recordings path is not a regular directory",
            ));
        }
        return Ok(());
    }
    fs::create_dir_all(dir)
}

/// Load a [`RecordingConfig`] from `path`, clamping values and falling back to
/// defaults if missing or corrupt.
pub(crate) fn load_config_from(path: &Path) -> RecordingConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return RecordingConfig::default();
    };
    serde_json::from_str::<RecordingConfig>(&raw)
        .map(RecordingConfig::clamped)
        .unwrap_or_default()
}

/// Atomically persist `cfg` (clamped) to `path`.
pub(crate) fn save_config_to(path: &Path, cfg: &RecordingConfig) -> io::Result<()> {
    let clamped = cfg.clone().clamped();
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing parent directory for recording config",
        ));
    };
    ensure_safe_directory(parent)?;
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write recording config through symlink",
        ));
    }

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(RECORDING_CONFIG_FILENAME),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let payload = serde_json::to_vec_pretty(&clamped)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        fs::write(&tmp_path, &payload)?;
    }

    fs::rename(&tmp_path, path)
}

/// Prune oldest regular clip files in `dir` until total clip size is `<= max_bytes`.
/// Ignores symlinks and subdirectories. Returns the number of deleted files.
pub(crate) fn prune_storage_quota(dir: &Path, max_bytes: u64) -> io::Result<usize> {
    if !dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recordings root is not a real directory",
        ));
    }

    let mut entries: Vec<(SystemTime, std::ffi::OsString, PathBuf, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_supported_clip_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        entries.push((modified, entry.file_name(), path, len));
    }

    if total_bytes <= max_bytes {
        return Ok(0);
    }

    // Oldest first; tie-break by filename for deterministic pruning.
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut pruned = 0usize;
    for (_, _, path, len) in entries {
        if total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => { total_bytes = total_bytes.saturating_sub(len); pruned += 1; }
            Err(e) if e.kind() == io::ErrorKind::NotFound => total_bytes = total_bytes.saturating_sub(len),
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Prune oldest rolling ring-buffer segments so at most `max_segments` remain.
pub(crate) fn prune_ring_segments(ring_dir: &Path, max_segments: usize) -> io::Result<usize> {
    if !ring_dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(ring_dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ring buffer root is not a real directory",
        ));
    }
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in fs::read_dir(ring_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        segments.push((modified, entry.file_name(), path));
    }
    if segments.len() <= max_segments {
        return Ok(0);
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = segments.len() - max_segments;
    let mut pruned = 0usize;
    for (_, _, path) in segments.into_iter().take(to_remove) {
        match fs::remove_file(&path) {
            Ok(()) => pruned += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Prune oldest rolling ring-buffer segments until total segment bytes in
/// `ring_dir` are `<= max_bytes`. Ignores symlinks and hidden temp files.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn prune_ring_storage_quota(ring_dir: &Path, max_bytes: u64) -> io::Result<usize> {
    if !ring_dir.exists() {
        return Ok(0);
    }
    let dir_meta = fs::symlink_metadata(ring_dir)?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ring buffer root is not a real directory",
        ));
    }
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in fs::read_dir(ring_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        segments.push((modified, entry.file_name(), path, len));
    }
    if total_bytes <= max_bytes {
        return Ok(0);
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut pruned = 0usize;
    for (_, _, path, len) in segments {
        if total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => { total_bytes = total_bytes.saturating_sub(len); pruned += 1; }
            Err(e) if e.kind() == io::ErrorKind::NotFound => total_bytes = total_bytes.saturating_sub(len),
            Err(e) => return Err(e),
        }
    }
    Ok(pruned)
}

/// Select the newest rolling ring-buffer segments in chronological order
/// (oldest -> newest) sufficient to cover `duration_secs`.
fn select_recent_ring_segments(ring_dir: &Path, duration_secs: u32) -> Vec<PathBuf> {
    let Ok(dir_meta) = fs::symlink_metadata(ring_dir) else {
        return Vec::new();
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(ring_dir) else {
        return Vec::new();
    };
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_ring_segment_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        segments.push((modified, entry.file_name(), path));
    }
    if segments.is_empty() {
        return Vec::new();
    }
    segments.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let needed = (duration_secs.div_ceil(RING_SEGMENT_SECS) as usize)
        .saturating_add(1)
        .max(1);
    let skip = segments.len().saturating_sub(needed);
    segments.into_iter().skip(skip).map(|(_, _, p)| p).collect()
}

/// Estimate clip duration in seconds from file size and nominal bitrate when
/// probing container headers is not desired on the UI thread.
pub(crate) fn estimate_clip_duration_secs(size_bytes: u64, quality: RecordingQuality) -> u32 {
    if size_bytes == 0 {
        return 0;
    }
    let bytes_per_sec = (quality.bitrate_kbps() as u64 * 1000 / 8).max(1);
    let secs = size_bytes.div_ceil(bytes_per_sec);
    secs.clamp(1, 24 * 3600) as u32
}

/// Format a clip duration (`MM:SS` or `HH:MM:SS`) for compact Media gallery labels.
pub(crate) fn format_duration_secs(secs: u32) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

/// Format a byte count for compact Media gallery metadata labels.
pub(crate) fn format_size_bytes(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const KIB: u64 = 1024;
    if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{} KB", bytes.div_ceil(KIB))
    } else {
        format!("{bytes} B")
    }
}

/// Build the sibling output path for a locally trimmed clip without overwriting
/// the source file.
fn trimmed_output_path(source: &Path, range: ClipTrimRange) -> Result<PathBuf, &'static str> {
    let parent = source.parent().ok_or("Missing source parent directory")?;
    let stem = source
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|s| !s.is_empty() && !s.starts_with('.'))
        .ok_or("Invalid clip filename")?;
    let ext = source
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or("mp4");
    let candidate = parent.join(format!("{stem}_trim_{}_{}.{ext}", range.start_secs, range.end_secs));
    if !candidate.exists() {
        return Ok(candidate);
    }
    let ts = now_unix_secs();
    Ok(parent.join(format!(
        "{stem}_trim_{}_{}_{ts}.{ext}",
        range.start_secs, range.end_secs
    )))
}

/// Return the cached `ffmpeg` binary path on Linux (non-blocking if warm).
#[cfg(target_os = "linux")]
pub(crate) fn ffmpeg_binary() -> Option<PathBuf> {
    resolve_backend_caps().ffmpeg
}

/// Steam Game Recording manager owning config persistence, capture lifecycle,
/// segmented background ring-buffer capture, non-blocking save workers, local
/// disk quota enforcement, and local clip trimming.
pub(crate) struct RecordingManager {
    config: RecordingConfig,
    config_path: Option<PathBuf>,
    recordings_dir: Option<PathBuf>,
    state: RecordingState,
    active_output: Option<PathBuf>,
    active_staging: Option<PathBuf>,
    backend_override: Option<BackendCaps>,
    async_save: Arc<Mutex<AsyncSaveStatus>>,
    is_global_singleton: bool,
    #[cfg(target_os = "linux")]
    ring: Option<RingCapture>,
    #[cfg(target_os = "linux")]
    child: Mutex<Option<std::process::Child>>,
}

impl RecordingManager {
    /// Access the process-wide shared [`RecordingManager`] (poison-safe).
    pub(crate) fn global() -> &'static Mutex<RecordingManager> {
        GLOBAL_MANAGER.get_or_init(|| Mutex::new(Self::load_or_default()))
    }

    /// Load persisted config from `$XDG_CONFIG_HOME/aurora/recording.json` (or
    /// defaults) and warm off-thread backend detection without stalling UI frames.
    fn load_or_default() -> Self {
        warm_backend_probe();
        let config_path = default_config_path();
        let recordings_dir = default_recordings_dir();
        let config = config_path
            .as_deref()
            .map(load_config_from)
            .unwrap_or_default();
        let state = match cached_backend_caps() {
            Some(caps) if caps.recorder.is_none() => RecordingState::Unavailable {
                reason: caps.unavailable_reason_text(),
            },
            _ => RecordingState::Idle,
        };
        let mut mgr = Self {
            config,
            config_path,
            recordings_dir,
            state,
            active_output: None,
            active_staging: None,
            backend_override: None,
            async_save: Arc::new(Mutex::new(AsyncSaveStatus::default())),
            is_global_singleton: true,
            #[cfg(target_os = "linux")]
            ring: None,
            #[cfg(target_os = "linux")]
            child: Mutex::new(None),
        };
        if mgr.config.mode == RecordingMode::Background {
            mgr.sync_background_ring();
        }
        mgr
    }

    #[cfg(test)]
    fn new_for_test(
        config_path: PathBuf,
        recordings_dir: PathBuf,
        backend_override: BackendCaps,
    ) -> Self {
        let config = load_config_from(&config_path);
        let state = if backend_override.recorder.is_none() {
            RecordingState::Unavailable {
                reason: backend_override.unavailable_reason_text(),
            }
        } else {
            RecordingState::Idle
        };
        Self {
            config,
            config_path: Some(config_path),
            recordings_dir: Some(recordings_dir),
            state,
            active_output: None,
            active_staging: None,
            backend_override: Some(backend_override),
            async_save: Arc::new(Mutex::new(AsyncSaveStatus::default())),
            is_global_singleton: false,
            #[cfg(target_os = "linux")]
            ring: None,
            #[cfg(target_os = "linux")]
            child: Mutex::new(None),
        }
    }

    fn effective_caps(&self) -> BackendCaps {
        if let Some(ref caps) = self.backend_override {
            caps.clone()
        } else {
            resolve_backend_caps()
        }
    }

    /// Synchronize `self.state` when a background save worker has finished.
    fn sync_async_state(&mut self) {
        if matches!(self.state, RecordingState::Saving) {
            let done = {
                let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                guard.in_flight == 0
            };
            if done {
                self.state = RecordingState::Idle;
                #[cfg(target_os = "linux")]
                if self.config.mode == RecordingMode::Background && self.ring.is_none() {
                    self.sync_background_ring();
                }
            }
        }
    }

    fn stop_ring_capture(&mut self) {
        #[cfg(target_os = "linux")]
        if let Some(ring) = self.ring.take() {
            ring.stop();
        }
    }

    /// Start, reconfigure, or stop the background segmented ring-buffer capture
    /// according to `self.config.mode` and `self.config.quality`.
    fn sync_background_ring(&mut self) {
        if self.config.mode != RecordingMode::Background || self.is_recording() {
            self.stop_ring_capture();
            return;
        }

        #[cfg(target_os = "linux")]
        {
            let max_segments = self.config.max_ring_segments();
            let max_bytes = self.config.max_storage_bytes();
            if let Some(ref mut existing) = self.ring {
                let same_segment_limit = existing.limits.lock().unwrap_or_else(|e| e.into_inner()).0 == max_segments;
                if same_segment_limit && existing.quality == self.config.quality
                    && existing.children.iter_mut().all(|c| matches!(c.try_wait(), Ok(None))) {
                    *existing.limits.lock().unwrap_or_else(|e| e.into_inner()) = (max_segments, max_bytes);
                    return;
                }
                self.stop_ring_capture();
            }
            let caps = self.effective_caps();
            let reason = caps.unavailable_reason_text();
            let result = (|| {
                let recorder = caps.recorder.as_ref().ok_or(reason)?;
                let dir = self.recordings_dir.as_ref().ok_or("Local recording directory is unavailable")?;
                let ring_dir = dir.join(RING_SUBDIR_NAME);
                ensure_safe_directory(dir).and_then(|_| ensure_safe_directory(&ring_dir))
                    .map_err(|_| "Unable to access the replay buffer directory")?;
                let count = prune_ring_segments(&ring_dir, max_segments)
                    .and_then(|a| prune_ring_storage_quota(&ring_dir, max_bytes).map(|b| a.saturating_add(b)))
                    .map_err(|_| "Unable to clean the replay buffer quota")?;
                let children = spawn_linux_ring_recorder(recorder, caps.ffmpeg.as_deref(), &ring_dir, self.config.quality, max_segments)?;
                let stop_flag = Arc::new(AtomicBool::new(false));
                let limits = Arc::new(Mutex::new((max_segments, max_bytes)));
                let ring = RingCapture { stop_flag: stop_flag.clone(), quality: self.config.quality, limits: limits.clone(), children };
                // If the pruning worker cannot start, drop the capture rather than run unbounded.
                spawn_ring_pruner(stop_flag, ring_dir, limits, self.async_save.clone())
                    .map_err(|_| "Unable to start replay buffer quota cleanup")?;
                self.ring = Some(ring);
                Ok::<usize, &'static str>(count)
            })();
            let mut info = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(count) => { info.ring_pruned = info.ring_pruned.saturating_add(count); info.ring_issue = None; }
                Err(e) => info.ring_issue = Some(e),
            }
        }
    }

    /// Non-destructive inspection: do not consume the media gallery's save receipt.
    pub(crate) fn display_status(&mut self) -> String {
        let state = self.state();
        let info = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        let mut lines = vec![match state {
            RecordingState::Recording { .. } => i18n::t!("Recording").to_string(),
            RecordingState::Saving => i18n::t!("Saving").to_string(),
            RecordingState::Idle => i18n::t!("Idle").to_string(),
            RecordingState::Unavailable { reason } => reason.to_string(),
        }];
        if let Some(err) = info.last_error { lines.push(err.to_string()); }
        if self.config.mode == RecordingMode::Background {
            if let Some(reason) = info.ring_issue { lines.push(reason.to_string()); }
            #[cfg(target_os = "linux")]
            if let Some(ring) = self.ring.as_mut() {
                if ring.children.iter_mut().any(|c| !matches!(c.try_wait(), Ok(None))) {
                    lines.push(i18n::t!("Replay capture stopped unexpectedly").to_string());
                } else {
                    lines.push(i18n::t!("Replay buffer active").to_string());
                }
            }
            if info.ring_pruned > 0 {
                lines.push(format!("{}: {}", i18n::t!("Replay segments cleaned"), info.ring_pruned));
            }
        }
        lines.join(" · ")
    }

    /// Return the active recording configuration.
    pub(crate) fn config(&self) -> &RecordingConfig {
        &self.config
    }

    /// Update and atomically persist the recording configuration (values clamped),
    /// starting or stopping background segmented ring-buffer capture cleanly.
    pub(crate) fn update_config(&mut self, cfg: RecordingConfig) -> io::Result<()> {
        self.sync_async_state();
        let clamped = cfg.clamped();
        if let Some(ref path) = self.config_path {
            save_config_to(path, &clamped)?;
        }
        self.config = clamped;
        self.sync_background_ring();
        Ok(())
    }

    /// Return the current recording lifecycle state (reflecting completed
    /// background save transitions, finished backend probes, and early recorder
    /// process exit without blocking).
    pub(crate) fn state(&self) -> RecordingState {
        match &self.state {
            RecordingState::Saving => {
                let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                if guard.in_flight == 0 {
                    return RecordingState::Idle;
                }
            }
            RecordingState::Idle => {
                if self.backend_override.is_none()
                    && let Some(caps) = cached_backend_caps()
                    && caps.recorder.is_none()
                {
                    return RecordingState::Unavailable {
                        reason: caps.unavailable_reason_text(),
                    };
                }
            }
            RecordingState::Recording { .. } => {
                #[cfg(target_os = "linux")]
                {
                    let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(child) = child_guard.as_mut()
                        && !matches!(child.try_wait(), Ok(None))
                    {
                        return RecordingState::Unavailable {
                            reason: capture_exited_reason(),
                        };
                    }
                }
            }
            RecordingState::Unavailable { .. } => {}
        }
        self.state.clone()
    }

    /// Reconcile an unexpectedly exited recorder child process back to retryable
    /// [`RecordingState::Idle`], clearing stale handles and staging paths without
    /// blocking or touching `async_save`.
    ///
    /// Genuine missing-backend states (`RecordingState::Unavailable` or `Idle`
    /// with no recorder capability) are left strictly untouched.
    pub(crate) fn reconcile_early_exit(&mut self) -> Option<&'static str> {
        #[cfg(target_os = "linux")]
        {
            if !matches!(self.state, RecordingState::Recording { .. }) {
                return None;
            }
            let exited = {
                let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                let exited = child_guard
                    .as_mut()
                    .is_some_and(|c| !matches!(c.try_wait(), Ok(None)));
                if exited {
                    *child_guard = None;
                }
                exited
            };
            if !exited {
                return None;
            }
            self.active_output = None;
            self.active_staging = None;
            self.state = RecordingState::Idle;
            let reason = capture_exited_reason();
            self.async_save.lock().unwrap_or_else(|e| e.into_inner()).last_error = Some(reason);
            Some(reason)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self;
            None
        }
    }

    /// Returns `true` while a manual capture is actively recording.
    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.state(), RecordingState::Recording { .. })
    }

    /// Returns `true` while a background clip finalize/remux job is running.
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn is_saving(&self) -> bool {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.in_flight > 0
    }

    /// Drain the most recently finished background save outcome (for Media Gallery
    /// auto-refresh and toast notifications).
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn take_completed_save(&mut self) -> Option<Result<PathBuf, &'static str>> {
        self.sync_async_state();
        let mut guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending_delivery.take()
    }

    #[cfg(test)]
    pub(crate) fn last_completed_clip(&self) -> Option<PathBuf> {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_completed_clip.clone()
    }

    #[cfg(test)]
    pub(crate) fn last_error(&self) -> Option<&'static str> {
        let guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
        guard.last_error
    }

    #[cfg(test)]
    fn wait_for_save_for_test(&mut self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if !self.is_saving() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.sync_async_state();
    }

    /// Elapsed seconds for the current recording session (`0` when not recording).
    pub(crate) fn elapsed_secs(&self, now_unix_secs: u64) -> u64 {
        match self.state() {
            RecordingState::Recording {
                started_unix_secs, ..
            } => now_unix_secs.saturating_sub(started_unix_secs),
            _ => 0,
        }
    }

    /// Start manual game recording to `$XDG_DATA_HOME/aurora/recordings/`.
    pub(crate) fn start_manual(
        &mut self,
        app_id: Option<u32>,
        now_unix_secs: u64,
    ) -> Result<(), &'static str> {
        self.sync_async_state();
        if self.is_recording() {
            return Ok(());
        }
        // Clear any stale capture state if a prior recorder process exited early.
        if matches!(self.state, RecordingState::Recording { .. }) {
            #[cfg(target_os = "linux")]
            {
                let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                *child_guard = None;
            }
            self.active_output = None;
            self.active_staging = None;
            self.state = RecordingState::Idle;
        }
        let caps = self.effective_caps();
        let Some(ref recorder) = caps.recorder else {
            let reason = caps.unavailable_reason_text();
            self.state = RecordingState::Unavailable { reason };
            return Err(reason);
        };

        #[cfg(target_os = "linux")]
        {
            // Pause any background ring capture so two wf-recorder instances do not
            // contend for screencopy; stop_and_save resumes it if Background mode is active.
            self.stop_ring_capture();

            let Some(ref dir) = self.recordings_dir else {
                let reason = unavailable_reason();
                self.state = RecordingState::Unavailable { reason };
                return Err(reason);
            };
            if ensure_safe_directory(dir).is_err() {
                return Err("Unable to access local recordings directory");
            }
            prune_storage_quota(dir, self.config.max_storage_bytes())
                .map_err(|_| "Unable to clean the recording quota")?;

            let app_tag = app_id.unwrap_or(0);
            let out_path = unique_clip_path(dir, "aurora_clip", app_tag, now_unix_secs);
            // When ffmpeg is available, record into a hidden crash-safe `.part.mkv`
            // staging file and faststart-remux to `.mp4` on stop so the gallery
            // never sees half-written files or missing `moov` atoms.
            let (capture_target, staging) = if caps.ffmpeg.is_some() {
                let part = dir.join(format!(
                    ".aurora_clip_{app_tag}_{now_unix_secs}_{}.part.mkv",
                    CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                (part.clone(), Some(part))
            } else {
                (out_path.clone(), None)
            };
            let child = spawn_linux_recorder(recorder, &capture_target, self.config.quality)?;
            *self.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
            self.active_output = Some(out_path);
            self.active_staging = staging;
            self.state = RecordingState::Recording {
                started_unix_secs: now_unix_secs,
                app_id,
            };
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (recorder, app_id, now_unix_secs);
            let reason = caps.unavailable_reason_text();
            self.state = RecordingState::Unavailable { reason };
            Err(reason)
        }
    }

    /// Gracefully stop the active recording on a background worker thread
    /// (SIGINT finalization + `ffmpeg -movflags +faststart` remux + quota prune),
    /// transitioning immediately to [`RecordingState::Saving`] without blocking
    /// the UI thread (`< 1 ms` lock hold).
    pub(crate) fn stop_and_save(&mut self) -> Result<Option<PathBuf>, &'static str> {
        self.sync_async_state();
        if !self.is_recording() {
            if matches!(self.state, RecordingState::Recording { .. }) {
                #[cfg(target_os = "linux")]
                {
                    let mut child_guard = self.child.lock().unwrap_or_else(|e| e.into_inner());
                    *child_guard = None;
                }
                self.active_output = None;
                self.active_staging = None;
                self.state = RecordingState::Idle;
            }
            return Ok(None);
        }
        self.state = RecordingState::Saving;

        let output = self.active_output.take();
        let staging = self.active_staging.take();
        let recordings_dir = self.recordings_dir.clone();
        let max_bytes = self.config.max_storage_bytes();
        let ffmpeg = self.effective_caps().ffmpeg;
        let async_save = Arc::clone(&self.async_save);
        let is_global_singleton = self.is_global_singleton;
        #[cfg(target_os = "linux")]
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();

        {
            let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = guard.in_flight.saturating_add(1);
            guard.last_error = None;
        }

        let expected = output.clone();
        let spawn = std::thread::Builder::new()
            .name("aurora-rec-save".into())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                let result = finalize_manual_recording_worker(
                    child,
                    staging,
                    output,
                    recordings_dir,
                    max_bytes,
                    ffmpeg,
                );
                #[cfg(not(target_os = "linux"))]
                let result = {
                    let _ = (staging, recordings_dir, max_bytes, ffmpeg);
                    Ok(output)
                };
                record_async_save_outcome(&async_save, result);
                if is_global_singleton {
                    let mut mgr = RecordingManager::global()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    mgr.sync_async_state();
                }
            });

        if spawn.is_err() {
            let remaining = {
                let mut guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                guard.in_flight = guard.in_flight.saturating_sub(1);
                guard.last_error = Some("Failed to spawn recording save worker");
                guard.in_flight
            };
            if remaining == 0 && !self.is_recording() {
                self.state = RecordingState::Idle;
            }
            return Err("Failed to spawn recording save worker");
        }

        Ok(expected)
    }

    /// Save the most recent `duration_secs` from the local rolling ring buffer
    /// (or active recording) into `$XDG_DATA_HOME/aurora/recordings/` on a
    /// background worker thread (`< 1 ms` UI lock hold), producing a valid
    /// `-movflags +faststart` `.mp4` clip.
    pub(crate) fn save_recent_clip(
        &mut self,
        duration_secs: u32,
        app_id: Option<u32>,
    ) -> Result<PathBuf, &'static str> {
        self.sync_async_state();
        let clamped_dur = duration_secs.clamp(1, 3600);
        let caps = self.effective_caps();
        let Some(ffmpeg) = caps.ffmpeg.clone() else {
            if caps.recorder.is_none() {
                self.state = RecordingState::Unavailable { reason: caps.unavailable_reason_text() };
            }
            return Err(i18n::t!("Clip export requires ffmpeg"));
        };
        let Some(ref dir) = self.recordings_dir else {
            return Err(unavailable_reason());
        };
        if ensure_safe_directory(dir).is_err() {
            return Err("Unable to access local recordings directory");
        }

        // Prefer the newest rolling ring segments in `.ring/`, falling back to
        // the active staging/output clip if present.
        let ring_dir = dir.join(RING_SUBDIR_NAME);
        prune_ring_segments(&ring_dir, self.config.max_ring_segments())
            .map_err(|_| "Unable to clean the replay buffer quota")?;
        let mut sources = select_recent_ring_segments(&ring_dir, clamped_dur);
        if sources.is_empty()
            && let Some(active) = self
                .active_staging
                .clone()
                .or_else(|| self.active_output.clone())
                .filter(|p| {
                    fs::symlink_metadata(p)
                        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
                })
        {
            sources.push(active);
        }
        if sources.is_empty() {
            return Err(i18n::t!("No replay segments have been recorded yet"));
        }

        let ts = now_unix_secs();
        let app_tag = app_id.unwrap_or(0);
        let out_path = unique_clip_path(dir, "aurora_replay", app_tag, ts);
        let dir_owned = dir.clone();
        let max_bytes = self.config.max_storage_bytes();
        let async_save = Arc::clone(&self.async_save);
        let is_global_singleton = self.is_global_singleton;

        if !self.is_recording() {
            self.state = RecordingState::Saving;
        }
        {
            let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
            guard.in_flight = guard.in_flight.saturating_add(1);
            guard.last_error = None;
        }

        let expected = out_path.clone();
        let spawn = std::thread::Builder::new()
            .name("aurora-rec-replay".into())
            .spawn(move || {
                let res = export_recent_clip_worker(
                    &ffmpeg,
                    &sources,
                    clamped_dur,
                    &dir_owned,
                    &out_path,
                    max_bytes,
                )
                .map(Some);
                record_async_save_outcome(&async_save, res);
                if is_global_singleton {
                    let mut mgr = RecordingManager::global()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    mgr.sync_async_state();
                }
            });

        if spawn.is_err() {
            let remaining = {
                let mut guard = self.async_save.lock().unwrap_or_else(|e| e.into_inner());
                guard.in_flight = guard.in_flight.saturating_sub(1);
                guard.last_error = Some("Failed to spawn clip export worker");
                guard.in_flight
            };
            if remaining == 0 && !self.is_recording() {
                self.state = RecordingState::Idle;
            }
            return Err("Failed to spawn clip export worker");
        }

        Ok(expected)
    }

    /// Locally trim `source` to `range` using `ffmpeg -ss ... -to ... -c copy`.
    /// Strictly rejects invalid ranges (`start >= end`), symlink traversal, and
    /// non-regular files. Never modifies `source` or any Steam VDF.
    pub(crate) fn trim_clip_local(
        source: &Path,
        range: ClipTrimRange,
    ) -> Result<PathBuf, &'static str> {
        if !range.is_valid() {
            return Err("Trim start must be earlier than trim end");
        }
        let validated = validate_clip_source_no_symlinks(source)?;
        let caps = resolve_backend_caps();
        let Some(ffmpeg) = caps.ffmpeg else {
            return Err(i18n::t!("Clip export requires ffmpeg"));
        };
        let out_path = trimmed_output_path(&validated, range)?;

        let status = std::process::Command::new(&ffmpeg)
            .args([
                "-y",
                "-ss",
                &range.start_secs.to_string(),
                "-to",
                &range.end_secs.to_string(),
                "-i",
            ])
            .arg(&validated)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&out_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|_| unavailable_reason())?;

        if !status.success() {
            let _ = fs::remove_file(&out_path);
            return Err("Failed to trim clip locally");
        }
        let meta = fs::symlink_metadata(&out_path).map_err(|_| "Trimmed clip missing")?;
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            let _ = fs::remove_file(&out_path);
            return Err("Trimmed clip output invalid");
        }
        Ok(out_path)
    }
}

impl Drop for RecordingManager {
    fn drop(&mut self) {
        self.stop_ring_capture();
        #[cfg(target_os = "linux")]
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            stop_child_gracefully(&mut child);
        }
    }
}

fn unique_clip_path(dir: &Path, prefix: &str, app_tag: u32, ts: u64) -> PathBuf {
    let candidate = dir.join(format!("{prefix}_{app_tag}_{ts}.mp4"));
    if !candidate.exists() {
        return candidate;
    }
    let seq = CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{prefix}_{app_tag}_{ts}_{seq}.mp4"))
}

fn record_async_save_outcome(
    async_save: &Mutex<AsyncSaveStatus>,
    result: Result<Option<PathBuf>, &'static str>,
) {
    let mut guard = async_save.lock().unwrap_or_else(|e| e.into_inner());
    guard.in_flight = guard.in_flight.saturating_sub(1);
    match result {
        Ok(Some(path)) => {
            guard.last_completed_clip = Some(path.clone());
            guard.last_error = None;
            guard.pending_delivery = Some(Ok(path));
        }
        Ok(None) => {
            guard.last_error = None;
        }
        Err(err) => {
            guard.last_error = Some(err);
            guard.pending_delivery = Some(Err(err));
        }
    }
}

fn is_valid_non_empty_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file() && m.len() > 0)
}

#[cfg(target_os = "linux")]
fn finalize_manual_recording_worker(
    mut child: Option<std::process::Child>,
    staging: Option<PathBuf>,
    output: Option<PathBuf>,
    recordings_dir: Option<PathBuf>,
    max_bytes: u64,
    ffmpeg: Option<PathBuf>,
) -> Result<Option<PathBuf>, &'static str> {
    let had_child = child.is_some();
    if let Some(ref mut proc) = child {
        stop_child_gracefully(proc);
    }

    let final_path = match (staging, output, ffmpeg) {
        (Some(part_path), Some(out_path), Some(ffmpeg_bin)) => {
            if !is_valid_non_empty_file(&part_path) {
                let _ = fs::remove_file(&part_path);
                None
            } else {
                let tmp_mp4 = out_path.with_extension(format!(
                    "tmp.{}.mp4",
                    CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                let remux_ok = std::process::Command::new(&ffmpeg_bin)
                    .args(["-y", "-i"])
                    .arg(&part_path)
                    .args(["-c", "copy", "-movflags", "+faststart"])
                    .arg(&tmp_mp4)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
                    && is_valid_non_empty_file(&tmp_mp4);

                if remux_ok && fs::rename(&tmp_mp4, &out_path).is_ok() {
                    let _ = fs::remove_file(&part_path);
                    Some(out_path)
                } else {
                    let _ = fs::remove_file(&tmp_mp4);
                    // Fall back to preserving the valid Matroska capture rather than
                    // silently discarding the user's recording.
                    let mkv_fallback = out_path.with_extension("mkv");
                    if fs::rename(&part_path, &mkv_fallback).is_ok()
                        && is_valid_non_empty_file(&mkv_fallback)
                    {
                        Some(mkv_fallback)
                    } else {
                        let _ = fs::remove_file(&part_path);
                        return Err("Failed to finalize recording");
                    }
                }
            }
        }
        (None, Some(out_path), _) => is_valid_non_empty_file(&out_path).then_some(out_path),
        (Some(part_path), _, _) => {
            let _ = fs::remove_file(&part_path);
            None
        }
        (None, None, _) => None,
    };

    if let Some(ref dir) = recordings_dir {
        prune_storage_quota(dir, max_bytes).map_err(|_| "Recording finalized; storage quota cleanup failed")?;
        if final_path.as_ref().is_some_and(|p| !is_valid_non_empty_file(p)) {
            return Err("Recording exceeded the storage quota and was removed");
        }
    }
    if had_child && final_path.is_none() {
        return Err("Recording produced no video data");
    }
    Ok(final_path)
}

fn export_recent_clip_worker(
    ffmpeg: &Path,
    sources: &[PathBuf],
    duration_secs: u32,
    recordings_dir: &Path,
    out_path: &Path,
    max_bytes: u64,
) -> Result<PathBuf, &'static str> {
    let seq = CLIP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_out = recordings_dir.join(format!(".aurora_replay_tmp_{seq}.mp4"));

    let ok = if sources.len() == 1 {
        std::process::Command::new(ffmpeg)
            .args(["-y", "-sseof", &format!("-{duration_secs}"), "-i"])
            .arg(&sources[0])
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&tmp_out)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && is_valid_non_empty_file(&tmp_out)
    } else {
        let ring_dir = recordings_dir.join(RING_SUBDIR_NAME);
        let concat_list = ring_dir.join(format!(".concat_{}_{seq}.txt", std::process::id()));
        let merged_tmp = recordings_dir.join(format!(".aurora_replay_merged_{seq}.mp4"));
        let mut list_body = String::new();
        for seg in sources {
            let escaped = seg.to_string_lossy().replace('\'', "'\\''");
            list_body.push_str(&format!("file '{escaped}'\n"));
        }
        let wrote = fs::write(&concat_list, list_body).is_ok();
        let merged_ok = wrote
            && std::process::Command::new(ffmpeg)
                .args(["-y", "-f", "concat", "-safe", "0", "-i"])
                .arg(&concat_list)
                .args(["-c", "copy", "-movflags", "+faststart"])
                .arg(&merged_tmp)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            && is_valid_non_empty_file(&merged_tmp);
        let _ = fs::remove_file(&concat_list);

        if merged_ok {
            let trimmed_ok = std::process::Command::new(ffmpeg)
                .args(["-y", "-sseof", &format!("-{duration_secs}"), "-i"])
                .arg(&merged_tmp)
                .args(["-c", "copy", "-movflags", "+faststart"])
                .arg(&tmp_out)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
                && is_valid_non_empty_file(&tmp_out);
            let _ = fs::remove_file(&merged_tmp);
            trimmed_ok
        } else {
            let _ = fs::remove_file(&merged_tmp);
            false
        }
    };

    if !ok || fs::rename(&tmp_out, out_path).is_err() || !is_valid_non_empty_file(out_path) {
        let _ = fs::remove_file(&tmp_out);
        let _ = fs::remove_file(out_path);
        return Err("Failed to export recent clip");
    }
    prune_storage_quota(recordings_dir, max_bytes).map_err(|_| "Clip exported; storage quota cleanup failed")?;
    if !is_valid_non_empty_file(out_path) { return Err("Exported clip exceeded the storage quota and was removed"); }
    Ok(out_path.to_path_buf())
}

#[cfg(target_os = "linux")]
fn spawn_ring_pruner(

    stop_flag: Arc<AtomicBool>,
    ring_dir: PathBuf,
    limits: Arc<Mutex<(usize,u64)>>,
    report: Arc<Mutex<AsyncSaveStatus>>,
) -> io::Result<()> {
    std::thread::Builder::new().name("aurora-rec-ring-prune".into()).spawn(move || {
        let every = ((RING_SEGMENT_SECS as u64 * 1000) / 2 / 200).max(1);
        let mut tick = 0u64;
        while !stop_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(200));
            if stop_flag.load(Ordering::Acquire) { break; }
            tick += 1;
            if tick % every != 0 { continue; }
            let (max_segments,max_bytes) = *limits.lock().unwrap_or_else(|e| e.into_inner());
            let result = prune_ring_segments(&ring_dir, max_segments)
                .and_then(|n| prune_ring_storage_quota(&ring_dir, max_bytes).map(|m| n.saturating_add(m)));
            let mut r = report.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(count) => { r.ring_pruned = r.ring_pruned.saturating_add(count); r.ring_issue = None; }
                Err(_) => { r.ring_issue = Some("Unable to clean the replay buffer quota"); }
            }
        }
    }).map(|_| ())
}

#[cfg(target_os = "linux")]
fn spawn_linux_ring_recorder(
    recorder: &RecorderBackend,
    ffmpeg: Option<&Path>,
    ring_dir: &Path,
    quality: RecordingQuality,
    max_segments: usize,
) -> Result<Vec<std::process::Child>, &'static str> {
    let session_ts = now_unix_secs();
    let seg_pattern = ring_dir.join(format!("ring_{session_ts}_%06d.ts"));

    match recorder {
        RecorderBackend::WfRecorder(wf_bin) => {
            if let Some(ffmpeg_bin) = ffmpeg {
                // Pipe MPEG-TS stream from wf-recorder into ffmpeg's segment muxer
                // so every 15s chunk is an independent seekable `.ts` segment.
                let mut wf_child = std::process::Command::new(wf_bin)
                    .args([
                        "-c",
                        "libx264",
                        "-p",
                        &format!("crf={}", quality.crf()),
                        "-m",
                        "mpegts",
                        "-f",
                        "/dev/stdout",
                    ])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|_| unavailable_reason())?;

                let Some(wf_stdout) = wf_child.stdout.take() else {
                    stop_child_gracefully(&mut wf_child);
                    return Err(unavailable_reason());
                };

                let seg_time = RING_SEGMENT_SECS.to_string();
                let ff_child = std::process::Command::new(ffmpeg_bin)
                    .args([
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-f",
                        "mpegts",
                        "-i",
                        "pipe:0",
                        "-c",
                        "copy",
                        "-f",
                        "segment",
                        "-segment_time",
                        &seg_time,
                        "-segment_format",
                        "mpegts",
                        "-reset_timestamps",
                        "1",
                    ])
                    .arg(&seg_pattern)
                    .stdin(std::process::Stdio::from(wf_stdout))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();

                match ff_child {
                    Ok(ff) => Ok(vec![wf_child, ff]),
                    Err(_) => {
                        stop_child_gracefully(&mut wf_child);
                        Err(unavailable_reason())
                    }
                }
            } else {
                // Fallback without ffmpeg: write a single resilient Matroska ring file.
                let mkv_path = ring_dir.join(format!("ring_{session_ts}.mkv"));
                let child = std::process::Command::new(wf_bin)
                    .arg("-f")
                    .arg(&mkv_path)
                    .args([
                        "-m",
                        "matroska",
                        "-c",
                        "libx264",
                        "-p",
                        &format!("crf={}", quality.crf()),
                    ])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|_| unavailable_reason())?;
                Ok(vec![child])
            }
        }
        RecorderBackend::WlScreenrec(wls_bin) => {
            // Write a resilient Matroska ring file via wl-screenrec (libavformat
            // infers the container from `.mkv`; never pass wf-recorder flags).
            let mkv_path = ring_dir.join(format!("ring_{session_ts}.mkv"));
            let child = std::process::Command::new(wls_bin)
                .arg("-f")
                .arg(&mkv_path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|_| unavailable_reason())?;
            Ok(vec![child])
        }
        RecorderBackend::PipeWireGStreamer(gst_bin) => {
            let max_dur_ns = (RING_SEGMENT_SECS as u64).saturating_mul(1_000_000_000);
            let child = std::process::Command::new(gst_bin)
                .args([
                    "-e",
                    "pipewiresrc",
                    "!",
                    "videoconvert",
                    "!",
                    "x264enc",
                    &format!("bitrate={}", quality.bitrate_kbps()),
                    "tune=zerolatency",
                    "key-int-max=60",
                    "!",
                    "mpegtsmux",
                    "!",
                    "multifilesink",
                    &format!("location={}", seg_pattern.display()),
                    "next-file=max-duration",
                    &format!("max-file-duration={max_dur_ns}"),
                    &format!("max-files={}", max_segments.max(1)),
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|_| unavailable_reason())?;
            Ok(vec![child])
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_linux_recorder(
    recorder: &RecorderBackend,
    output: &Path,
    quality: RecordingQuality,
) -> Result<std::process::Child, &'static str> {
    let is_mkv = output
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("mkv"));
    let mut cmd = match recorder {
        RecorderBackend::WfRecorder(bin) => {
            let mut c = std::process::Command::new(bin);
            c.arg("-f")
                .arg(output)
                .args(["-c", "libx264", "-p", &format!("crf={}", quality.crf())]);
            if is_mkv {
                c.args(["-m", "matroska"]);
            }
            c
        }
        RecorderBackend::WlScreenrec(bin) => {
            let mut c = std::process::Command::new(bin);
            c.arg("-f").arg(output);
            c
        }
        RecorderBackend::PipeWireGStreamer(bin) => {
            let mux = if is_mkv { "matroskamux" } else { "mp4mux" };
            let mut c = std::process::Command::new(bin);
            c.args([
                "-e",
                "pipewiresrc",
                "!",
                "videoconvert",
                "!",
                "x264enc",
                &format!("bitrate={}", quality.bitrate_kbps()),
                "tune=zerolatency",
                "!",
                mux,
                "!",
                "filesink",
                &format!("location={}", output.display()),
            ]);
            c
        }
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| unavailable_reason())
}

#[cfg(target_os = "linux")]
fn stop_child_gracefully(child: &mut std::process::Child) {
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        // Send SIGINT so wf-recorder / gst-launch-1.0 -e finalizes the MP4 moov atom.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    #[test]
    fn settings_inspection_does_not_consume_the_save_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(dir.path().join("cfg.json"), dir.path().to_path_buf(),
            BackendCaps::default());
        { let mut s = mgr.async_save.lock().unwrap(); s.last_error = Some("export failed");
          s.pending_delivery = Some(Err("export failed")); }
        assert!(mgr.display_status().contains("export failed"));
        assert_eq!(mgr.take_completed_save(), Some(Err("export failed")));
    }

    use super::*;

    #[test]
    fn config_clamps_buffer_minutes_and_storage_quota() {
        let too_low = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 0,
            quality: RecordingQuality::Low,
            max_storage_gb: 0,
        }
        .clamped();
        assert_eq!(too_low.buffer_minutes, MIN_BUFFER_MINUTES);
        assert_eq!(too_low.max_storage_gb, MIN_STORAGE_GB);

        let too_high = RecordingConfig {
            mode: RecordingMode::Manual,
            buffer_minutes: 999,
            quality: RecordingQuality::High,
            max_storage_gb: 500,
        }
        .clamped();
        assert_eq!(too_high.buffer_minutes, MAX_BUFFER_MINUTES);
        assert_eq!(too_high.max_storage_gb, MAX_STORAGE_GB);

        let in_range = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 45,
            quality: RecordingQuality::Medium,
            max_storage_gb: 16,
        }
        .clamped();
        assert_eq!(in_range.buffer_minutes, 45);
        assert_eq!(in_range.max_storage_gb, 16);
        assert_eq!(in_range.max_storage_bytes(), 16 * BYTES_PER_GIB);
    }

    #[test]
    fn config_disk_roundtrip_and_corrupt_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("recording.json");

        // Missing file -> defaults.
        assert_eq!(load_config_from(&cfg_path), RecordingConfig::default());

        // Round-trip clamps out-of-range values before writing.
        let raw_cfg = RecordingConfig {
            mode: RecordingMode::Background,
            buffer_minutes: 250,
            quality: RecordingQuality::High,
            max_storage_gb: 0,
        };
        save_config_to(&cfg_path, &raw_cfg).unwrap();
        let loaded = load_config_from(&cfg_path);
        assert_eq!(loaded.mode, RecordingMode::Background);
        assert_eq!(loaded.buffer_minutes, MAX_BUFFER_MINUTES);
        assert_eq!(loaded.quality, RecordingQuality::High);
        assert_eq!(loaded.max_storage_gb, MIN_STORAGE_GB);

        // Corrupt JSON -> safe default fallback.
        fs::write(&cfg_path, b"{not-valid-json").unwrap();
        assert_eq!(load_config_from(&cfg_path), RecordingConfig::default());
    }

    #[test]
    fn quota_pruning_deletes_oldest_clips_first_in_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = dir.path().join("clip_01.mp4");
        let c2 = dir.path().join("clip_02.mp4");
        let c3 = dir.path().join("clip_03.mp4");
        let ignored = dir.path().join("notes.txt");

        fs::write(&c1, vec![b'a'; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&c2, vec![b'b'; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&c3, vec![b'c'; 100]).unwrap();
        fs::write(&ignored, vec![b'x'; 500]).unwrap();

        // Allow 180 bytes of clips -> must prune clip_01 and clip_02, keeping clip_03 & notes.txt.
        let pruned = prune_storage_quota(dir.path(), 180).unwrap();
        assert_eq!(pruned, 2);
        assert!(!c1.exists());
        assert!(!c2.exists());
        assert!(c3.exists());
        assert!(ignored.exists());
    }

    #[test]
    fn trim_clip_local_rejects_invalid_range_and_symlink_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let real_clip = dir.path().join("real.mp4");
        fs::write(&real_clip, b"fake-mp4-content").unwrap();

        // Invalid ranges (start >= end).
        assert!(
            RecordingManager::trim_clip_local(&real_clip, ClipTrimRange { start_secs: 10, end_secs: 10 }).is_err()
        );
        assert!(
            RecordingManager::trim_clip_local(&real_clip, ClipTrimRange { start_secs: 15, end_secs: 5 }).is_err()
        );

        // Parent directory traversal component.
        let traversal = dir.path().join("sub").join("..").join("real.mp4");
        assert!(
            RecordingManager::trim_clip_local(&traversal, ClipTrimRange { start_secs: 0, end_secs: 5 }).is_err()
        );

        // Symlink rejection on Unix.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.mp4");
            std::os::unix::fs::symlink(&real_clip, &link).unwrap();
            assert!(
                RecordingManager::trim_clip_local(&link, ClipTrimRange { start_secs: 0, end_secs: 5 }).is_err()
            );

            let linked_dir = dir.path().join("linked_dir");
            let sub = dir.path().join("sub_real");
            fs::create_dir_all(&sub).unwrap();
            let nested = sub.join("nested.mp4");
            fs::write(&nested, b"fake-mp4-nested").unwrap();
            std::os::unix::fs::symlink(&sub, &linked_dir).unwrap();
            assert!(
                RecordingManager::trim_clip_local(
                    &linked_dir.join("nested.mp4"),
                    ClipTrimRange { start_secs: 0, end_secs: 5 }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn unavailable_backend_fallback_transitions_cleanly_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            dir.path().join("recordings"),
            BackendCaps {
                recorder: None,
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        assert!(!mgr.is_recording());
        assert_eq!(mgr.elapsed_secs(1000), 0);
        assert!(matches!(mgr.state(), RecordingState::Unavailable { .. }));

        let err = mgr.start_manual(Some(730), 1000).unwrap_err();
        assert_eq!(err, i18n::t!("Recording backend unavailable on this device"));
        assert!(!mgr.is_recording());
        assert!(matches!(mgr.state(), RecordingState::Unavailable { .. }));
        assert_eq!(mgr.stop_and_save().unwrap(), None);
        assert!(mgr.save_recent_clip(30, Some(730)).is_err());
    }

    #[test]
    fn clip_trim_range_and_formatting_helpers() {
        let r = ClipTrimRange { start_secs: 5, end_secs: 35 };
        assert!(r.is_valid());
        assert_eq!(r.duration_secs(), 30);
        assert!(!ClipTrimRange { start_secs: 30, end_secs: 30 }.is_valid());
        assert_eq!(format_duration_secs(65), "01:05");
        assert_eq!(format_duration_secs(3661), "1:01:01");
        assert_eq!(format_size_bytes(512), "512 B");
        assert_eq!(format_size_bytes(2048), "2 KB");
        assert_eq!(format_size_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn config_serde_default_is_backward_compatible() {
        let empty: RecordingConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, RecordingConfig::default());

        let partial: RecordingConfig =
            serde_json::from_str(r#"{"mode":"Background"}"#).unwrap();
        assert_eq!(partial.mode, RecordingMode::Background);
        assert_eq!(partial.buffer_minutes, DEFAULT_BUFFER_MINUTES);
        assert_eq!(partial.quality, RecordingQuality::Medium);
        assert_eq!(partial.max_storage_gb, DEFAULT_STORAGE_GB);
    }

    #[test]
    fn segmented_ring_pruning_and_selection_enforce_bounds_and_ignore_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let ring = dir.path().join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring).unwrap();

        let mut paths = Vec::new();
        for idx in 0..5 {
            let p = ring.join(format!("ring_1000_{idx:06}.ts"));
            fs::write(&p, vec![b's'; 128]).unwrap();
            std::thread::sleep(Duration::from_millis(12));
            paths.push(p);
        }
        // Hidden temp file and non-segment file must never be pruned or selected.
        let hidden = ring.join(".concat_1.txt");
        let note = ring.join("readme.txt");
        fs::write(&hidden, b"file 'a'\n").unwrap();
        fs::write(&note, b"keep").unwrap();

        // Keep at most 3 segments -> deletes oldest 2.
        let pruned = prune_ring_segments(&ring, 3).unwrap();
        assert_eq!(pruned, 2);
        assert!(!paths[0].exists());
        assert!(!paths[1].exists());
        assert!(paths[2].exists());
        assert!(paths[3].exists());
        assert!(paths[4].exists());
        assert!(hidden.exists());
        assert!(note.exists());

        // Select segments for 30s (ceil(30/15) + 1 = 3 segments) in chronological order.
        let selected = select_recent_ring_segments(&ring, 30);
        assert_eq!(selected, vec![paths[2].clone(), paths[3].clone(), paths[4].clone()]);

        // Quota prune to 200 bytes -> keeps only the newest segment (128 bytes).
        let quota_pruned = prune_ring_storage_quota(&ring, 200).unwrap();
        assert_eq!(quota_pruned, 2);
        assert!(!paths[2].exists());
        assert!(!paths[3].exists());
        assert!(paths[4].exists());
        assert!(hidden.exists());
    }

    #[test]
    fn non_blocking_stop_and_save_transitions_recording_saving_idle() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let out_file = rec_dir.join("aurora_clip_70300_1700000000.mp4");
        fs::write(&out_file, b"mp4-placeholder").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        // Simulate an active manual recording session.
        mgr.state = RecordingState::Recording {
            started_unix_secs: 1_700_000_000,
            app_id: Some(70300),
        };
        mgr.active_output = Some(out_file.clone());

        let t0 = std::time::Instant::now();
        let expected = mgr.stop_and_save().unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "stop_and_save must return non-blockingly"
        );
        assert_eq!(expected, Some(out_file.clone()));
        // Immediately after returning, manager is Saving or already Idle if worker beat us.
        assert!(matches!(
            mgr.state(),
            RecordingState::Saving | RecordingState::Idle
        ));

        mgr.wait_for_save_for_test(Duration::from_secs(2));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert_eq!(mgr.last_completed_clip(), Some(out_file.clone()));
        assert_eq!(mgr.last_error(), None);
        assert_eq!(mgr.take_completed_save(), Some(Ok(out_file)));
        assert_eq!(mgr.take_completed_save(), None);
    }

    #[test]
    fn non_blocking_save_recent_clip_transitions_and_records_error_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        let ring_dir = rec_dir.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_dir).unwrap();
        fs::write(ring_dir.join("ring_1000_000001.ts"), b"fake-ts-chunk").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/nonexistent/wf"))),
                ffmpeg: Some(PathBuf::from("/nonexistent/ffmpeg-missing")),
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        assert_eq!(mgr.state(), RecordingState::Idle);

        let t0 = std::time::Instant::now();
        let queued_path = mgr.save_recent_clip(30, Some(70300)).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(200),
            "save_recent_clip must return non-blockingly"
        );
        assert!(queued_path.to_string_lossy().contains("aurora_replay_70300_"));

        mgr.wait_for_save_for_test(Duration::from_secs(2));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert!(mgr.last_error().is_some());
        assert!(matches!(mgr.take_completed_save(), Some(Err(_))));
    }

    #[test]
    fn async_save_completion_syncs_saving_to_idle_and_preserves_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        let ring_dir = rec_dir.join(RING_SUBDIR_NAME);
        fs::create_dir_all(&ring_dir).unwrap();
        let out_file = rec_dir.join("aurora_clip_70300_1700000123.mp4");
        fs::write(&out_file, b"mp4-placeholder").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        assert!(!mgr.is_global_singleton);
        mgr.config.mode = RecordingMode::Background;
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 1;
            guard.last_error = None;
        }

        // While worker is still in flight, sync_async_state() must not transition early.
        mgr.sync_async_state();
        assert_eq!(mgr.state, RecordingState::Saving);

        // Simulate lock-order-safe worker completion:
        // 1. record_async_save_outcome acquires and fully drops `async_save`.
        // 2. sync_async_state acquires manager first, then `async_save`.
        let async_save = Arc::clone(&mgr.async_save);
        record_async_save_outcome(&async_save, Ok(Some(out_file.clone())));
        mgr.sync_async_state();

        // Internal state must now be Idle (not merely masked by `state()` getter),
        // while pending_delivery remains intact for Media Gallery's `take_completed_save()`.
        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert_eq!(mgr.last_completed_clip(), Some(out_file.clone()));
        assert_eq!(mgr.last_error(), None);
        assert_eq!(mgr.take_completed_save(), Some(Ok(out_file)));
        assert_eq!(mgr.take_completed_save(), None);

        // Error completion also transitions Saving -> Idle and preserves the error delivery.
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 1;
        }
        record_async_save_outcome(&async_save, Err("Failed to finalize recording"));
        mgr.sync_async_state();

        assert_eq!(mgr.state, RecordingState::Idle);
        assert!(!mgr.is_saving());
        assert_eq!(mgr.last_error(), Some("Failed to finalize recording"));
        assert_eq!(
            mgr.take_completed_save(),
            Some(Err("Failed to finalize recording"))
        );
        assert_eq!(mgr.take_completed_save(), None);
    }

    #[test]
    fn detect_backends_odin3_missing_pipewiresrc_short_circuits() {
        let mut probed = Vec::new();
        let caps = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                "ffmpeg" => Some(PathBuf::from("/usr/bin/ffmpeg")),
                _ => None,
            },
            |_, elem| {
                probed.push(elem.to_string());
                matches!(elem, "videoconvert" | "x264enc" | "matroskamux" | "mp4mux" | "filesink")
            },
            true,
            false,
            true,
        );
        assert_eq!(caps.recorder, None);
        assert_eq!(
            caps.unavailable_reason,
            BackendUnavailableReason::MissingPipeWirePlugin
        );
        assert_eq!(probed, vec!["pipewiresrc"]);

        let dir = tempfile::tempdir().unwrap();
        let expected_reason = caps.unavailable_reason_text();
        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            dir.path().join("recordings"),
            caps,
        );
        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: expected_reason,
            }
        );
        assert_eq!(mgr.reconcile_early_exit(), None);
        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: expected_reason,
            }
        );
        assert_eq!(mgr.start_manual(Some(730), 1000), Err(expected_reason));
    }

    #[test]
    fn detect_backends_requires_gst_inspect_alongside_gst_launch() {
        let mut inspect_called = false;
        let caps = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                _ => None,
            },
            |_, _| {
                inspect_called = true;
                true
            },
            true,
            false,
            true,
        );
        assert_eq!(caps.recorder, None);
        assert_eq!(caps.unavailable_reason, BackendUnavailableReason::Generic);
        assert!(!inspect_called);
    }

    #[test]
    fn detect_backends_selects_pipewire_gstreamer_when_all_elements_present() {
        let caps_with_ffmpeg = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                "ffmpeg" => Some(PathBuf::from("/usr/bin/ffmpeg")),
                _ => None,
            },
            |_, elem| {
                matches!(
                    elem,
                    "pipewiresrc" | "videoconvert" | "x264enc" | "matroskamux" | "filesink"
                )
            },
            true,
            false,
            true,
        );
        assert_eq!(
            caps_with_ffmpeg.recorder,
            Some(RecorderBackend::PipeWireGStreamer(PathBuf::from(
                "/usr/bin/gst-launch-1.0"
            )))
        );

        let caps_without_ffmpeg = detect_backends_with(
            |bin| match bin {
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                _ => None,
            },
            |_, elem| {
                matches!(
                    elem,
                    "pipewiresrc" | "videoconvert" | "x264enc" | "mp4mux" | "filesink"
                )
            },
            true,
            false,
            true,
        );
        assert_eq!(
            caps_without_ffmpeg.recorder,
            Some(RecorderBackend::PipeWireGStreamer(PathBuf::from(
                "/usr/bin/gst-launch-1.0"
            )))
        );
    }

    #[test]
    fn detect_backends_wf_recorder_sway_vs_kwin_and_desktop_parsing() {
        assert!(is_non_wlroots_desktop("KDE"));
        assert!(is_non_wlroots_desktop("KDE:plasma"));
        assert!(is_non_wlroots_desktop("ubuntu:GNOME"));
        assert!(!is_non_wlroots_desktop("sway"));
        assert!(!is_non_wlroots_desktop("Hyprland"));

        let sway_caps = detect_backends_with(
            |bin| match bin {
                "wf-recorder" => Some(PathBuf::from("/usr/bin/wf-recorder")),
                _ => None,
            },
            |_, _| false,
            true,
            true,
            false,
        );
        assert_eq!(
            sway_caps.recorder,
            Some(RecorderBackend::WfRecorder(PathBuf::from(
                "/usr/bin/wf-recorder"
            )))
        );

        let kwin_caps = detect_backends_with(
            |bin| match bin {
                "wf-recorder" => Some(PathBuf::from("/usr/bin/wf-recorder")),
                "gst-launch-1.0" => Some(PathBuf::from("/usr/bin/gst-launch-1.0")),
                "gst-inspect-1.0" => Some(PathBuf::from("/usr/bin/gst-inspect-1.0")),
                _ => None,
            },
            |_, _| false,
            true,
            false,
            true,
        );
        assert_eq!(kwin_caps.recorder, None);
        assert_eq!(
            kwin_caps.unavailable_reason,
            BackendUnavailableReason::UnsupportedCompositor
        );
    }

    #[test]
    fn detect_backends_wl_screenrec_sway_fallback_when_wf_recorder_absent() {
        let caps = detect_backends_with(
            |bin| match bin {
                "wl-screenrec" => Some(PathBuf::from("/usr/bin/wl-screenrec")),
                _ => None,
            },
            |_, _| false,
            true,
            true,
            false,
        );
        assert_eq!(
            caps.recorder,
            Some(RecorderBackend::WlScreenrec(PathBuf::from(
                "/usr/bin/wl-screenrec"
            )))
        );
    }

    #[test]
    fn overlapping_async_saves_keep_saving_until_all_in_flight_finish() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();
        let clip_a = rec_dir.join("aurora_replay_70300_1700000201.mp4");
        let clip_b = rec_dir.join("aurora_replay_70300_1700000202.mp4");
        fs::write(&clip_a, b"clip-a").unwrap();
        fs::write(&clip_b, b"clip-b").unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir,
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/false"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );
        mgr.state = RecordingState::Saving;
        {
            let mut guard = mgr.async_save.lock().unwrap();
            guard.in_flight = 2;
        }

        let async_save = Arc::clone(&mgr.async_save);
        record_async_save_outcome(&async_save, Ok(Some(clip_a)));
        mgr.sync_async_state();

        // One worker is still in flight -> must remain Saving.
        assert!(mgr.is_saving());
        assert_eq!(mgr.state, RecordingState::Saving);
        assert_eq!(mgr.state(), RecordingState::Saving);

        record_async_save_outcome(&async_save, Ok(Some(clip_b.clone())));
        mgr.sync_async_state();

        // All workers finished -> now transitions cleanly to Idle.
        assert!(!mgr.is_saving());
        assert_eq!(mgr.state, RecordingState::Idle);
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert_eq!(mgr.last_completed_clip(), Some(clip_b));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_early_exit_reconciles_to_idle_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();

        let mut mgr = RecordingManager::new_for_test(
            dir.path().join("recording.json"),
            rec_dir.clone(),
            BackendCaps {
                recorder: Some(RecorderBackend::WfRecorder(PathBuf::from("/bin/true"))),
                ffmpeg: None,
                unavailable_reason: BackendUnavailableReason::Generic,
            },
        );

        let child = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");

        let out_path = rec_dir.join("early_exit_clip.mp4");
        let staging_path = rec_dir.join(".early_exit_clip.part.mkv");
        mgr.state = RecordingState::Recording {
            started_unix_secs: 1_700_000_000,
            app_id: Some(730),
        };
        mgr.active_output = Some(out_path);
        mgr.active_staging = Some(staging_path);
        {
            let mut guard = mgr.child.lock().unwrap();
            *guard = Some(child);
        }

        // Wait up to 1s for `/bin/true` to finish exiting before checking state.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if !matches!(mgr.state(), RecordingState::Recording { .. }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert_eq!(
            mgr.state(),
            RecordingState::Unavailable {
                reason: capture_exited_reason(),
            }
        );
        assert!(!mgr.is_recording());
        assert_eq!(mgr.elapsed_secs(1_700_000_042), 0);

        // Reconciling clears stale handle/paths, transitions back to retryable Idle,
        // and returns the localized early-exit notice.
        assert_eq!(mgr.reconcile_early_exit(), Some(capture_exited_reason()));
        assert_eq!(mgr.state(), RecordingState::Idle);
        assert!(mgr.active_output.is_none());
        assert!(mgr.active_staging.is_none());
        assert!(mgr.child.lock().unwrap().is_none());

        // Second call is idempotent and preserves Idle.
        assert_eq!(mgr.reconcile_early_exit(), None);
        assert_eq!(mgr.state(), RecordingState::Idle);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_finalize_manual_recording_worker_rejects_empty_or_missing_output() {
        let dir = tempfile::tempdir().unwrap();
        let rec_dir = dir.path().join("recordings");
        fs::create_dir_all(&rec_dir).unwrap();

        let missing_out = rec_dir.join("missing_clip.mp4");
        let child_missing = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");
        let res_missing = finalize_manual_recording_worker(
            Some(child_missing),
            None,
            Some(missing_out),
            Some(rec_dir.clone()),
            BYTES_PER_GIB,
            None,
        );
        assert_eq!(res_missing, Err("Recording produced no video data"));

        let empty_out = rec_dir.join("empty_clip.mp4");
        fs::write(&empty_out, b"").unwrap();
        let child_empty = std::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn /bin/true");
        let res_empty = finalize_manual_recording_worker(
            Some(child_empty),
            None,
            Some(empty_out),
            Some(rec_dir),
            BYTES_PER_GIB,
            None,
        );
        assert_eq!(res_empty, Err("Recording produced no video data"));
    }
}
