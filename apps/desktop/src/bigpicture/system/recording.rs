//! Steam Game Recording backend (SGM-08).
//!
//! Provides local-only manual and background ring-buffer game clip recording on
//! Linux Wayland/Sway (`wf-recorder` / PipeWire GStreamer fallback) and local
//! `ffmpeg` clip trimming. All configuration lives under
//! `$XDG_CONFIG_HOME/aurora/recording.json` and all media clips live strictly
//! under `$XDG_DATA_HOME/aurora/recordings/`. Never reads or mutates any Steam
//! directory or VDF file.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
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

/// Lightweight metadata for a local game clip displayed in the Media gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalClipInfo {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub estimated_duration_secs: u32,
    pub modified: SystemTime,
}

/// Detected capture backend binary on Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecorderBackend {
    WfRecorder(PathBuf),
    PipeWireGStreamer(PathBuf),
}

/// Cached off-thread probe result for encoder binaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BackendCaps {
    recorder: Option<RecorderBackend>,
    ffmpeg: Option<PathBuf>,
}

#[derive(Default)]
struct ProbeCell {
    done: bool,
    caps: BackendCaps,
}

static BACKEND_PROBE: OnceLock<Arc<Mutex<ProbeCell>>> = OnceLock::new();
static GLOBAL_MANAGER: OnceLock<Mutex<RecordingManager>> = OnceLock::new();

fn unavailable_reason() -> &'static str {
    i18n::t!("Recording backend unavailable on this device")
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
        let recorder = find_executable_in_path("wf-recorder")
            .map(RecorderBackend::WfRecorder)
            .or_else(|| {
                find_executable_in_path("gst-launch-1.0").map(RecorderBackend::PipeWireGStreamer)
            });
        let ffmpeg = find_executable_in_path("ffmpeg");
        BackendCaps { recorder, ffmpeg }
    }
    #[cfg(not(target_os = "linux"))]
    {
        BackendCaps::default()
    }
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

/// Verify that `target` lives strictly within `root` without crossing symlinks
/// or `..` components.
pub(crate) fn validate_clip_within_root(root: &Path, target: &Path) -> Result<PathBuf, &'static str> {
    if !root.is_absolute() || !target.is_absolute() {
        return Err("Paths must be absolute");
    }
    let rel = target
        .strip_prefix(root)
        .map_err(|_| "Clip path escapes allowed recordings root")?;
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur).map_err(|_| "Clip file not found")?;
                if meta.file_type().is_symlink() {
                    return Err("Symlink traversal rejected");
                }
            }
            _ => return Err("Clip path escapes allowed recordings root"),
        }
    }
    validate_clip_source_no_symlinks(&cur)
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
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            pruned += 1;
        }
    }
    Ok(pruned)
}

/// Prune oldest rolling ring-buffer segments so at most `max_segments` remain.
pub(crate) fn prune_ring_segments(ring_dir: &Path, max_segments: usize) -> io::Result<usize> {
    if !ring_dir.exists() {
        return Ok(0);
    }
    let mut segments: Vec<(SystemTime, std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in fs::read_dir(ring_dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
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
        if fs::remove_file(&path).is_ok() {
            pruned += 1;
        }
    }
    Ok(pruned)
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

/// Steam Game Recording manager owning config persistence, capture lifecycle,
/// local disk quota enforcement, and local clip trimming.
pub(crate) struct RecordingManager {
    config: RecordingConfig,
    config_path: Option<PathBuf>,
    recordings_dir: Option<PathBuf>,
    state: RecordingState,
    active_output: Option<PathBuf>,
    backend_override: Option<BackendCaps>,
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
}

impl Default for RecordingManager {
    fn default() -> Self {
        Self::load_or_default()
    }
}

impl RecordingManager {
    /// Access the process-wide shared [`RecordingManager`] (poison-safe).
    pub(crate) fn global() -> &'static Mutex<RecordingManager> {
        GLOBAL_MANAGER.get_or_init(|| Mutex::new(Self::load_or_default()))
    }

    /// Load persisted config from `$XDG_CONFIG_HOME/aurora/recording.json` (or
    /// defaults) and warm off-thread backend detection without stalling UI frames.
    pub(crate) fn load_or_default() -> Self {
        warm_backend_probe();
        let config_path = default_config_path();
        let recordings_dir = default_recordings_dir();
        let config = config_path
            .as_deref()
            .map(load_config_from)
            .unwrap_or_default();
        let state = match cached_backend_caps() {
            Some(caps) if caps.recorder.is_none() => RecordingState::Unavailable {
                reason: unavailable_reason(),
            },
            _ => RecordingState::Idle,
        };
        Self {
            config,
            config_path,
            recordings_dir,
            state,
            active_output: None,
            backend_override: None,
            #[cfg(target_os = "linux")]
            child: None,
        }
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
                reason: unavailable_reason(),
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
            backend_override: Some(backend_override),
            #[cfg(target_os = "linux")]
            child: None,
        }
    }

    fn effective_caps(&self) -> BackendCaps {
        if let Some(ref caps) = self.backend_override {
            caps.clone()
        } else {
            resolve_backend_caps()
        }
    }

    /// Current local recordings directory (`$XDG_DATA_HOME/aurora/recordings`).
    pub(crate) fn recordings_dir(&self) -> Option<&Path> {
        self.recordings_dir.as_deref()
    }

    /// Return the active recording configuration.
    pub(crate) fn config(&self) -> &RecordingConfig {
        &self.config
    }

    /// Update and atomically persist the recording configuration (values clamped).
    pub(crate) fn update_config(&mut self, cfg: RecordingConfig) -> io::Result<()> {
        let clamped = cfg.clamped();
        if let Some(ref path) = self.config_path {
            save_config_to(path, &clamped)?;
        }
        self.config = clamped;
        Ok(())
    }

    /// Return the current recording lifecycle state.
    pub(crate) fn state(&self) -> &RecordingState {
        &self.state
    }

    /// Returns `true` while a manual or background capture is actively recording.
    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.state, RecordingState::Recording { .. })
    }

    /// Elapsed seconds for the current recording session (`0` when not recording).
    pub(crate) fn elapsed_secs(&self, now_unix_secs: u64) -> u64 {
        match self.state {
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
        if self.is_recording() {
            return Ok(());
        }
        let caps = self.effective_caps();
        let Some(recorder) = caps.recorder else {
            let reason = unavailable_reason();
            self.state = RecordingState::Unavailable { reason };
            return Err(reason);
        };

        #[cfg(target_os = "linux")]
        {
            let Some(ref dir) = self.recordings_dir else {
                let reason = unavailable_reason();
                self.state = RecordingState::Unavailable { reason };
                return Err(reason);
            };
            if ensure_safe_directory(dir).is_err() {
                return Err("Unable to access local recordings directory");
            }
            let _ = prune_storage_quota(dir, self.config.max_storage_bytes());

            let app_tag = app_id.unwrap_or(0);
            let out_path = dir.join(format!("aurora_clip_{app_tag}_{now_unix_secs}.mp4"));
            let child = spawn_linux_recorder(&recorder, &out_path, self.config.quality)?;
            self.child = Some(child);
            self.active_output = Some(out_path);
            self.state = RecordingState::Recording {
                started_unix_secs: now_unix_secs,
                app_id,
            };
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (recorder, app_id, now_unix_secs);
            let reason = unavailable_reason();
            self.state = RecordingState::Unavailable { reason };
            Err(reason)
        }
    }

    /// Gracefully stop the active recording (SIGINT finalization on Linux) and
    /// enforce the configured local storage quota.
    pub(crate) fn stop_and_save(&mut self) -> Result<Option<PathBuf>, &'static str> {
        if !self.is_recording() {
            return Ok(None);
        }
        self.state = RecordingState::Saving;

        #[cfg(target_os = "linux")]
        {
            if let Some(mut child) = self.child.take() {
                stop_child_gracefully(&mut child);
            }
            let output = self.active_output.take();
            if let Some(ref dir) = self.recordings_dir {
                let _ = prune_storage_quota(dir, self.config.max_storage_bytes());
            }
            self.state = RecordingState::Idle;
            if let Some(path) = output
                && let Ok(meta) = fs::symlink_metadata(&path)
                && !meta.file_type().is_symlink()
                && meta.is_file()
                && meta.len() > 0
            {
                return Ok(Some(path));
            }
            Ok(None)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.active_output = None;
            self.state = RecordingState::Idle;
            Ok(None)
        }
    }

    /// Save the most recent `duration_secs` from the local rolling ring buffer
    /// (or active recording) into `$XDG_DATA_HOME/aurora/recordings/`.
    pub(crate) fn save_recent_clip(
        &mut self,
        duration_secs: u32,
        app_id: Option<u32>,
    ) -> Result<PathBuf, &'static str> {
        let clamped_dur = duration_secs.clamp(1, 3600);
        let caps = self.effective_caps();
        let Some(ffmpeg) = caps.ffmpeg else {
            let reason = unavailable_reason();
            if caps.recorder.is_none() {
                self.state = RecordingState::Unavailable { reason };
            }
            return Err(reason);
        };
        let Some(ref dir) = self.recordings_dir else {
            return Err(unavailable_reason());
        };
        if ensure_safe_directory(dir).is_err() {
            return Err("Unable to access local recordings directory");
        }

        // Prefer the newest rolling ring segment in `.ring/`, falling back to
        // the most recently finalized clip if present.
        let ring_dir = dir.join(RING_SUBDIR_NAME);
        let _ = prune_ring_segments(&ring_dir, self.config.max_ring_segments());
        let source = newest_regular_clip_in(&ring_dir)
            .or_else(|| self.active_output.clone().filter(|p| p.is_file()))
            .ok_or_else(unavailable_reason)?;

        let ts = now_unix_secs();
        let app_tag = app_id.unwrap_or(0);
        let out_path = dir.join(format!("aurora_replay_{app_tag}_{ts}.mp4"));

        let status = std::process::Command::new(&ffmpeg)
            .args([
                "-y",
                "-sseof",
                &format!("-{clamped_dur}"),
                "-i",
            ])
            .arg(&source)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&out_path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|_| unavailable_reason())?;

        if !status.success() {
            let _ = fs::remove_file(&out_path);
            return Err("Failed to export recent clip");
        }
        let _ = prune_storage_quota(dir, self.config.max_storage_bytes());
        Ok(out_path)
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
            return Err(unavailable_reason());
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
        #[cfg(target_os = "linux")]
        if let Some(mut child) = self.child.take() {
            stop_child_gracefully(&mut child);
        }
    }
}

fn newest_regular_clip_in(dir: &Path) -> Option<PathBuf> {
    let dir_meta = fs::symlink_metadata(dir).ok()?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return None;
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !is_supported_clip_extension(&path) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

#[cfg(target_os = "linux")]
fn spawn_linux_recorder(
    recorder: &RecorderBackend,
    output: &Path,
    quality: RecordingQuality,
) -> Result<std::process::Child, &'static str> {
    let mut cmd = match recorder {
        RecorderBackend::WfRecorder(bin) => {
            let mut c = std::process::Command::new(bin);
            c.arg("-f")
                .arg(output)
                .args(["-c", "libx264", "-p", &format!("crf={}", quality.crf())]);
            c
        }
        RecorderBackend::PipeWireGStreamer(bin) => {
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
                "mp4mux",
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
}
