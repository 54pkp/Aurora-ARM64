//! Local media and screenshot manager engine for Steam Game Mode.
//!
//! Provides local-only media indexing, filtering, grouping, strict path-scoped
//! deletion/location (G17.04), and consent-gated sharing (G17.06). Local media
//! is never uploaded automatically (`local_only` defaults to `true`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum directory nesting depth when scanning screenshot roots.
const MAX_SCAN_DEPTH: usize = 6;

/// Supported screenshot file extensions (lowercase, without leading dot).
const SCREENSHOT_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

/// Supported video clip file extensions (lowercase, without leading dot).
const CLIP_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv"];

/// Kind of captured local media item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MediaKind {
    Screenshot,
    Clip,
}

fn default_local_only() -> bool {
    true
}

/// Metadata for a single locally stored screenshot or gameplay clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalMediaItem {
    pub id: String,
    pub app_id: Option<u32>,
    pub game_name: String,
    pub kind: MediaKind,
    pub file_path: PathBuf,
    pub thumbnail_path: Option<PathBuf>,
    pub captured_epoch_secs: u64,
    pub size_bytes: u64,
    /// Container-declared duration, rounded up to whole seconds; never inferred from bitrate.
    #[serde(default)]
    pub duration_secs: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub favorite: bool,
    /// Always `true` by default; zero automatic cloud upload.
    #[serde(default = "default_local_only")]
    pub local_only: bool,
}

impl Default for LocalMediaItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            app_id: None,
            game_name: String::new(),
            kind: MediaKind::Screenshot,
            file_path: PathBuf::new(),
            thumbnail_path: None,
            captured_epoch_secs: 0,
            size_bytes: 0,
            duration_secs: None,
            width: None,
            height: None,
            favorite: false,
            local_only: true,
        }
    }
}

impl LocalMediaItem {
    /// Construct a new local-only media item with `favorite = false` and
    /// `local_only = true`.
    pub fn new(
        id: impl Into<String>,
        app_id: Option<u32>,
        game_name: impl Into<String>,
        kind: MediaKind,
        file_path: PathBuf,
        captured_epoch_secs: u64,
        size_bytes: u64,
    ) -> Self {
        Self {
            id: id.into(),
            app_id,
            game_name: game_name.into(),
            kind,
            file_path,
            thumbnail_path: None,
            captured_epoch_secs,
            size_bytes,
            duration_secs: None,
            width: None,
            height: None,
            favorite: false,
            local_only: true,
        }
    }
}

/// Sort order for media gallery queries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MediaSortOrder {
    #[default]
    NewestFirst,
    OldestFirst,
    LargestFirst,
    ByGame,
}

/// Query filter and sort parameters for local media items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaFilter {
    pub app_id: Option<u32>,
    pub favorites_only: bool,
    pub kind: Option<MediaKind>,
    pub sort: MediaSortOrder,
}

impl MediaFilter {
    /// Test the same facets for borrowed directory entries and indexed media
    /// without allocating paths or cloning an entire gallery for every frame.
    pub fn accepts(&self, app_id: Option<u32>, kind: MediaKind, favorite: bool) -> bool {
        self.app_id.is_none_or(|wanted| app_id == Some(wanted))
            && self.kind.is_none_or(|wanted| kind == wanted)
            && (!self.favorites_only || favorite)
    }
}

/// Aggregated media counts and storage usage for a single game bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameMediaSummary {
    pub app_id: Option<u32>,
    pub game_name: String,
    pub total_count: usize,
    pub screenshot_count: usize,
    pub clip_count: usize,
    pub favorite_count: usize,
    pub total_bytes: u64,
    pub latest_captured_epoch_secs: u64,
}

/// User-initiated sharing actions for a local media item (G17.06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShareMediaAction {
    CopyFilePath,
    OpenContainingFolder,
    ExplicitUploadRequiresConsent { confirmed: bool },
}

/// Validated, side-effect-free result of preparing a share action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareMediaOutcome {
    /// Canonicalized local path ready to be copied to the clipboard.
    CopiedFilePath(String),
    /// Canonicalized parent directory ready to be opened in the file manager.
    ContainingFolder(PathBuf),
    /// Upload explicitly authorized by user consent for the validated path.
    UploadAuthorized { path: PathBuf },
}

/// Errors returned by local media validation, scanning, deletion, and sharing.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("no allowed media roots configured")]
    NoAllowedRoots,
    #[error("unsafe path traversal or invalid path component: {0}")]
    PathTraversal(PathBuf),
    #[error("symlink escapes allowed media roots: {0}")]
    SymlinkEscape(PathBuf),
    #[error("path is outside allowed media roots: {0}")]
    OutsideAllowedRoots(PathBuf),
    #[error("unsupported media file extension: {0}")]
    UnsupportedExtension(PathBuf),
    #[error("target is not a regular file: {0}")]
    NotAFile(PathBuf),
    #[error("target is not a directory: {0}")]
    NotADirectory(PathBuf),
    #[error("media path not found: {0}")]
    NotFound(PathBuf),
    #[error("explicit user consent is required before uploading local media")]
    UploadConsentRequired,
    #[error("io error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Filter and deterministically sort a slice of local media items.
pub fn query_media(items: &[LocalMediaItem], filter: &MediaFilter) -> Vec<LocalMediaItem> {
    let mut out: Vec<LocalMediaItem> = items
        .iter()
        .filter(|item| filter.accepts(item.app_id, item.kind, item.favorite))
        .cloned()
        .collect();

    match filter.sort {
        MediaSortOrder::NewestFirst => {
            out.sort_by(|a, b| {
                b.captured_epoch_secs
                    .cmp(&a.captured_epoch_secs)
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.file_path.cmp(&b.file_path))
            });
        }
        MediaSortOrder::OldestFirst => {
            out.sort_by(|a, b| {
                a.captured_epoch_secs
                    .cmp(&b.captured_epoch_secs)
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.file_path.cmp(&b.file_path))
            });
        }
        MediaSortOrder::LargestFirst => {
            out.sort_by(|a, b| {
                b.size_bytes
                    .cmp(&a.size_bytes)
                    .then_with(|| b.captured_epoch_secs.cmp(&a.captured_epoch_secs))
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.file_path.cmp(&b.file_path))
            });
        }
        MediaSortOrder::ByGame => {
            out.sort_by(|a, b| {
                a.game_name
                    .to_ascii_lowercase()
                    .cmp(&b.game_name.to_ascii_lowercase())
                    .then_with(|| a.game_name.cmp(&b.game_name))
                    .then_with(|| a.app_id.cmp(&b.app_id))
                    .then_with(|| b.captured_epoch_secs.cmp(&a.captured_epoch_secs))
                    .then_with(|| a.id.cmp(&b.id))
                    .then_with(|| a.file_path.cmp(&b.file_path))
            });
        }
    }

    out
}

/// Group local media items by game (`app_id` when present, otherwise case-folded
/// `game_name`) and return deterministic per-game summary counts.
pub fn group_by_game(items: &[LocalMediaItem]) -> Vec<GameMediaSummary> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum GroupKey {
        App(u32),
        Named(String),
    }

    let mut groups: BTreeMap<GroupKey, GameMediaSummary> = BTreeMap::new();

    for item in items {
        let key = match item.app_id {
            Some(id) => GroupKey::App(id),
            None => GroupKey::Named(item.game_name.to_ascii_lowercase()),
        };

        let entry = groups.entry(key).or_insert_with(|| GameMediaSummary {
            app_id: item.app_id,
            game_name: item.game_name.clone(),
            total_count: 0,
            screenshot_count: 0,
            clip_count: 0,
            favorite_count: 0,
            total_bytes: 0,
            latest_captured_epoch_secs: 0,
        });

        if entry.game_name.is_empty() && !item.game_name.is_empty() {
            entry.game_name = item.game_name.clone();
        }
        entry.total_count += 1;
        match item.kind {
            MediaKind::Screenshot => entry.screenshot_count += 1,
            MediaKind::Clip => entry.clip_count += 1,
        }
        if item.favorite {
            entry.favorite_count += 1;
        }
        entry.total_bytes = entry.total_bytes.saturating_add(item.size_bytes);
        if item.captured_epoch_secs > entry.latest_captured_epoch_secs {
            entry.latest_captured_epoch_secs = item.captured_epoch_secs;
        }
    }

    let mut summaries: Vec<GameMediaSummary> = groups.into_values().collect();
    summaries.sort_by(|a, b| {
        a.game_name
            .to_ascii_lowercase()
            .cmp(&b.game_name.to_ascii_lowercase())
            .then_with(|| a.game_name.cmp(&b.game_name))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    summaries
}

/// True when `path` has a supported screenshot extension (`.png`, `.jpg`, `.jpeg`, `.webp`).
pub fn is_screenshot_path(path: &Path) -> bool {
    extension_matches(path, SCREENSHOT_EXTENSIONS)
}

/// True when `path` is a non-hidden file with a supported video clip extension
/// (`.mp4`, `.webm`, `.mkv`).
pub fn is_clip_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.is_empty() || name.starts_with('.') {
        return false;
    }
    extension_matches(path, CLIP_EXTENSIONS)
}

/// Parse `(app_id, unix_secs)` from an Aurora recording filename:
/// - `aurora_clip_<app_id>_<unix_secs>[_...].{mp4,mkv,webm}`
/// - `aurora_replay_<app_id>_<unix_secs>[_...].{mp4,mkv,webm}`
///
/// Returns `app_id = None` when `<app_id>` is `0` (desktop/untagged capture).
pub fn parse_aurora_recording_filename(file_name: &str) -> Option<(Option<u32>, u64)> {
    let path = Path::new(file_name);
    if !is_clip_path(path) {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let rest = stem
        .strip_prefix("aurora_clip_")
        .or_else(|| stem.strip_prefix("aurora_replay_"))?;
    let mut parts = rest.split('_');
    let app_str = parts.next()?;
    let ts_str = parts.next()?;
    if app_str.is_empty()
        || !app_str.bytes().all(|b| b.is_ascii_digit())
        || ts_str.is_empty()
        || !ts_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let raw_app_id = app_str.parse::<u32>().ok()?;
    let ts_secs = ts_str.parse::<u64>().ok()?;
    let app_id = (raw_app_id > 0).then_some(raw_app_id);
    Some((app_id, ts_secs))
}

/// Return the optional game and explicit capture time for a local recording.
/// None/Some(0) selects all games, including untagged imports. A real game view
/// never inherits another game's recording or a desktop/untagged clip.
pub fn recording_in_scope(name: &std::ffi::OsStr, wanted: Option<u32>) -> Option<(Option<u32>, Option<u64>)> {
    // Same reserved publication names as the recording manager: even a
    // fully formed container under a stage name is not a saved clip.
    let path = Path::new(name);
    if path.file_name()? != name || !is_clip_path(path)
        || name.as_encoded_bytes().starts_with(b".")
    { return None; }
    let stem = path.file_stem()?.as_encoded_bytes();
    if [b".part".as_slice(), b".tmp".as_slice()].into_iter()
        .any(|suffix| stem.get(stem.len().saturating_sub(suffix.len())..)
            .is_some_and(|end| end.eq_ignore_ascii_case(suffix)))
    { return None; }
    let parsed = name.to_str().and_then(parse_aurora_recording_filename);
    let app = parsed.and_then(|(app, _)| app);
    if wanted.filter(|id| *id != 0).is_some_and(|id| app != Some(id)) { return None; }
    // An unrepresentable filename time is unknown, not a sort key. Keep
    // the parsed game so the caller can still use the file's modified time.
    let timestamp = parsed.map(|(_, time)| time).filter(|&time| {
        time != 0 && UNIX_EPOCH.checked_add(std::time::Duration::from_secs(time)).is_some()
    });
    Some((app, timestamp))
}

/// True when `path` has any supported media extension (screenshot or clip).
pub fn is_supported_media_path(path: &Path) -> bool {
    extension_matches(path, SCREENSHOT_EXTENSIONS) || extension_matches(path, CLIP_EXTENSIONS)
}

fn extension_matches(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| allowed.iter().any(|candidate| ext.eq_ignore_ascii_case(candidate)))
}

fn contains_traversal_or_invalid_component(path: &Path) -> bool {
    let raw = path.as_os_str().to_string_lossy();
    if raw.is_empty() || raw.contains('\0') || raw.chars().any(|c| c.is_control()) {
        return true;
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..") {
        return true;
    }
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn symlink_within_allowed_roots(roots: &[PathBuf], target: &Path) -> bool {
    for root in roots {
        if let Ok(rel) = target.strip_prefix(root) {
            let mut current = root.clone();
            for comp in rel.components() {
                current.push(comp.as_os_str());
                if let Ok(meta) = fs::symlink_metadata(&current) {
                    if crate::is_symlink_or_reparse(&meta) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Strictly validate that `target` is an existing regular media file inside one
/// of `allowed_roots`, blocking path traversal (`..`), symlinks or reparse
/// points (both escaping and in-root), and non-media extensions.
pub fn validate_scoped_media_path(
    allowed_roots: &[PathBuf],
    target: &Path,
) -> Result<PathBuf, MediaError> {
    if allowed_roots.is_empty() {
        return Err(MediaError::NoAllowedRoots);
    }

    if contains_traversal_or_invalid_component(target) {
        return Err(MediaError::PathTraversal(target.to_path_buf()));
    }

    let mut canonical_roots = Vec::new();
    for root in allowed_roots {
        if contains_traversal_or_invalid_component(root) {
            continue;
        }
        if let Ok(canon) = fs::canonicalize(root) {
            if canon.is_dir() {
                canonical_roots.push(canon);
            }
        }
    }
    if canonical_roots.is_empty() {
        return Err(MediaError::OutsideAllowedRoots(target.to_path_buf()));
    }

    let symlink_meta = fs::symlink_metadata(target).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            MediaError::NotFound(target.to_path_buf())
        } else {
            MediaError::Io {
                path: target.to_path_buf(),
                source,
            }
        }
    })?;

    let involves_symlink = crate::is_symlink_or_reparse(&symlink_meta)
        || symlink_within_allowed_roots(allowed_roots, target)
        || symlink_within_allowed_roots(&canonical_roots, target);

    if involves_symlink {
        return Err(MediaError::SymlinkEscape(target.to_path_buf()));
    }

    let canonical_target = match fs::canonicalize(target) {
        Ok(canon) => canon,
        Err(source) => {
            if source.kind() == std::io::ErrorKind::NotFound {
                return Err(MediaError::NotFound(target.to_path_buf()));
            }
            return Err(MediaError::Io {
                path: target.to_path_buf(),
                source,
            });
        }
    };

    let inside_allowed = canonical_roots
        .iter()
        .any(|root| canonical_target.starts_with(root) && canonical_target != *root);

    if !inside_allowed {
        return Err(MediaError::OutsideAllowedRoots(target.to_path_buf()));
    }

    let target_meta = fs::symlink_metadata(&canonical_target).map_err(|source| MediaError::Io {
        path: canonical_target.clone(),
        source,
    })?;
    if crate::is_symlink_or_reparse(&target_meta) {
        return Err(MediaError::SymlinkEscape(target.to_path_buf()));
    }
    if !target_meta.is_file() {
        return Err(MediaError::NotAFile(canonical_target));
    }

    if !is_supported_media_path(target) || !is_supported_media_path(&canonical_target) {
        return Err(MediaError::UnsupportedExtension(target.to_path_buf()));
    }

    Ok(canonical_target)
}

/// Safely delete a single media file after strict scope, symlink, and extension
/// validation. Returns the canonical path that was deleted.
pub fn delete_media_item(allowed_roots: &[PathBuf], target: &Path) -> Result<PathBuf, MediaError> {
    let validated = validate_scoped_media_path(allowed_roots, target)?;
    fs::remove_file(&validated).map_err(|source| MediaError::Io {
        path: validated.clone(),
        source,
    })?;
    Ok(validated)
}

/// Validate `target` and return its canonical parent directory for "Locate file"
/// / "Show on disk" actions (G17.04).
pub fn locate_media_parent_dir(
    allowed_roots: &[PathBuf],
    target: &Path,
) -> Result<PathBuf, MediaError> {
    let validated = validate_scoped_media_path(allowed_roots, target)?;
    let parent = validated
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| MediaError::OutsideAllowedRoots(validated.clone()))?;
    if !parent.is_dir() {
        return Err(MediaError::NotADirectory(parent));
    }
    Ok(parent)
}

/// Validate and prepare a user-initiated share action (G17.06).
///
/// `ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: false }` ALWAYS
/// fails with `Err(MediaError::UploadConsentRequired)`.
pub fn prepare_share_media(
    allowed_roots: &[PathBuf],
    target: &Path,
    action: ShareMediaAction,
) -> Result<ShareMediaOutcome, MediaError> {
    match action {
        ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: false } => {
            Err(MediaError::UploadConsentRequired)
        }
        ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: true } => {
            let validated = validate_scoped_media_path(allowed_roots, target)?;
            Ok(ShareMediaOutcome::UploadAuthorized { path: validated })
        }
        ShareMediaAction::CopyFilePath => {
            let validated = validate_scoped_media_path(allowed_roots, target)?;
            Ok(ShareMediaOutcome::CopiedFilePath(
                validated.to_string_lossy().into_owned(),
            ))
        }
        ShareMediaAction::OpenContainingFolder => {
            let parent = locate_media_parent_dir(allowed_roots, target)?;
            Ok(ShareMediaOutcome::ContainingFolder(parent))
        }
    }
}

/// Safely enumerate screenshot files (`.png`, `.jpg`, `.jpeg`, `.webp`) under
/// `root`, extracting capture timestamps from Steam/Aurora filename conventions
/// (`YYYYMMDDHHMMSS_1.jpg`) with file modification time fallback.
///
/// Symlinks and reparse points are skipped so directory scans cannot escape
/// `root` or loop infinitely. Every returned item has `local_only = true`.
pub fn scan_screenshot_dir(root: &Path) -> Result<Vec<LocalMediaItem>, MediaError> {
    if contains_traversal_or_invalid_component(root) {
        return Err(MediaError::PathTraversal(root.to_path_buf()));
    }
    let root_meta = fs::symlink_metadata(root).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            MediaError::NotFound(root.to_path_buf())
        } else {
            MediaError::Io {
                path: root.to_path_buf(),
                source,
            }
        }
    })?;
    if crate::is_symlink_or_reparse(&root_meta) {
        return Err(MediaError::SymlinkEscape(root.to_path_buf()));
    }
    if !root_meta.is_dir() {
        return Err(MediaError::NotADirectory(root.to_path_buf()));
    }

    let canonical_root = fs::canonicalize(root).map_err(|source| MediaError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    #[cfg(unix)]
    let mut visited_dirs: HashSet<(u64, u64)> = {
        use std::os::unix::fs::MetadataExt;
        let mut set = HashSet::new();
        set.insert((root_meta.dev(), root_meta.ino()));
        set
    };

    let mut items = Vec::new();
    scan_dir_recursive(
        &canonical_root,
        &canonical_root,
        0,
        #[cfg(unix)]
        &mut visited_dirs,
        &mut items,
    )?;

    items.sort_by(|a, b| {
        b.captured_epoch_secs
            .cmp(&a.captured_epoch_secs)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.file_path.cmp(&b.file_path))
    });
    Ok(items)
}

/// Read only bounded container metadata from an already-open regular file; no decoder,
/// subprocess or network access. Incomplete/live/unknown headers have no duration.
pub fn clip_duration_secs<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u32> {
    measured_clip_bounds(r).map(|(_, display)| display)
}

/// Last whole-second boundary for lossless cut controls. Unlike the display value,
/// 9.4 seconds must never authorize seeking to the tenth second.
pub fn clip_trim_limit_secs<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u32> {
    u32::try_from(clip_trim_limit_ms(r)? / 1000).ok()
}

/// Conservative presentation limit in whole milliseconds; never rounds a fractional
/// endpoint up. For a nonfragmented MP4 with one proven video track, the movie
/// header cannot extend that track's own presentation duration. The exporter
/// must still prove actual decoded video PTS coverage.
pub fn clip_trim_limit_ms<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u64> {
    measured_clip_bounds(r).map(|(limit, _)| limit)
}

/// Strict, bounded MP4 metadata check for our *newly produced* replay file.
/// A sole, nonfragmented video's own presentation/media clock must be
/// present; unlike generic imported-clip metadata, the movie/audio duration
/// alone cannot stand in for its video end. This is not decoder proof.
pub fn clip_mp4_video_limit_ms<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u64> {
    measured_clip_bounds_mode(r, true).map(|(limit, _)| limit)
}

// (last whole millisecond, display seconds rounded up) from one bounded metadata read.
fn measured_clip_bounds<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<(u64, u32)> {
    measured_clip_bounds_mode(r, false)
}

fn measured_clip_bounds_mode<R: std::io::Read + std::io::Seek>(
    r: &mut R, require_mp4_video: bool,
) -> Option<(u64, u32)> {
    use std::io::{Read, Seek, SeekFrom};
    fn bytes<const N: usize>(r: &mut impl Read) -> Option<[u8; N]> {
        let mut b = [0u8; N]; r.read_exact(&mut b).ok()?; Some(b)
    }
    fn bounds(ns: u128, sub_ns: bool) -> Option<(u64, u32)> {
        if ns == 0 && !sub_ns { return None; }
        let second = 1_000_000_000;
        let display = ns / second + u128::from(ns % second != 0 || sub_ns);
        Some((u64::try_from(ns / 1_000_000).ok()?, u32::try_from(display).ok()?))
    }
    // EBML Duration is a binary float in timecode ticks. Scale it as its exact
    // significand times a power of two; an f64 product could cross a millisecond boundary.
    fn ebml_bounds(ticks: f64, ns_per_tick: u64) -> Option<(u64, u32)> {
        if !ticks.is_finite() || ticks <= 0.0 || ns_per_tick == 0 { return None; }
        let bits = ticks.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32;
        let mant = (bits & ((1u64 << 52) - 1)) | if exp == 0 { 0 } else { 1u64 << 52 };
        let ns = u128::from(mant) * u128::from(ns_per_tick);
        let shift = exp.max(1) - 1023 - 52;
        if shift >= 0 {
            bounds(ns.checked_mul(1u128.checked_shl(shift as u32)?)?, false)
        } else if let Some(divisor) = 1u128.checked_shl(shift.unsigned_abs()) {
            bounds(ns / divisor, ns % divisor != 0)
        } else {
            bounds(0, true)
        }
    }
    fn mp4(r: &mut (impl Read + Seek), mut pos: u64, mut limit: u64) -> Option<(u64, u32)> {
        let mut in_movie = false;
        let mut movie = None;
        for _ in 0..256 {
            if in_movie && pos == limit { return movie; }
            if pos.checked_add(8)? > limit { return None; }
            r.seek(SeekFrom::Start(pos)).ok()?;
            let size = u32::from_be_bytes(bytes(r)?);
            let kind = bytes::<4>(r)?;
            let len = match size { 0 => limit - pos, 1 => u64::from_be_bytes(bytes(r)?), n => n as u64 };
            let payload = r.stream_position().ok()?;
            let end = pos.checked_add(len)?;
            if end < payload || end > limit { return None; }
            match (&kind, in_movie) {
                (b"moov", false) => { in_movie = true; limit = end; pos = payload; }
                (b"mvhd", true) => {
                    if movie.is_some() { return None; }
                    let version = bytes::<1>(r)?[0];
                    let (offset, count) = match version { 0 => (12, 4), 1 => (20, 8), _ => return None };
                    if payload.checked_add(offset + 4 + count)? > end { return None; }
                    r.seek(SeekFrom::Start(payload + offset)).ok()?;
                    let scale = u32::from_be_bytes(bytes(r)?) as u64;
                    let ticks = if count == 4 {
                        let n = u32::from_be_bytes(bytes(r)?);
                        if n == u32::MAX { return None; } u64::from(n)
                    } else {
                        let n = u64::from_be_bytes(bytes(r)?);
                        if n == u64::MAX { return None; } n
                    };
                    if scale == 0 || ticks == 0 { return None; }
                    let ns_ticks = u128::from(ticks) * 1_000_000_000;
                    let scale = u128::from(scale);
                    movie = Some(bounds(ns_ticks / scale, ns_ticks % scale != 0)?);
                    pos = end;
                }
                _ => pos = end,
            }
        }
        // Even when the final permitted header ends exactly at moov's end,
        // a previously seen mvhd is usable only after the complete walk.
        if in_movie && pos == limit { movie } else { None }
    }
    // A movie-level duration may be the maximum of video and a longer audio
    // track. tkhd duration is in the movie timescale (presentation timeline).
    // The native MP4 decoder uses the video's mdhd duration/timescale, so
    // convert each separately and cap at both when known; an edit list cannot
    // extend the admitted interval past the decoder endpoint. Restrict these
    // bounds only for exactly one video track, no mvex, and a complete bounded
    // walk. This is still not proof of decoded PTS coverage.
    fn mp4_video_bounds(r: &mut (impl Read + Seek), limit: u64) -> Option<(u64, u32)> {
        fn header(r: &mut (impl Read + Seek), pos: u64, limit: u64, budget: &mut usize)
            -> Option<([u8; 4], u64, u64)>
        {
            *budget = budget.checked_sub(1)?;
            if pos.checked_add(8)? > limit { return None; }
            r.seek(SeekFrom::Start(pos)).ok()?;
            let size = u32::from_be_bytes(bytes(r)?);
            let kind = bytes::<4>(r)?;
            let len = match size {
                0 => limit.checked_sub(pos)?,
                1 => u64::from_be_bytes(bytes(r)?),
                n => u64::from(n),
            };
            let payload = r.stream_position().ok()?;
            let end = pos.checked_add(len)?;
            if end < payload || end > limit || end <= pos { return None; }
            Some((kind, payload, end))
        }
        fn movie_scale(r: &mut (impl Read + Seek), payload: u64, end: u64) -> Option<u32> {
            if payload >= end { return None; }
            r.seek(SeekFrom::Start(payload)).ok()?;
            let offset = match bytes::<1>(r)?[0] {0 => 12, 1 => 20, _ => return None};
            if payload.checked_add(offset + 4)? > end { return None; }
            r.seek(SeekFrom::Start(payload + offset)).ok()?;
            let scale = u32::from_be_bytes(bytes(r)?);
            (scale != 0).then_some(scale)
        }
        fn track_ticks(r: &mut (impl Read + Seek), payload: u64, end: u64) -> Option<u64> {
            if payload >= end { return None; }
            r.seek(SeekFrom::Start(payload)).ok()?;
            let (offset, count) = match bytes::<1>(r)?[0] {
                0 => (20, 4), 1 => (28, 8), _ => return None,
            };
            if payload.checked_add(offset + count)? > end { return None; }
            r.seek(SeekFrom::Start(payload + offset)).ok()?;
            let duration = if count == 4 {
                let v = u32::from_be_bytes(bytes(r)?);
                if v == u32::MAX { return None; }
                u64::from(v)
            } else {
                let v = u64::from_be_bytes(bytes(r)?);
                if v == u64::MAX { return None; }
                v
            };
            (duration != 0).then_some(duration)
        }
        fn media_bounds(r: &mut (impl Read + Seek), payload: u64, end: u64) -> Option<(u64, u32)> {
            if payload >= end { return None; }
            r.seek(SeekFrom::Start(payload)).ok()?;
            let (offset, count) = match bytes::<1>(r)?[0] {
                0 => (12, 4), 1 => (20, 8), _ => return None,
            };
            if payload.checked_add(offset + 4 + count)? > end { return None; }
            r.seek(SeekFrom::Start(payload + offset)).ok()?;
            let scale = u32::from_be_bytes(bytes(r)?);
            if scale == 0 { return None; }
            let ticks = if count == 4 {
                let v = u32::from_be_bytes(bytes(r)?);
                if v == u32::MAX { return None; }
                u64::from(v)
            } else {
                let v = u64::from_be_bytes(bytes(r)?);
                if v == u64::MAX { return None; }
                v
            };
            if ticks == 0 { return None; }
            let ns_ticks = u128::from(ticks) * 1_000_000_000;
            let scale = u128::from(scale);
            bounds(ns_ticks / scale, ns_ticks % scale != 0)
        }
        fn track(r: &mut (impl Read + Seek), mut pos: u64, limit: u64, budget: &mut usize)
            -> Option<([u8; 4], Option<u64>, Option<(u64, u32)>)>
        {
            let mut handler = None;
            let mut ticks = None;
            let mut media = None;
            let mut seen_tkhd = false;
            let mut seen_mdia = false;
            let mut seen_mdhd = false;
            while pos < limit {
                let (kind, payload, end) = header(r, pos, limit, budget)?;
                match &kind {
                    b"tkhd" => {
                        if seen_tkhd { return None; }
                        seen_tkhd = true;
                        ticks = track_ticks(r, payload, end);
                    }
                    b"mdia" => {
                        if seen_mdia { return None; }
                        seen_mdia = true;
                        let mut child = payload;
                        while child < end {
                            let (tag, data, child_end) = header(r, child, end, budget)?;
                            if &tag == b"hdlr" {
                                if handler.is_some() || data.checked_add(12)? > child_end { return None; }
                                r.seek(SeekFrom::Start(data + 8)).ok()?;
                                handler = Some(bytes::<4>(r)?);
                            } else if &tag == b"mdhd" {
                                if seen_mdhd { return None; }
                                seen_mdhd = true;
                                media = media_bounds(r, data, child_end);
                            }
                            child = child_end;
                        }
                    }
                    _ => {}
                }
                pos = end;
            }
            Some((handler?, ticks, media))
        }
        let mut budget = 256usize;
        let mut pos = 0u64;
        let (mut pos, movie_end) = loop {
            if pos >= limit { return None; }
            let (tag, data, end) = header(r, pos, limit, &mut budget)?;
            if &tag == b"moov" { break (data, end); }
            pos = end;
        };
        let mut scale = None;
        let mut video_count = 0usize;
        let mut video_ticks = None;
        let mut video_media = None;
        while pos < movie_end {
            let (tag, data, end) = header(r, pos, movie_end, &mut budget)?;
            match &tag {
                b"mvhd" => {
                    if scale.is_some() { return None; }
                    scale = Some(movie_scale(r, data, end)?);
                }
                b"mvex" => return None, // fragment header may not cover final duration
                b"trak" => {
                    let (handler, ticks, media) = track(r, data, end, &mut budget)?;
                    if &handler == b"vide" {
                        video_count += 1;
                        video_ticks = ticks;
                        video_media = media;
                    }
                }
                _ => {}
            }
            pos = end;
        }
        if video_count != 1 { return None; }
        let scale = u128::from(scale?);
        let presentation = video_ticks.and_then(|ticks| {
            let ns_ticks = u128::from(ticks) * 1_000_000_000;
            bounds(ns_ticks / scale, ns_ticks % scale != 0)
        });
        match (presentation, video_media) {
            (Some(p), Some(m)) => Some((p.0.min(m.0), p.1.min(m.1))),
            (Some(p), None) => Some(p),
            (None, Some(m)) => Some(m),
            (None, None) => None,
        }
    }

    fn vint(r: &mut impl Read, id: bool) -> Option<(u64, bool)> {
        let first = bytes::<1>(r)?[0];
        let n = first.leading_zeros() as usize + 1;
        if n > if id { 4 } else { 8 } { return None; }
        let mut value = u64::from(if id { first } else { first & !(1 << (8 - n)) });
        for _ in 1..n { value = (value << 8) | u64::from(bytes::<1>(r)?[0]); }
        Some((value, !id && value == (1u64 << (7 * n)) - 1))
    }
    fn ebml(r: &mut (impl Read + Seek), mut limit: u64) -> Option<(u64, u32)> {
        let (mut level, mut scale, mut duration) = (0, None, None);
        let mut pos = 0u64;
        for _ in 0..256 {
            if pos >= limit { break; }
            r.seek(SeekFrom::Start(pos)).ok()?;
            let (tag, _) = vint(r, true)?;
            let (len, unknown) = vint(r, false)?;
            let payload = r.stream_position().ok()?;
            let end = if unknown && tag == 0x18538067 { limit } else {
                if unknown { return None; } payload.checked_add(len)?
            };
            if end > limit || payload > end { return None; }
            match (level, tag) {
                (0, 0x18538067) | (1, 0x1549A966) => { level += 1; pos = payload; limit = end; }
                (2, 0x2AD7B1) => {
                    if scale.is_some() || !(1..=8).contains(&len) { return None; }
                    let mut raw = [0u8; 8];
                    r.read_exact(&mut raw[(8-len) as usize..]).ok()?;
                    scale = Some(u64::from_be_bytes(raw));
                    pos = end;
                }
                (2, 0x4489) => {
                    if duration.is_some() { return None; }
                    duration = Some(match len {
                        4 => f32::from_be_bytes(bytes(r)?) as f64,
                        8 => f64::from_be_bytes(bytes(r)?),
                        _ => return None,
                    });
                    pos = end;
                }
                _ => pos = end,
            }
        }
        // The bounded walk must have consumed the complete Info element. A
        // duration seen before the budget expires is not a unique declaration,
        // and an unseen scale must not be mistaken for the specified default.
        if level != 2 || pos != limit { return None; }
        let scale = scale.unwrap_or(1_000_000);
        // Match the native Matroska reader's supported TimecodeScale range.
        if !(1_000..=1_000_000_000).contains(&scale) { return None; }
        ebml_bounds(duration?, scale)
    }

    let len = r.seek(SeekFrom::End(0)).ok()?;
    r.seek(SeekFrom::Start(0)).ok()?;
    if bytes::<4>(r)? == [0x1a, 0x45, 0xdf, 0xa3] {
        if require_mp4_video { None } else { ebml(r, len) }
    } else {
        let movie = mp4(r, 0, len)?;
        let video = mp4_video_bounds(r, len);
        if require_mp4_video && video.is_none() { return None; }
        Some(video.map_or(movie, |video| (movie.0.min(video.0), movie.1.min(video.1))))
    }
}

/// A bounded, read-only structural test, not a decoder. Refuse header-only/truncated
/// cuts and standalone DASH media segments. ISO-BMFF additionally needs an indexed
/// media track or initialized sample-bearing fragment, not just movie timing and mdat.
/// A self-contained fragmented MP4 or MKV/WebM can carry payload without a known duration.
pub fn clip_has_media_payload<R: std::io::Read + std::io::Seek>(r: &mut R) -> bool {
    use std::io::SeekFrom;
    fn inspect<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<bool> {
        fn word(r: &mut impl std::io::Read, n: usize) -> Option<u64> {
            let mut b = [0; 8]; r.read_exact(&mut b[8-n..]).ok()?; Some(u64::from_be_bytes(b))
        }
        fn vint(r: &mut impl std::io::Read, tag: bool) -> Option<(u64, bool)> {
            let b = word(r, 1)? as u8;
            let n = b.leading_zeros() as usize + 1;
            if n > if tag { 4 } else { 8 } { return None; }
            let mut value = u64::from(if tag { b } else { b & !(1 << (8-n)) });
            for _ in 1..n { value = (value << 8) | word(r, 1)?; }
            Some((value, !tag && value == (1u64 << (7*n)) - 1))
        }
        // Check the complete outer EBML element bounds, including siblings
        // after the first payload. Known later clusters can be skipped by
        // their bounded lengths; unknown-sized clusters require a bounded
        // child walk until a segment-level sibling or EOF. This is not a
        // decoder and never reads the encoded sample body.
        fn ebml_payload(r: &mut (impl std::io::Read + std::io::Seek), file_end: u64) -> Option<bool> {
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum Level { Root, Segment, Cluster, BlockGroup }
            #[derive(Clone, Copy)]
            struct Frame { level: Level, end: u64, indefinite: bool }
            let segment_child = |tag| matches!(tag,
                0x114d9b74 | 0x1549a966 | 0x1654ae6b | 0x1f43b675 |
                0x1c53bb6b | 0x1941a469 | 0x1043a770 | 0x1254c367);
            let mut frames = vec![Frame { level: Level::Root, end: file_end, indefinite: false }];
            let (mut pos, mut header_seen, mut segment_seen, mut payload_seen) = (0u64, false, false, false);
            for _ in 0..4096 {
                while frames.len() > 1 && pos == frames.last()?.end { frames.pop(); }
                let parent = *frames.last()?;
                if pos == file_end { return Some(header_seen && segment_seen && payload_seen); }
                if pos > parent.end { return None; }
                r.seek(SeekFrom::Start(pos)).ok()?;
                let (tag, _) = vint(r, true)?;
                let (size, indefinite) = vint(r, false)?;
                let payload = r.stream_position().ok()?;
                if payload > parent.end { return None; }
                if parent.level == Level::Cluster && parent.indefinite && segment_child(tag) {
                    // The next recognized segment child closes an indefinite
                    // cluster without consuming that sibling's header.
                    frames.pop();
                    continue;
                }
                let nested = match (parent.level, tag) {
                    (Level::Root, 0x18538067) if header_seen && !segment_seen => {
                        segment_seen = true; Some(Level::Segment)
                    }
                    (Level::Root, 0x18538067) => return None,
                    (Level::Segment, 0x1f43b675) => Some(Level::Cluster),
                    (Level::Cluster, 0xa0) => Some(Level::BlockGroup),
                    _ => None,
                };
                let end = if indefinite {
                    if !matches!(nested, Some(Level::Segment | Level::Cluster)) { return None; }
                    parent.end
                } else { payload.checked_add(size)? };
                if payload > end || end > parent.end || end <= pos { return None; }
                if parent.level == Level::Root && tag == 0x1a45dfa3 {
                    if indefinite || header_seen || segment_seen { return None; }
                    header_seen = true;
                }
                if let Some(level) = nested {
                    // After one verified block, a later finite cluster's
                    // complete declared extent is enough for this metadata
                    // gate; avoid walking every sample of a huge recording.
                    if level == Level::Cluster && payload_seen && !indefinite {
                        pos = end;
                    } else {
                        frames.push(Frame { level, end, indefinite });
                        pos = payload;
                    }
                } else {
                    if matches!((parent.level, tag), (Level::Cluster, 0xa3) | (Level::BlockGroup, 0xa1)) {
                        // Require nonzero track VINT, signed timecode, flags,
                        // and at least one sample byte inside that block.
                        if size <= 4 { return None; }
                        let first = word(r, 1)? as u8;
                        let track_len = first.leading_zeros() as usize + 1;
                        if track_len > 8 || track_len as u64 + 3 >= size { return None; }
                        let mut track = u64::from(first & !(1 << (8 - track_len)));
                        for _ in 1..track_len { track = (track << 8) | word(r, 1)?; }
                        if track == 0 { return None; }
                        payload_seen = true;
                    }
                    pos = end;
                }
            }
            None // no complete bounded outer witness
        }
        fn mp4_box(r: &mut (impl std::io::Read + std::io::Seek), pos: u64, limit: u64)
            -> Option<(u64, u64, u64)>
        {
            r.seek(SeekFrom::Start(pos)).ok()?;
            let n = word(r, 4)?;
            let tag = word(r, 4)?;
            let size = match n { 0 => limit.checked_sub(pos)?, 1 => word(r, 8)?, _ => n };
            let end = pos.checked_add(size)?;
            let payload = r.stream_position().ok()?;
            (payload <= end && end <= limit).then_some((tag, payload, end))
        }
        type BoxSpan = (u64, u64, u64); // kind, payload, end
        fn tag(name: &[u8; 4]) -> u64 { u64::from(u32::from_be_bytes(*name)) }
        fn children(r: &mut (impl std::io::Read + std::io::Seek), mut pos: u64, end: u64)
            -> Option<Vec<BoxSpan>>
        {
            let mut boxes = Vec::new();
            for _ in 0..256 {
                if pos == end { return Some(boxes); }
                let span = mp4_box(r, pos, end)?;
                pos = span.2;
                boxes.push(span);
            }
            None
        }
        fn one(boxes: &[BoxSpan], name: &[u8; 4]) -> Option<BoxSpan> {
            let mut it = boxes.iter().copied().filter(|x| x.0 == tag(name));
            let first = it.next()?;
            it.next().is_none().then_some(first)
        }
        fn field(r: &mut (impl std::io::Read + std::io::Seek), span: BoxSpan, offset: u64, n: usize)
            -> Option<u64>
        {
            let pos = span.1.checked_add(offset)?;
            if pos.checked_add(n as u64)? > span.2 { return None; }
            r.seek(SeekFrom::Start(pos)).ok()?;
            word(r, n)
        }
        fn entries(r: &mut (impl std::io::Read + std::io::Seek), span: BoxSpan, width: u64)
            -> Option<u64>
        {
            if field(r, span, 0, 1)? != 0 { return None; }
            let count = field(r, span, 4, 4)?;
            (8u64.checked_add(count.checked_mul(width)?)? <= span.2 - span.1).then_some(count)
        }
        fn descriptor_entries(
            r: &mut (impl std::io::Read + std::io::Seek), span: BoxSpan, min_body: u64,
        ) -> Option<u64>
        {
            let count = entries(r, span, 0)?;
            let items = children(r, span.1 + 8, span.2)?;
            (count > 0 && count == items.len() as u64 &&
                items.iter().all(|x| x.2 - x.1 >= min_body)).then_some(count)
        }

        // Bound work on large recordings: constant-size tables plus at most the first
        // 16 explicit sample sizes; full sample-to-chunk reconstruction is a decoder concern.
        struct Samples { count: u64, known_bytes: u64, first_size: u64 }
        fn sample_sizes(
            r: &mut (impl std::io::Read + std::io::Seek), boxes: &[BoxSpan],
        ) -> Option<Samples>
        {
            let ordinary = one(boxes, b"stsz");
            let compact = one(boxes, b"stz2");
            let (span, packed, constant, count, bits) = match (ordinary, compact) {
                (Some(s), None) => (s, false, field(r, s, 4, 4)?, field(r, s, 8, 4)?, 32),
                (None, Some(s)) => {
                    let bits = field(r, s, 7, 1)?;
                    if !matches!(bits, 4 | 8 | 16) { return None; }
                    (s, true, 0, field(r, s, 8, 4)?, bits)
                }
                _ => return None,
            };
            if field(r, span, 0, 1)? != 0 { return None; }
            if !packed && constant != 0 {
                return Some(Samples { count, known_bytes: constant.checked_mul(count)?, first_size: constant });
            }
            if 12u64.checked_add(count.checked_mul(bits)?.div_ceil(8))? > span.2 - span.1 {
                return None;
            }
            let (mut known_bytes, mut first_size) = (0u64, 0);
            for i in 0..count.min(16) {
                let size = if bits == 4 {
                    let byte = field(r, span, 12 + i / 2, 1)?;
                    if i % 2 == 0 { byte >> 4 } else { byte & 15 }
                } else {
                    field(r, span, 12 + i * (bits / 8), (bits / 8) as usize)?
                };
                if i == 0 { first_size = size; }
                known_bytes = known_bytes.checked_add(size)?;
            }
            Some(Samples { count, known_bytes, first_size })
        }

        struct Track { id: u64, samples: Samples, chunk: Option<u64> }
        fn media_track(
            r: &mut (impl std::io::Read + std::io::Seek), span: BoxSpan,
        ) -> Option<Track>
        {
            let trak = children(r, span.1, span.2)?;
            let tkhd = one(&trak, b"tkhd")?;
            let id_offset = match field(r, tkhd, 0, 1)? {
                0 if tkhd.2 - tkhd.1 >= 84 => 12,
                1 if tkhd.2 - tkhd.1 >= 96 => 20,
                _ => return None,
            };
            let id = field(r, tkhd, id_offset, 4)?;
            if id == 0 { return None; }
            let mdia = one(&trak, b"mdia")?;
            let mdia = children(r, mdia.1, mdia.2)?;
            let mdhd = one(&mdia, b"mdhd")?;
            let scale_offset = match field(r, mdhd, 0, 1)? {
                0 if mdhd.2 - mdhd.1 >= 24 => 12,
                1 if mdhd.2 - mdhd.1 >= 36 => 20,
                _ => return None,
            };
            if field(r, mdhd, scale_offset, 4)? == 0 { return None; }
            let hdlr = one(&mdia, b"hdlr")?;
            if hdlr.2 - hdlr.1 < 24 || field(r, hdlr, 0, 1)? != 0 { return None; }
            let handler = field(r, hdlr, 8, 4)?;
            if ![tag(b"vide"), tag(b"soun"), tag(b"auxv")].contains(&handler) { return None; }
            let minf = one(&mdia, b"minf")?;
            let minf = children(r, minf.1, minf.2)?;
            let dinf = one(&minf, b"dinf")?;
            let dinf = children(r, dinf.1, dinf.2)?;
            descriptor_entries(r, one(&dinf, b"dref")?, 4)?;
            let stbl = one(&minf, b"stbl")?;
            let stbl = children(r, stbl.1, stbl.2)?;
            let descriptions = descriptor_entries(r, one(&stbl, b"stsd")?, 8)?;
            let stts = one(&stbl, b"stts")?;
            let stsc = one(&stbl, b"stsc")?;
            let times = entries(r, stts, 8)?;
            let mappings = entries(r, stsc, 12)?;
            let samples = sample_sizes(r, &stbl)?;
            let (offsets, width) = match (one(&stbl, b"stco"), one(&stbl, b"co64")) {
                (Some(s), None) => (s, 4),
                (None, Some(s)) => (s, 8),
                _ => return None,
            };
            let chunks = entries(r, offsets, width)?;
            let chunk = if samples.count == 0 {
                // An initialization track for fragmented MP4 has empty sample tables.
                if times != 0 || mappings != 0 || chunks != 0 { return None; }
                None
            } else {
                if times == 0 || mappings == 0 || chunks == 0 { return None; }
                let timed = field(r, stts, 8, 4)?;
                let per_chunk = field(r, stsc, 12, 4)?;
                let description = field(r, stsc, 16, 4)?;
                if timed == 0 || timed > samples.count || field(r, stsc, 8, 4)? != 1 ||
                    per_chunk == 0 || per_chunk > samples.count || description == 0 || description > descriptions
                { return None; }
                Some(field(r, offsets, 8, width as usize)?)
            };
            Some(Track { id, samples, chunk })
        }
        struct Movie { tracks: Vec<Track>, defaults: Vec<(u64, u64)> }
        fn movie_header(r: &mut (impl std::io::Read + std::io::Seek), pos: u64, limit: u64)
            -> Option<Movie>
        {
            let boxes = children(r, pos, limit)?;
            let mvhd = one(&boxes, b"mvhd")?;
            let offset = match field(r, mvhd, 0, 1)? {
                0 if mvhd.2 - mvhd.1 >= 100 => 12,
                1 if mvhd.2 - mvhd.1 >= 112 => 20,
                _ => return None,
            };
            if field(r, mvhd, offset, 4)? == 0 { return None; }
            let tracks: Vec<Track> = boxes.iter().copied().filter(|x| x.0 == tag(b"trak"))
                .filter_map(|span| media_track(r, span)).collect();
            if tracks.is_empty() { return None; }
            let mut defaults = Vec::new();
            if let Some(mvex) = one(&boxes, b"mvex") {
                for trex in children(r, mvex.1, mvex.2)?.into_iter().filter(|x| x.0 == tag(b"trex")) {
                    if trex.2 - trex.1 < 24 || field(r, trex, 0, 1)? != 0 { return None; }
                    defaults.push((field(r, trex, 4, 4)?, field(r, trex, 16, 4)?));
                }
            }
            Some(Movie { tracks, defaults })
        }
        fn fragment_has_samples(
            r: &mut (impl std::io::Read + std::io::Seek), span: BoxSpan, movie: &Movie,
            media_bytes: u64,
        ) -> Option<bool>
        {
            let boxes = children(r, span.1, span.2)?;
            let mfhd = one(&boxes, b"mfhd")?;
            if mfhd.2 - mfhd.1 < 8 || field(r, mfhd, 0, 1)? != 0 { return None; }
            for traf in boxes.into_iter().filter(|x| x.0 == tag(b"traf")) {
                let traf = children(r, traf.1, traf.2)?;
                let tfhd = one(&traf, b"tfhd")?;
                let flags = field(r, tfhd, 0, 4)?;
                if flags >> 24 != 0 { return None; }
                let id = field(r, tfhd, 4, 4)?;
                if !movie.tracks.iter().any(|track| track.id == id) { continue; }
                let Some((_, default)) = movie.defaults.iter().find(|(track, _)| *track == id) else { continue; };
                let mut offset = 8 + if flags & 1 != 0 { 8 } else { 0 }
                    + if flags & 2 != 0 { 4 } else { 0 } + if flags & 8 != 0 { 4 } else { 0 };
                let default = if flags & 0x10 != 0 {
                    let size = field(r, tfhd, offset, 4)?;
                    offset += 4;
                    size
                } else { *default };
                if flags & 0x20 != 0 { offset += 4; }
                if offset > tfhd.2 - tfhd.1 { return None; }
                if flags & 0x010000 != 0 { continue; } // duration-is-empty
                for trun in traf.into_iter().filter(|x| x.0 == tag(b"trun")) {
                    let flags = field(r, trun, 0, 4)?;
                    if flags >> 24 > 1 { return None; }
                    let count = field(r, trun, 4, 4)?;
                    let at = 8 + if flags & 1 != 0 { 4 } else { 0 }
                        + if flags & 4 != 0 { 4 } else { 0 };
                    let per = u64::from((flags & 0xf00).count_ones()) * 4;
                    if at + per.checked_mul(count)? > trun.2 - trun.1 { return None; }
                    if count == 0 { continue; }
                    let known = if flags & 0x200 != 0 {
                        let size_at = at + if flags & 0x100 != 0 { 4 } else { 0 };
                        let mut sum = 0u64;
                        for index in 0..count.min(16) {
                            sum = sum.checked_add(field(r, trun, size_at + index * per, 4)?)?;
                        }
                        sum
                    } else { default.checked_mul(count)? };
                    if known > 0 && known <= media_bytes { return Some(true); }
                }
            }
            Some(false)
        }
        let limit = r.seek(SeekFrom::End(0)).ok()?;
        r.seek(SeekFrom::Start(0)).ok()?;
        if word(r, 4)? == 0x1a45dfa3 { return ebml_payload(r, limit); }
        let (mut pos, mut brand) = (0u64, false);
        let mut movie = None;
        let mut media = Vec::new();
        let mut fragments = Vec::new();
        for _ in 0..4096 {
            if pos == limit {
                if !brand { return Some(false); }
                let movie: Movie = movie?;
                let media_bytes = media.iter().try_fold(0u64, |sum, &(start, end)| sum.checked_add(end - start))?;
                if media_bytes == 0 { return Some(false); }
                if movie.tracks.iter().any(|track| {
                    let sample = &track.samples;
                    track.chunk.is_some_and(|offset| {
                        (sample.known_bytes > 0 || sample.count > 16) &&
                        sample.known_bytes <= media_bytes && media.iter().any(|&(start, end)| {
                            offset >= start && offset < end &&
                                offset.checked_add(sample.first_size).is_some_and(|last| last <= end)
                        })
                    })
                }) { return Some(true); }
                for fragment in fragments {
                    if fragment_has_samples(r, fragment, &movie, media_bytes)? { return Some(true); }
                }
                return Some(false);
            }
            let (kind, payload, end) = mp4_box(r, pos, limit)?;
            match u32::try_from(kind).ok()?.to_be_bytes() {
                tag if tag == *b"ftyp" => {
                    if brand || end - payload < 8 || (end - payload) % 4 != 0 { return None; }
                    brand = true;
                }
                tag if tag == *b"moov" => {
                    if movie.is_some() { return None; }
                    movie = Some(movie_header(r, payload, end)?);
                }
                tag if tag == *b"mdat" && end > payload => media.push((payload, end)),
                tag if tag == *b"moof" => fragments.push((kind, payload, end)),
                _ => {}
            }
            pos = end;
        }
        None
    }
    inspect(r) == Some(true)
}

/// Shared by the Linux gallery writer and the Unix recording index. Never
/// reuse a five-part name: it cannot distinguish edits with a restored mtime.
#[cfg(unix)]
pub fn recording_thumbnail_cache_key(
    dev: u64, ino: u64, len: u64, modified: (i64, i64), changed: (i64, i64),
) -> String {
    let (mtime, mtime_ns) = modified;
    let (ctime, ctime_ns) = changed;
    format!("thumb_{dev}_{ino}_{len}_{mtime}_{mtime_ns}_{ctime}_{ctime_ns}.jpg")
}

// All observations used for one recording row must be from one stable
// generation before/open/after the read. Atime may change simply by reading.
// This is metadata correlation, not an account/publication permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecordingScanStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: u64,
}

impl RecordingScanStamp {
    fn read(meta: &fs::Metadata) -> Option<Self> {
        if crate::is_symlink_or_reparse(meta) || !meta.is_file() || meta.len() == 0 {
            return None;
        }
        Some(Self {
            len: meta.len(), modified: meta.modified().ok()?,
            #[cfg(unix)]
            unix: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
            #[cfg(windows)]
            created: {
                use std::os::windows::fs::MetadataExt;
                meta.creation_time()
            },
        })
    }

    fn current(self, opened: &fs::File, path: &Path) -> bool {
        opened.metadata().ok().and_then(|m| Self::read(&m)) == Some(self)
            && fs::symlink_metadata(path).ok().and_then(|m| Self::read(&m)) == Some(self)
    }

    #[cfg(unix)]
    fn thumbnail_not_older(self, thumb: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        // A matching filename alone cannot establish freshness or file type.
        !crate::is_symlink_or_reparse(thumb) && thumb.is_file() && thumb.len() > 0
            && (thumb.ctime(), thumb.ctime_nsec()) >= (self.unix.2, self.unix.3)
    }
}

/// Safely enumerate local Aurora game recording clips (`aurora_clip_<app_id>_*.{mp4,mkv}`,
/// `aurora_replay_<app_id>_*.{mp4,mkv}`) under `root` (e.g. `$XDG_DATA_HOME/aurora/recordings/`).
///
/// Strictly read-only, ignores hidden files / `.ring` / symlinks (verifying
/// `O_NOFOLLOW` on Unix), and never mutates Steam directories or `screenshots.vdf`.
pub fn scan_recordings_dir(
    root: &Path,
    filter_app_id: Option<u32>,
) -> Result<Vec<LocalMediaItem>, MediaError> {
    if contains_traversal_or_invalid_component(root) {
        return Err(MediaError::PathTraversal(root.to_path_buf()));
    }
    for ancestor in root.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()) {
        let m = fs::symlink_metadata(ancestor).map_err(|source| MediaError::Io {
            path: ancestor.to_path_buf(), source,
        })?;
        if crate::is_symlink_or_reparse(&m) { return Err(MediaError::SymlinkEscape(ancestor.to_owned())); }
    }
    let root_meta = fs::symlink_metadata(root).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            MediaError::NotFound(root.to_path_buf())
        } else {
            MediaError::Io {
                path: root.to_path_buf(),
                source,
            }
        }
    })?;
    if crate::is_symlink_or_reparse(&root_meta) {
        return Err(MediaError::SymlinkEscape(root.to_path_buf()));
    }
    if !root_meta.is_dir() {
        return Err(MediaError::NotADirectory(root.to_path_buf()));
    }

    let canonical_root = fs::canonicalize(root).map_err(|source| MediaError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    let entries = match fs::read_dir(&canonical_root) {
        Ok(entries) => entries,
        // A sandboxed or temporarily unreadable recordings directory should not
        // take down the whole album. Never create a sidecar or attempt chmod.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(Vec::new()),
        Err(source) => return Err(MediaError::Io { path: canonical_root.clone(), source }),
    };

    // Sort names before deduping hard links so repeated scans select the same alias.
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_unstable_by_key(|entry| entry.file_name());
    let mut items = Vec::new();
    #[cfg(unix)]
    let mut seen = HashSet::new();
    for entry in entries {
        let path = entry.path();
        let Some((app_id, timestamp)) = path.file_name()
            .and_then(|name| recording_in_scope(name, filter_app_id)) else { continue; };
        let Ok(meta) = fs::symlink_metadata(&path) else { continue; };
        let Some(stamp) = RecordingScanStamp::read(&meta) else { continue; };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            open(&path, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty()).ok().map(fs::File::from)
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).custom_flags(0x0020_0000).open(&path).ok()
        };
        #[cfg(not(any(windows, all(target_os = "linux", target_arch = "aarch64"))))]
        let file = fs::File::open(&path).ok();
        let Some(mut file) = file else { continue; };
        let Ok(fmeta) = file.metadata() else { continue };
        if RecordingScanStamp::read(&fmeta) != Some(stamp) { continue; }
        #[cfg(unix)]
        if seen.contains(&(stamp.unix.0, stamp.unix.1)) { continue; }
        // Check the pathname before inspecting the body, even after a
        // descriptor was successfully opened. A replacement gets its own
        // next scan; no stale metadata is carried to it.
        if !stamp.current(&file, &path) || !clip_has_media_payload(&mut file) { continue; }
        let captured_epoch_secs = timestamp.unwrap_or_else(|| mtime_epoch_secs(&meta));
        let game_name = match app_id {
            Some(id_num) => format!("App {id_num}"),
            None => "Recordings".to_string(),
        };
        let rel = path.strip_prefix(&canonical_root).unwrap_or(&path);
        let id = format!("recordings/{}", rel.to_string_lossy().replace('\\', "/"));

        let mut item = LocalMediaItem::new(id, app_id, game_name, MediaKind::Clip, path,
            captured_epoch_secs, meta.len());
        item.duration_secs = clip_duration_secs(&mut file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let cache = canonical_root.join(".thumbnails");
            if fs::symlink_metadata(&cache).is_ok_and(|m| !crate::is_symlink_or_reparse(&m) && m.is_dir()) {
                let thumb = cache.join(recording_thumbnail_cache_key(stamp.unix.0, stamp.unix.1, stamp.len,
                    (fmeta.mtime(), fmeta.mtime_nsec()), (stamp.unix.2, stamp.unix.3)));
                if fs::symlink_metadata(&thumb).is_ok_and(|m| stamp.thumbnail_not_older(&m)) {
                    item.thumbnail_path = Some(thumb);
                }
            }
        }
        // Payload, duration and thumbnail lookup can take time. Only
        // publish a row if the open descriptor and visible name still
        // identify the initial full stamp. Deduplicate on admission, not
        // a failed earlier alias.
        if !stamp.current(&file, &item.file_path) { continue; }
        #[cfg(unix)]
        {
            if !seen.insert((stamp.unix.0, stamp.unix.1)) { continue; }
        }
        items.push(item);
    }

    items.sort_by(|a, b| {
        b.captured_epoch_secs
            .cmp(&a.captured_epoch_secs)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.file_path.cmp(&b.file_path))
    });
    Ok(items)
}

/// Merge read-only screenshot discovery and Aurora local recordings discovery
/// into one unified deterministic list (`local_only = true` everywhere).
pub fn scan_media_roots(
    screenshot_root: Option<&Path>,
    recordings_root: Option<&Path>,
    filter_app_id: Option<u32>,
) -> Vec<LocalMediaItem> {
    let mut items = Vec::new();
    if let Some(root) = screenshot_root {
        if let Ok(shots) = scan_screenshot_dir(root) {
            for item in shots {
                if filter_app_id.filter(|id| *id != 0).is_none_or(|wanted| item.app_id == Some(wanted)) {
                    items.push(item);
                }
            }
        }
    }
    if let Some(root) = recordings_root {
        if let Ok(clips) = scan_recordings_dir(root, filter_app_id) {
            items.extend(clips);
        }
    }
    items.sort_by(|a, b| {
        b.captured_epoch_secs
            .cmp(&a.captured_epoch_secs)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.file_path.cmp(&b.file_path))
    });
    items
}

fn scan_dir_recursive(
    root: &Path,
    dir: &Path,
    depth: usize,
    #[cfg(unix)] visited_dirs: &mut HashSet<(u64, u64)>,
    out: &mut Vec<LocalMediaItem>,
) -> Result<(), MediaError> {
    if depth > MAX_SCAN_DEPTH {
        return Ok(());
    }

    let entries = fs::read_dir(dir).map_err(|source| MediaError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        // Never follow symlinks or Windows junctions/reparse points during scan.
        if crate::is_symlink_or_reparse(&meta) {
            continue;
        }

        if meta.is_dir() {
            // Skip Steam's generated thumbnail subdirectories from standalone indexing.
            if entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("thumbnails"))
            {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if !visited_dirs.insert((meta.dev(), meta.ino())) {
                    continue;
                }
            }
            scan_dir_recursive(
                root,
                &path,
                depth + 1,
                #[cfg(unix)]
                visited_dirs,
                out,
            )?;
            continue;
        }

        if !meta.is_file() || !is_screenshot_path(&path) {
            continue;
        }

        let rel = path.strip_prefix(root).unwrap_or(&path);
        let id = rel.to_string_lossy().replace('\\', "/");
        let app_id = infer_app_id_from_relative_path(rel);
        let game_name = match app_id {
            Some(id_num) => format!("App {id_num}"),
            None => "Screenshots".to_string(),
        };

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let captured_epoch_secs = parse_screenshot_timestamp_secs(file_name)
            .unwrap_or_else(|| mtime_epoch_secs(&meta));

        let thumbnail_path = find_sibling_thumbnail(&path);

        let mut item = LocalMediaItem::new(
            id,
            app_id,
            game_name,
            MediaKind::Screenshot,
            path,
            captured_epoch_secs,
            meta.len(),
        );
        item.thumbnail_path = thumbnail_path;
        out.push(item);
    }

    Ok(())
}

fn find_sibling_thumbnail(screenshot_path: &Path) -> Option<PathBuf> {
    let parent = screenshot_path.parent()?;
    let file_name = screenshot_path.file_name()?;
    let thumbs_dir = parent.join("thumbnails");
    let thumbs_meta = fs::symlink_metadata(&thumbs_dir).ok()?;
    if crate::is_symlink_or_reparse(&thumbs_meta) || !thumbs_meta.is_dir() {
        return None;
    }
    let candidate = thumbs_dir.join(file_name);
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return None;
    }
    Some(candidate)
}

fn infer_app_id_from_relative_path(rel: &Path) -> Option<u32> {
    let parent = rel.parent()?;
    for comp in parent.components().rev() {
        if let Component::Normal(seg) = comp {
            if let Some(s) = seg.to_str() {
                if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(id) = s.parse::<u32>() {
                        if id > 0 {
                            return Some(id);
                        }
                    }
                }
            }
        }
    }
    None
}

fn mtime_epoch_secs(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t: SystemTime| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parse a UTC Unix epoch timestamp from Steam/Aurora screenshot filenames.
///
/// Supported conventions:
/// - Steam: `YYYYMMDDHHMMSS_1.jpg` (or any 14-digit prefix `YYYYMMDDHHMMSS`)
/// - Aurora: `YYYYMMDD_HHMMSS...`, `aurora_YYYYMMDD_HHMMSS...`, `YYYY-MM-DD_HH-MM-SS...`
pub fn parse_screenshot_timestamp_secs(file_name: &str) -> Option<u64> {
    let stem = Path::new(file_name).file_stem()?.to_str()?;

    // 1. Steam standard: 14 leading ASCII digits `YYYYMMDDHHMMSS` (e.g. `20260415183045_1`).
    if stem.len() >= 14 && stem.as_bytes()[..14].iter().all(u8::is_ascii_digit) {
        let next_ok = stem
            .as_bytes()
            .get(14)
            .is_none_or(|b| !b.is_ascii_digit());
        if next_ok {
            if let Some(ts) = parse_compact_digits(&stem[..14]) {
                return Some(ts);
            }
        }
    }

    // 2. Aurora prefixed or separated conventions: strip optional `aurora_` / `screenshot_` prefix.
    let stripped = stem
        .strip_prefix("aurora_")
        .or_else(|| stem.strip_prefix("screenshot_"))
        .unwrap_or(stem);

    // `YYYYMMDD_HHMMSS` or `YYYYMMDD-HHMMSS`
    if stripped.len() >= 15 {
        let b = stripped.as_bytes();
        if b[..8].iter().all(u8::is_ascii_digit)
            && matches!(b[8], b'_' | b'-')
            && b[9..15].iter().all(u8::is_ascii_digit)
            && b.get(15).is_none_or(|c| !c.is_ascii_digit())
        {
            let compact = format!("{}{}", &stripped[..8], &stripped[9..15]);
            if let Some(ts) = parse_compact_digits(&compact) {
                return Some(ts);
            }
        }
    }

    // `YYYY-MM-DD_HH-MM-SS` or `YYYY-MM-DD-HH-MM-SS`
    if stripped.len() >= 19 {
        let b = stripped.as_bytes();
        let seps_ok = b[4] == b'-'
            && b[7] == b'-'
            && matches!(b[10], b'_' | b'-' | b'T')
            && b[13] == b'-'
            && b[16] == b'-';
        let digits_ok = b[0..4].iter().all(u8::is_ascii_digit)
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[8..10].iter().all(u8::is_ascii_digit)
            && b[11..13].iter().all(u8::is_ascii_digit)
            && b[14..16].iter().all(u8::is_ascii_digit)
            && b[17..19].iter().all(u8::is_ascii_digit)
            && b.get(19).is_none_or(|c| !c.is_ascii_digit());
        if seps_ok && digits_ok {
            let compact = format!(
                "{}{}{}{}{}{}",
                &stripped[0..4],
                &stripped[5..7],
                &stripped[8..10],
                &stripped[11..13],
                &stripped[14..16],
                &stripped[17..19],
            );
            if let Some(ts) = parse_compact_digits(&compact) {
                return Some(ts);
            }
        }
    }

    None
}

fn parse_compact_digits(digits: &str) -> Option<u64> {
    if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = digits[0..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..8].parse().ok()?;
    let hour: u32 = digits[8..10].parse().ok()?;
    let minute: u32 = digits[10..12].parse().ok()?;
    let second: u32 = digits[12..14].parse().ok()?;

    civil_to_unix_secs(year, month, day, hour, minute, second)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

/// Convert a validated UTC civil date/time (year >= 1970) to Unix epoch seconds
/// using Howard Hinnant's proleptic Gregorian algorithm.
fn civil_to_unix_secs(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<u64> {
    if !(1970..=9999).contains(&year) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let max_day = days_in_month(year, month)?;
    if day < 1 || day > max_day {
        return None;
    }

    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days_since_epoch = era * 146_097 + (doe as i64) - 719_468;
    if days_since_epoch < 0 {
        return None;
    }

    let total_secs = (days_since_epoch as u64)
        .checked_mul(86_400)?
        .checked_add((hour as u64) * 3_600)?
        .checked_add((minute as u64) * 60)?
        .checked_add(second as u64)?;
    Some(total_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Zero-dependency RAII temporary directory helper (no `tempfile` crate).
    struct TempMediaDir {
        path: PathBuf,
    }

    impl TempMediaDir {
        fn new(tag: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir_name = format!(
                "aurora-media-test-{tag}-{}-{seq}-{nanos}",
                std::process::id()
            );
            let path = std::env::temp_dir().join(dir_name);
            fs::create_dir_all(&path).expect("create temp media test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write_file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, bytes).expect("write test file");
            full
        }
    }

    impl Drop for TempMediaDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_items() -> Vec<LocalMediaItem> {
        let mut a = LocalMediaItem::new(
            "a",
            Some(440),
            "Team Fortress 2",
            MediaKind::Screenshot,
            PathBuf::from("/shots/440/a.jpg"),
            1_700_000_100,
            150_000,
        );
        a.favorite = true;

        let b = LocalMediaItem::new(
            "b",
            Some(440),
            "Team Fortress 2",
            MediaKind::Clip,
            PathBuf::from("/shots/440/b.mp4"),
            1_700_000_300,
            5_000_000,
        );

        let mut c = LocalMediaItem::new(
            "c",
            Some(620),
            "Portal 2",
            MediaKind::Screenshot,
            PathBuf::from("/shots/620/c.png"),
            1_700_000_200,
            400_000,
        );
        c.favorite = true;

        let d = LocalMediaItem::new(
            "d",
            None,
            "Desktop Capture",
            MediaKind::Screenshot,
            PathBuf::from("/shots/d.webp"),
            1_700_000_050,
            90_000,
        );

        vec![a, b, c, d]
    }

    #[test]
    fn local_only_defaults_to_true_everywhere() {
        let default_item = LocalMediaItem::default();
        assert!(default_item.local_only);
        assert!(!default_item.favorite);

        let constructed = LocalMediaItem::new(
            "x",
            Some(570),
            "Dota 2",
            MediaKind::Screenshot,
            PathBuf::from("x.png"),
            100,
            200,
        );
        assert!(constructed.local_only);

        let json = r#"{
            "id": "deser-1",
            "app_id": 570,
            "game_name": "Dota 2",
            "kind": "Screenshot",
            "file_path": "x.png",
            "thumbnail_path": null,
            "captured_epoch_secs": 100,
            "size_bytes": 200,
            "width": null,
            "height": null,
            "favorite": false
        }"#;
        let deserialized: LocalMediaItem =
            serde_json::from_str(json).expect("deserialize without local_only");
        assert!(deserialized.local_only);
    }

    #[test]
    fn query_media_filters_and_sorts_correctly() {
        let items = sample_items();

        // NewestFirst (default)
        let newest = query_media(&items, &MediaFilter::default());
        let ids: Vec<&str> = newest.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a", "d"]);

        // OldestFirst
        let oldest = query_media(
            &items,
            &MediaFilter {
                sort: MediaSortOrder::OldestFirst,
                ..Default::default()
            },
        );
        let ids: Vec<&str> = oldest.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["d", "a", "c", "b"]);

        // LargestFirst
        let largest = query_media(
            &items,
            &MediaFilter {
                sort: MediaSortOrder::LargestFirst,
                ..Default::default()
            },
        );
        let ids: Vec<&str> = largest.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a", "d"]);

        // ByGame (case-insensitive game_name, then newest within game)
        let by_game = query_media(
            &items,
            &MediaFilter {
                sort: MediaSortOrder::ByGame,
                ..Default::default()
            },
        );
        let ids: Vec<&str> = by_game.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["d", "c", "b", "a"]);

        // Filter by app_id + kind
        let tf2_clips = query_media(
            &items,
            &MediaFilter {
                app_id: Some(440),
                kind: Some(MediaKind::Clip),
                ..Default::default()
            },
        );
        assert_eq!(tf2_clips.len(), 1);
        assert_eq!(tf2_clips[0].id, "b");

        // Filter favorites_only
        let favs = query_media(
            &items,
            &MediaFilter {
                favorites_only: true,
                sort: MediaSortOrder::NewestFirst,
                ..Default::default()
            },
        );
        let fav_ids: Vec<&str> = favs.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(fav_ids, vec!["c", "a"]);
    }

    #[test]
    fn group_by_game_aggregates_counts_and_bytes() {
        let items = sample_items();
        let summaries = group_by_game(&items);
        assert_eq!(summaries.len(), 3);

        assert_eq!(summaries[0].game_name, "Desktop Capture");
        assert_eq!(summaries[0].app_id, None);
        assert_eq!(summaries[0].total_count, 1);
        assert_eq!(summaries[0].screenshot_count, 1);
        assert_eq!(summaries[0].clip_count, 0);
        assert_eq!(summaries[0].favorite_count, 0);
        assert_eq!(summaries[0].total_bytes, 90_000);

        assert_eq!(summaries[1].game_name, "Portal 2");
        assert_eq!(summaries[1].app_id, Some(620));
        assert_eq!(summaries[1].total_count, 1);
        assert_eq!(summaries[1].favorite_count, 1);

        assert_eq!(summaries[2].game_name, "Team Fortress 2");
        assert_eq!(summaries[2].app_id, Some(440));
        assert_eq!(summaries[2].total_count, 2);
        assert_eq!(summaries[2].screenshot_count, 1);
        assert_eq!(summaries[2].clip_count, 1);
        assert_eq!(summaries[2].favorite_count, 1);
        assert_eq!(summaries[2].total_bytes, 5_150_000);
        assert_eq!(summaries[2].latest_captured_epoch_secs, 1_700_000_300);
    }

    #[test]
    fn validate_scoped_media_path_blocks_traversal_outside_and_non_media() {
        let tmp = TempMediaDir::new("scope-check");
        let allowed = tmp.path().join("screenshots");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let valid_png = tmp.write_file("screenshots/440/20260415120000_1.png", b"png-bytes");
        let non_media = tmp.write_file("screenshots/440/notes.txt", b"not an image");
        let outside_jpg = tmp.write_file("outside/secret.jpg", b"outside-bytes");

        let roots = vec![allowed.clone()];

        // Valid media succeeds
        let canon = validate_scoped_media_path(&roots, &valid_png).expect("valid media");
        assert_eq!(canon, fs::canonicalize(&valid_png).unwrap());

        // Traversal via `..` is strictly rejected even if it lands inside or outside
        let traversal = allowed.join("440").join("..").join("..").join("outside").join("secret.jpg");
        assert!(matches!(
            validate_scoped_media_path(&roots, &traversal),
            Err(MediaError::PathTraversal(_))
        ));

        let inner_traversal = allowed.join("440").join("..").join("440").join("20260415120000_1.png");
        assert!(matches!(
            validate_scoped_media_path(&roots, &inner_traversal),
            Err(MediaError::PathTraversal(_))
        ));

        // Direct path outside allowed roots is rejected
        assert!(matches!(
            validate_scoped_media_path(&roots, &outside_jpg),
            Err(MediaError::OutsideAllowedRoots(_))
        ));

        // Non-media extension inside allowed root is rejected
        assert!(matches!(
            validate_scoped_media_path(&roots, &non_media),
            Err(MediaError::UnsupportedExtension(_))
        ));

        // Directory inside allowed root is rejected
        let sub_dir = allowed.join("440");
        assert!(matches!(
            validate_scoped_media_path(&roots, &sub_dir),
            Err(MediaError::NotAFile(_))
        ));

        // Empty allowed roots rejected
        assert!(matches!(
            validate_scoped_media_path(&[], &valid_png),
            Err(MediaError::NoAllowedRoots)
        ));
    }

    #[test]
    fn validate_scoped_media_path_blocks_escaping_symlink() {
        let tmp = TempMediaDir::new("symlink-escape");
        let allowed = tmp.path().join("screenshots");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let outside_file = tmp.write_file("outside/private.jpg", b"secret-jpg");
        let link_path = allowed.join("escape.jpg");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, &link_path).expect("create unix symlink");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&outside_file, &link_path).is_err() {
                // Windows without Developer Mode / SeCreateSymbolicLinkPrivilege cannot create symlinks.
                return;
            }
        }

        let roots = vec![allowed];
        let err = validate_scoped_media_path(&roots, &link_path)
            .expect_err("escaping symlink must be rejected");
        assert!(
            matches!(err, MediaError::SymlinkEscape(_)),
            "expected SymlinkEscape, got {err:?}"
        );

        // Deleting via escaping symlink must also fail and preserve the outside file.
        assert!(matches!(
            delete_media_item(&roots, &link_path),
            Err(MediaError::SymlinkEscape(_))
        ));
        assert!(outside_file.exists());
    }

    #[test]
    fn delete_and_locate_media_item_respect_scope() {
        let tmp = TempMediaDir::new("delete-locate");
        let allowed = tmp.path().join("shots");
        let outside = tmp.path().join("other");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let shot = tmp.write_file("shots/620/20260415183045_1.jpg", b"jpeg-data");
        let outside_shot = tmp.write_file("other/keep.jpg", b"keep-me");
        let text_file = tmp.write_file("shots/620/readme.txt", b"keep-text");
        let roots = vec![allowed];

        // Locate parent directory succeeds for valid media
        let parent = locate_media_parent_dir(&roots, &shot).expect("locate parent");
        assert_eq!(parent, fs::canonicalize(shot.parent().unwrap()).unwrap());

        // Locate rejects outside file and non-media
        assert!(matches!(
            locate_media_parent_dir(&roots, &outside_shot),
            Err(MediaError::OutsideAllowedRoots(_))
        ));
        assert!(matches!(
            locate_media_parent_dir(&roots, &text_file),
            Err(MediaError::UnsupportedExtension(_))
        ));

        // Delete refuses outside and non-media files without removing them
        assert!(delete_media_item(&roots, &outside_shot).is_err());
        assert!(outside_shot.exists());
        assert!(delete_media_item(&roots, &text_file).is_err());
        assert!(text_file.exists());

        // Delete removes valid scoped media file
        let deleted = delete_media_item(&roots, &shot).expect("delete valid shot");
        assert!(!deleted.exists());
        assert!(!shot.exists());
    }

    #[test]
    fn share_media_action_enforces_mandatory_upload_consent() {
        let tmp = TempMediaDir::new("share-consent");
        let allowed = tmp.path().join("shots");
        fs::create_dir_all(&allowed).unwrap();
        let shot = tmp.write_file("shots/20260415183045_1.png", b"png-data");
        let roots = vec![allowed];

        // Unconfirmed upload MUST ALWAYS fail with UploadConsentRequired
        let err = prepare_share_media(
            &roots,
            &shot,
            ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: false },
        )
        .expect_err("unconfirmed upload must fail");
        assert!(matches!(err, MediaError::UploadConsentRequired));

        // Confirmed upload succeeds for validated scoped path
        let authorized = prepare_share_media(
            &roots,
            &shot,
            ShareMediaAction::ExplicitUploadRequiresConsent { confirmed: true },
        )
        .expect("confirmed upload succeeds");
        assert_eq!(
            authorized,
            ShareMediaOutcome::UploadAuthorized {
                path: fs::canonicalize(&shot).unwrap()
            }
        );

        // CopyFilePath returns canonical path string
        let copied = prepare_share_media(&roots, &shot, ShareMediaAction::CopyFilePath)
            .expect("copy path");
        assert_eq!(
            copied,
            ShareMediaOutcome::CopiedFilePath(
                fs::canonicalize(&shot).unwrap().to_string_lossy().into_owned()
            )
        );

        // OpenContainingFolder returns canonical parent dir
        let folder = prepare_share_media(&roots, &shot, ShareMediaAction::OpenContainingFolder)
            .expect("open folder");
        assert_eq!(
            folder,
            ShareMediaOutcome::ContainingFolder(
                fs::canonicalize(shot.parent().unwrap()).unwrap()
            )
        );
    }

    #[test]
    fn scan_screenshot_dir_parses_timestamps_thumbnails_and_app_ids() {
        let tmp = TempMediaDir::new("scan-dir");
        let root = tmp.path().join("userdata");
        fs::create_dir_all(&root).unwrap();

        // Steam convention: 2024-02-29 12:00:00 UTC (leap day) = 1709208000
        let leap_shot = tmp.write_file("userdata/440/screenshots/20240229120000_1.jpg", b"jpg");
        let leap_thumb = tmp.write_file(
            "userdata/440/screenshots/thumbnails/20240229120000_1.jpg",
            b"thumb",
        );
        // Aurora convention: 2026-04-15 18:30:45 UTC = 1776277845
        let _aurora_shot = tmp.write_file("userdata/aurora_20260415_183045.webp", b"webp-data");
        // Non-timestamp filename falls back to mtime
        let _fallback_shot = tmp.write_file("userdata/manual_capture.PNG", b"png-data");
        // Non-screenshot files must be ignored
        let _ignored_txt = tmp.write_file("userdata/440/screenshots/notes.txt", b"ignored");
        let _ignored_mp4 = tmp.write_file("userdata/440/screenshots/clip.mp4", b"ignored-clip");

        let items = scan_screenshot_dir(&root).expect("scan screenshot dir");
        assert_eq!(items.len(), 3, "thumbnails and non-images must not be indexed");
        assert!(items.iter().all(|i| i.local_only && i.kind == MediaKind::Screenshot));

        let leap_item = items
            .iter()
            .find(|i| i.file_path == fs::canonicalize(&leap_shot).unwrap())
            .expect("leap shot indexed");
        assert_eq!(leap_item.app_id, Some(440));
        assert_eq!(leap_item.captured_epoch_secs, 1_709_208_000);
        assert_eq!(
            leap_item.thumbnail_path,
            Some(fs::canonicalize(&leap_thumb).unwrap())
        );

        let aurora_item = items
            .iter()
            .find(|i| i.id.ends_with("aurora_20260415_183045.webp"))
            .expect("aurora shot indexed");
        assert_eq!(aurora_item.app_id, None);
        assert_eq!(aurora_item.captured_epoch_secs, 1_776_277_845);

        let fallback_item = items
            .iter()
            .find(|i| i.id.ends_with("manual_capture.PNG"))
            .expect("fallback shot indexed");
        assert!(fallback_item.captured_epoch_secs > 0);
    }

    #[test]
    fn parse_screenshot_timestamp_handles_valid_and_invalid_names() {
        // 1970-01-01 00:00:00 UTC
        assert_eq!(parse_screenshot_timestamp_secs("19700101000000_1.jpg"), Some(0));
        // 2024-02-29 12:00:00 UTC (leap year)
        assert_eq!(
            parse_screenshot_timestamp_secs("20240229120000_1.jpg"),
            Some(1_709_208_000)
        );
        // 2023-02-29 is invalid (non-leap year)
        assert_eq!(parse_screenshot_timestamp_secs("20230229120000_1.jpg"), None);
        // ISO-like hyphenated Aurora format
        assert_eq!(
            parse_screenshot_timestamp_secs("2026-04-15_18-30-45.png"),
            Some(1_776_277_845)
        );
        // Random text
        assert_eq!(parse_screenshot_timestamp_secs("my_screenshot.png"), None);
    }

    #[test]
    fn delete_and_validate_reject_in_root_symlinks_to_preserve_targets() {
        let tmp = TempMediaDir::new("in-root-symlink");
        let allowed = tmp.path().join("screenshots");
        fs::create_dir_all(&allowed).unwrap();

        let real_shot = tmp.write_file("screenshots/440/real.png", b"real-png");
        let alias_link = allowed.join("440").join("alias.png");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real_shot, &alias_link).expect("create in-root symlink");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&real_shot, &alias_link).is_err() {
                return;
            }
        }

        let roots = vec![allowed];
        assert!(matches!(
            validate_scoped_media_path(&roots, &alias_link),
            Err(MediaError::SymlinkEscape(_))
        ));
        assert!(matches!(
            delete_media_item(&roots, &alias_link),
            Err(MediaError::SymlinkEscape(_))
        ));
        assert!(real_shot.exists(), "real screenshot must never be deleted via symlink");
    }

    #[test]
    fn scan_screenshot_dir_rejects_symlink_root_and_ignores_symlinked_thumbnails() {
        let tmp = TempMediaDir::new("scan-symlinks");
        let real_root = tmp.path().join("real_shots");
        let link_root = tmp.path().join("link_shots");
        let outside_thumbs = tmp.path().join("outside_thumbs");
        let shot = tmp.write_file("real_shots/440/20260415120000_1.png", b"png");
        tmp.write_file("outside_thumbs/20260415120000_1.png", b"thumb");

        let thumbs_link = shot.parent().unwrap().join("thumbnails");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real_root, &link_root).expect("symlink root");
            std::os::unix::fs::symlink(&outside_thumbs, &thumbs_link).expect("symlink thumbs");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(&real_root, &link_root).is_err()
                || std::os::windows::fs::symlink_dir(&outside_thumbs, &thumbs_link).is_err()
            {
                return;
            }
        }

        assert!(matches!(
            scan_screenshot_dir(&link_root),
            Err(MediaError::SymlinkEscape(_))
        ));

        let items = scan_screenshot_dir(&real_root).expect("scan real root");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].thumbnail_path, None);
    }

    #[test]
    fn query_media_tie_breaking_is_permutation_invariant_across_all_sort_modes() {
        let base = vec![
            LocalMediaItem::new(
                "same",
                Some(440),
                "alpha",
                MediaKind::Screenshot,
                PathBuf::from("/shots/b.png"),
                1_700_000_000,
                1000,
            ),
            LocalMediaItem::new(
                "same",
                Some(440),
                "Alpha",
                MediaKind::Screenshot,
                PathBuf::from("/shots/a.png"),
                1_700_000_000,
                1000,
            ),
        ];
        let mut reversed = base.clone();
        reversed.reverse();

        for sort in [
            MediaSortOrder::NewestFirst,
            MediaSortOrder::OldestFirst,
            MediaSortOrder::LargestFirst,
            MediaSortOrder::ByGame,
        ] {
            let filter = MediaFilter {
                sort,
                ..Default::default()
            };
            assert_eq!(query_media(&base, &filter), query_media(&reversed, &filter));
        }
    }

    #[test]
    fn synthetic_movie_and_webm_metadata_never_estimate_from_size() {
        use std::io::Cursor;
        let mut mp4 = Vec::from([0,0,0,36,b'm',b'o',b'o',b'v', 0,0,0,28,b'm',b'v',b'h',b'd']);
        mp4.extend([0;12]); mp4.extend(1000u32.to_be_bytes()); mp4.extend(9401u32.to_be_bytes());
        assert_eq!(clip_duration_secs(&mut Cursor::new(&mp4)), Some(10));
        assert_eq!(clip_trim_limit_secs(&mut Cursor::new(&mp4)), Some(9));
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&mp4)), Some(9401));
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&mp4)), None); // movie only is not a newly proven replay
        mp4.pop();
        assert_eq!(clip_duration_secs(&mut Cursor::new(&mp4)), None);
        let mut webm = vec![0x1a,0x45,0xdf,0xa3,0x80,0x18,0x53,0x80,0x67,0xff,
                            0x15,0x49,0xa9,0x66,0x87,0x44,0x89,0x84];
        webm.extend(1500.0f32.to_be_bytes());
        assert_eq!(clip_duration_secs(&mut Cursor::new(&webm)), Some(2));
        assert_eq!(clip_trim_limit_secs(&mut Cursor::new(&webm)), Some(1));
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&webm)), Some(1500));
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&webm)), None);
        assert_eq!(clip_duration_secs(&mut Cursor::new([0u8;256])), None);
    }

    #[test]
    fn trim_metadata_exposes_only_whole_milliseconds_without_touching_media() {
        use std::io::Cursor;
        let movie = |scale: u32, ticks: u32| {
            let mut bytes = Vec::from([0,0,0,36,b'm',b'o',b'o',b'v', 0,0,0,28,b'm',b'v',b'h',b'd']);
            bytes.extend([0;12]); bytes.extend(scale.to_be_bytes()); bytes.extend(ticks.to_be_bytes());
            bytes
        };
        for (scale,ticks,ms) in [(1000,500,500),(90_000,846_000,9400),(25,32,1280),(90_000,45_089,500)] {
            let bytes = movie(scale,ticks);
            assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&bytes)), Some(ms));
            assert_eq!(clip_trim_limit_secs(&mut Cursor::new(&bytes)), Some((ms/1000) as u32));
        }
        let mut webm = vec![0x1a,0x45,0xdf,0xa3,0x80,0x18,0x53,0x80,0x67,0xff,
            0x15,0x49,0xa9,0x66,0x8b,0x44,0x89,0x88];
        webm.extend(f64::from_bits(500.0f64.to_bits()-1).to_be_bytes());
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&webm)), Some(499));
    }


    #[test]
    fn m48z_mp4_trim_limits_require_one_complete_movie_clock() {
        use std::io::Cursor;
        let box_ = mp4_fixture_box;
        let mvhd = |ticks: u32| {
            let mut header = [0; 20];
            header[12..16].copy_from_slice(&90_000u32.to_be_bytes());
            header[16..20].copy_from_slice(&ticks.to_be_bytes());
            box_(b"mvhd", &header)
        };
        let short = mvhd(44_999);
        let long = mvhd(900_000);
        for children in [
            [long.as_slice(), short.as_slice()].concat(),
            [short.as_slice(), long.as_slice()].concat(),
            [short.as_slice(), short.as_slice()].concat(),
        ] {
            let input = box_(b"moov", &children);
            let mut source = Cursor::new(input.clone());
            assert_eq!(clip_trim_limit_ms(&mut source), None, "two movie clocks are not a bound");
            assert_eq!(clip_trim_limit_secs(&mut source), None);
            assert_eq!(clip_duration_secs(&mut source), None);
            assert_eq!(source.into_inner(), input);
        }
    }

    #[test]
    fn m48z_mp4_trim_limits_do_not_trust_an_unfinished_movie_walk() {
        use std::io::Cursor;
        let box_ = mp4_fixture_box;
        let mut header = [0; 20];
        header[12..16].copy_from_slice(&90_000u32.to_be_bytes());
        header[16..20].copy_from_slice(&45_000u32.to_be_bytes());
        let mvhd = box_(b"mvhd", &header);
        let free = box_(b"free", &[]);
        // The moov and its mvhd each consume one of the 256 headers.
        let at_budget = [mvhd.as_slice(), &free.repeat(254)].concat();
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(box_(b"moov", &at_budget))), Some(500));
        for tail in [&b"free"[..], &free.repeat(255), &free[..7]] {
            let input = box_(b"moov", &[mvhd.as_slice(), tail].concat());
            let mut source = Cursor::new(input.clone());
            assert_eq!(clip_trim_limit_ms(&mut source), None, "the whole moov must be inspected");
            assert_eq!(clip_duration_secs(&mut source), None);
            assert_eq!(source.into_inner(), input);
        }
    }

    #[test]
    fn m48z_mp4_short_synthetic_metadata_never_rounds_trim_up() {
        use std::io::Cursor;
        let box_ = mp4_fixture_box;
        // Sample timing metadata only, no mdat and no decoding. One sample at
        // roughly 2 fps with a 90 kHz media clock straddles a 500 ms endpoint.
        for (ticks, limit) in [(44_999u32, 499), (45_000, 500), (45_001, 500)] {
            let mut header = [0; 20];
            header[12..16].copy_from_slice(&90_000u32.to_be_bytes());
            header[16..20].copy_from_slice(&ticks.to_be_bytes());
            let mut tkhd = [0; 24];
            tkhd[20..24].copy_from_slice(&ticks.to_be_bytes());
            let mut hdlr = [0; 12];
            hdlr[8..12].copy_from_slice(b"vide");
            let stts = mp4_fixture_words(b"stts", &[0, 1, 1, ticks]);
            let minf = box_(b"minf", &box_(b"stbl", &stts));
            let mdia = box_(b"mdia", &[box_(b"mdhd", &header), box_(b"hdlr", &hdlr), minf].concat());
            let trak = box_(b"trak", &[box_(b"tkhd", &tkhd), mdia].concat());
            let input = box_(b"moov", &[box_(b"mvhd", &header), trak].concat());
            let mut source = Cursor::new(input.clone());
            assert_eq!(clip_trim_limit_ms(&mut source), Some(limit));
            assert_eq!(clip_trim_limit_secs(&mut source), Some(0));
            assert_eq!(clip_mp4_video_limit_ms(&mut source), Some(limit));
            assert_eq!(clip_duration_secs(&mut source), Some(1));
            assert_eq!(source.into_inner(), input);
        }
    }

    #[test]
    fn w49_mp4_trim_metadata_cannot_extend_sole_video_to_audio_movie_end() {
        use std::io::Cursor;
        let box_ = mp4_fixture_box;
        let movie = |scale: u32, ticks: u32, video: u64, other_video: bool, fragment: bool, decoder_ticks: u32| {
            let mut mvhd = vec![0; 100];
            mvhd[12..16].copy_from_slice(&scale.to_be_bytes());
            mvhd[16..20].copy_from_slice(&ticks.to_be_bytes());
            let track = |kind: &[u8; 4], duration: u64, v1: bool| {
                let mut tkhd = vec![0; 96];
                if v1 {
                    tkhd[0] = 1;
                    tkhd[28..36].copy_from_slice(&duration.to_be_bytes());
                } else {
                    tkhd[20..24].copy_from_slice(&(duration as u32).to_be_bytes());
                }
                let mut hdlr = vec![0; 24];
                hdlr[8..12].copy_from_slice(kind);
                // Deliberately a different media timescale from the movie.
                let mut mdhd = vec![0; 24];
                mdhd[12..16].copy_from_slice(&48_000u32.to_be_bytes());
                let media_ticks = if kind == b"vide" { decoder_ticks } else { 480_000 };
                mdhd[16..20].copy_from_slice(&media_ticks.to_be_bytes());
                box_(b"trak", &[box_(b"tkhd", &tkhd),
                    box_(b"mdia", &[box_(b"mdhd", &mdhd), box_(b"hdlr", &hdlr)].concat())].concat())
            };
            let mut moov = box_(b"mvhd", &mvhd);
            moov.extend(track(b"soun", u64::from(ticks), false));
            moov.extend(track(b"vide", video, true));
            if other_video { moov.extend(track(b"vide", u64::from(ticks), false)); }
            if fragment { moov.extend(box_(b"mvex", &[])); }
            [box_(b"ftyp", b"isom\0\0\0\0"), box_(b"moov", &moov)].concat()
        };
        let mixed = movie(90_000, 900_000, 423_001, false, false, 480_000);
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&mixed)), Some(4700));
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&mixed)), Some(4700));
        assert_eq!(clip_duration_secs(&mut Cursor::new(&mixed)), Some(5));
        let short = movie(1000, 2000, 499, false, false, 480_000);
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&short)), Some(499));
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&short)), Some(499));
        assert_eq!(clip_duration_secs(&mut Cursor::new(&short)), Some(1));
        // A longer edited presentation must not extend beyond the decoder's
        // media-clock guard (4.50002083s, 4500 whole ms).
        let decoder_short = movie(90_000, 900_000, 630_000, false, false, 216_001);
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&decoder_short)), Some(4500));
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&decoder_short)), Some(4500));
        // Full 30s real video vs longer movie/audio tail; newly produced replay
        // must use the measured sole video bound rather than 30.150s movie.
        let full = movie(1000, 30_150, 30_000, false, false, 1_440_000);
        assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&full)), Some(30_000));
        for uncertain in [movie(90_000, 900_000, 0, false, false, 0),
            movie(90_000, 900_000, 423_001, true, false, 480_000),
            movie(90_000, 900_000, 423_001, false, true, 480_000)] {
            assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&uncertain)), Some(10_000));
            assert_eq!(clip_mp4_video_limit_ms(&mut Cursor::new(&uncertain)), None);
        }
    }

    #[test]
    fn parse_aurora_recording_filename_extracts_app_id_and_timestamp() {
        assert_eq!(
            parse_aurora_recording_filename("aurora_clip_70300_1700000100.mp4"),
            Some((Some(70300), 1_700_000_100))
        );
        assert_eq!(
            parse_aurora_recording_filename("aurora_replay_553420_1700000200_1.mkv"),
            Some((Some(553420), 1_700_000_200))
        );
        assert_eq!(
            parse_aurora_recording_filename("aurora_clip_70300_1700000100_trim_5_25.mp4"),
            Some((Some(70300), 1_700_000_100))
        );
        assert_eq!(
            parse_aurora_recording_filename("aurora_clip_0_1700000300.mp4"),
            Some((None, 1_700_000_300))
        );
        assert_eq!(
            parse_aurora_recording_filename(".aurora_clip_70300_1700000100.part.mkv"),
            None
        );
        assert_eq!(
            parse_aurora_recording_filename("aurora_clip_70300_1700000100.txt"),
            None
        );
    }

    // Box fixtures describe sample structure only, not encoded/decodable media.
    fn mp4_fixture_box(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::from(((body.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(body);
        out
    }
    fn mp4_fixture_words(tag: &[u8; 4], words: &[u32]) -> Vec<u8> {
        let body: Vec<u8> = words.iter().flat_map(|x| x.to_be_bytes()).collect();
        mp4_fixture_box(tag, &body)
    }
    fn mp4_fixture_init(seconds: u32, fragmented: bool, compact: bool) -> Vec<u8> {
        let box_ = mp4_fixture_box;
        let words = mp4_fixture_words;
        let cat = |parts: Vec<Vec<u8>>| parts.concat();
        let mut mvhd = vec![0; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&(seconds * 1000).to_be_bytes());
        let mut tkhd = vec![0; 84];
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        let mut mdhd = vec![0; 24];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&(seconds * 1000).to_be_bytes());
        let mut hdlr = vec![0; 24];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut sample_entry = vec![0; 78];
        sample_entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        let entry = box_(b"avc1", &sample_entry);
        let stsd = box_(b"stsd", &cat(vec![vec![0,0,0,0,0,0,0,1], entry]));
        let dref = box_(b"dref", &cat(vec![vec![0,0,0,0,0,0,0,1], words(b"url ", &[1])]));
        let (stts, stsc, sizes, offsets) = if fragmented {
            (words(b"stts", &[0,0]), words(b"stsc", &[0,0]),
                words(b"stsz", &[0,0,0]), words(b"stco", &[0,0]))
        } else {
            let sizes = if compact {
                box_(b"stz2", &[0,0,0,0,0,0,0,8,0,0,0,1,4])
            } else { words(b"stsz", &[0,4,1]) };
            let offsets = if compact { words(b"co64", &[0,1,0,0]) }
                else { words(b"stco", &[0,1,0]) };
            (words(b"stts", &[0,1,1,seconds * 1000]), words(b"stsc", &[0,1,1,1,1]), sizes, offsets)
        };
        let stbl = box_(b"stbl", &cat(vec![stsd,stts,stsc,sizes,offsets]));
        let minf = box_(b"minf", &cat(vec![words(b"vmhd", &[1,0,0]),box_(b"dinf", &dref),stbl]));
        let mdia = box_(b"mdia", &cat(vec![box_(b"mdhd", &mdhd),box_(b"hdlr", &hdlr),minf]));
        let trak = box_(b"trak", &cat(vec![box_(b"tkhd", &tkhd),mdia]));
        let mut moov = cat(vec![box_(b"mvhd", &mvhd),trak]);
        if fragmented {
            moov.extend(box_(b"mvex", &words(b"trex", &[0,1,1,1000,4,0])));
        }
        let mut data = box_(b"ftyp", b"isom\0\0\0\0");
        data.extend(box_(b"moov", &moov));
        if !fragmented {
            let start = (data.len() + 8) as u32;
            let which = if compact { b"co64" } else { b"stco" };
            let at = data.windows(4).position(|window| window == which).unwrap();
            let off = if compact { at + 16 } else { at + 12 };
            data[off..off+4].copy_from_slice(&start.to_be_bytes());
        }
        data
    }
    fn indexed_movie(seconds: u32, marker: u8) -> Vec<u8> {
        let mut data = mp4_fixture_init(seconds, false, false);
        data.extend(mp4_fixture_box(b"mdat", &[marker,2,3,4]));
        data
    }
    fn fragmented_movie() -> Vec<u8> {
        let mut data = mp4_fixture_init(0, true, false);
        let words = mp4_fixture_words;
        let box_ = mp4_fixture_box;
        let mfhd = words(b"mfhd", &[0,1]);
        let tfhd = words(b"tfhd", &[0x020000,1]);
        let trun = words(b"trun", &[1,1,0]);
        let traf = box_(b"traf", &[tfhd,trun].concat());
        let mut moof = box_(b"moof", &[mfhd,traf].concat());
        let at = moof.windows(4).position(|w| w == b"trun").unwrap();
        let offset = (moof.len() + 8) as u32;
        moof[at+12..at+16].copy_from_slice(&offset.to_be_bytes());
        data.extend(moof);
        data.extend(box_(b"mdat", &[1,2,3,4]));
        data
    }

    #[test]
    fn w115_media_payload_rejects_unassembled_segments_and_truncated_containers() {
        use std::io::Cursor;
        let whole = indexed_movie(4, 1);
        let valid = |bytes: &[u8]| clip_has_media_payload(&mut Cursor::new(bytes));
        assert!(valid(&whole));

        let mut fragment = b"\x00\x00\x00\x10stypmsdh\x00\x00\x00\x00\x00\x00\x00\x08moof".to_vec();
        fragment.extend_from_slice(&whole[whole.len() - 12..]);
        assert!(!valid(&fragment));
        fragment[4..8].copy_from_slice(b"ftyp");
        assert!(!valid(&fragment), "naming a segment MP4 does not provide initialization");
        assert!(!valid(&whole[16..]), "segment/file without standalone MP4 type");
        assert!(!valid(&whole[..whole.len() - 12]), "initialization has no sample data");
        assert!(!valid(&whole[..whole.len() - 1]), "mdat payload truncated");
        let mut invalid_movie = whole.clone();
        invalid_movie[28..32].copy_from_slice(b"free");
        assert!(!valid(&invalid_movie), "a moov shell is not movie initialization");

        let initialized = fragmented_movie();
        assert!(valid(&initialized), "unknown duration is not missing payload");
        assert_eq!(clip_trim_limit_secs(&mut Cursor::new(&initialized)), None);
    }


    #[test]
    fn w116_media_payload_requires_indexed_or_fragment_samples_not_one_byte_mdat() {
        use std::io::Cursor;
        let valid = |bytes: &[u8]| clip_has_media_payload(&mut Cursor::new(bytes));
        let whole = indexed_movie(3, 7);
        assert!(valid(&whole));
        let mut bare = mp4_fixture_box(b"ftyp", b"isom\0\0\0\0");
        let mut mvhd = vec![0; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&3000u32.to_be_bytes());
        bare.extend(mp4_fixture_box(b"moov", &mp4_fixture_box(b"mvhd", &mvhd)));
        bare.extend(mp4_fixture_box(b"mdat", &[1]));
        assert!(!valid(&bare), "one byte mdat plus timing is not an indexed clip");
        let mut undersized = whole[..whole.len()-12].to_vec();
        undersized.extend(mp4_fixture_box(b"mdat", &[1]));
        assert!(!valid(&undersized), "declared 4-byte sample must fit mdat");
        for missing in [b"trak", b"mdia", b"stbl", b"stsd", b"stsz", b"stsc", b"stco"] {
            let mut bad = whole.clone();
            let at = bad.windows(4).position(|w| w == missing).unwrap();
            bad[at..at+4].copy_from_slice(b"free");
            assert!(!valid(&bad), "required box: {:?}", missing);
        }
        let mut bad = whole.clone();
        let at = bad.windows(4).position(|w| w == b"stco").unwrap();
        bad[at+12..at+16].fill(0);
        assert!(!valid(&bad), "chunk offset outside mdat");
        let mut bad = whole.clone();
        let at = bad.windows(4).position(|w| w == b"stsc").unwrap();
        bad[at+16..at+20].fill(0);
        assert!(!valid(&bad), "zero samples per chunk");
        let mut compact = mp4_fixture_init(3, false, true);
        compact.extend(mp4_fixture_box(b"mdat", &[1,2,3,4]));
        assert!(valid(&compact), "compact sizes and 64-bit chunk offsets supported");
        let mut init_only = mp4_fixture_init(0, true, false);
        init_only.extend(mp4_fixture_box(b"moof", &[]));
        init_only.extend(mp4_fixture_box(b"mdat", &[1,2,3,4]));
        assert!(!valid(&init_only), "empty fragment shell has no sample metadata");
        let fragmented = fragmented_movie();
        assert!(valid(&fragmented));
        let mut one_byte = fragmented[..fragmented.len()-12].to_vec();
        one_byte.extend(mp4_fixture_box(b"mdat", &[1]));
        assert!(!valid(&one_byte), "fragment default sample cannot fit mdat");
    }

    #[test]
    fn w52_recording_scope_rejects_stages_even_with_supported_extension() {
        use std::ffi::OsStr;
        for name in [
            ".aurora_clip_42_100.mkv", ".aurora_clip_42_100.part.mkv",
            "aurora_replay_42_100.part.mkv", "aurora_clip_42_100.TMP.mp4",
            "clip.part.webm", "nested/aurora_clip_42_100.mp4", "ring_100_001.ts",
        ] {
            assert_eq!(recording_in_scope(OsStr::new(name), None), None, "{name}");
            assert_eq!(recording_in_scope(OsStr::new(name), Some(42)), None, "{name}");
        }
        assert_eq!(recording_in_scope(OsStr::new("aurora_clip_42_100_trim_1_3.mp4"), Some(42)),
            Some((Some(42), Some(100))));
        assert_eq!(recording_in_scope(OsStr::new("aurora_replay_42_101.mkv"), Some(42)),
            Some((Some(42), Some(101))));
        assert_eq!(recording_in_scope(OsStr::new("import.webm"), None), Some((None, None)));
        assert!(recording_in_scope(OsStr::new("import.webm"), Some(42)).is_none());
    }

    #[test]
    fn w52_recording_stamp_retires_same_length_change_and_replacement() {
        use std::time::Duration;
        let root = TempMediaDir::new("w52-stamp");
        let path = root.write_file("clip.mp4", b"synthetic");
        let opened = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let old_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        opened.set_times(fs::FileTimes::new().set_modified(old_time)).unwrap();
        let before = RecordingScanStamp::read(&opened.metadata().unwrap()).unwrap();
        assert!(before.current(&opened, &path));
        // Same descriptor and length, changed generation. Deliberate
        // explicit test time avoids coarse filesystem clock assumptions.
        opened.set_times(fs::FileTimes::new().set_modified(old_time + Duration::from_secs(2))).unwrap();
        assert!(!before.current(&opened, &path));
        let after = RecordingScanStamp::read(&opened.metadata().unwrap()).unwrap();
        assert!(after.current(&opened, &path));
        fs::rename(&path, root.path().join("prior.mp4")).unwrap();
        let replacement = root.write_file("clip.mp4", b"synthetic");
        assert_eq!(replacement, path);
        assert!(!after.current(&opened, &path));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let thumb = root.write_file("thumb.jpg", b"synthetic");
            let meta = fs::symlink_metadata(thumb).unwrap();
            let mut stamp = after;
            stamp.unix.2 = meta.ctime();
            stamp.unix.3 = meta.ctime_nsec();
            assert!(stamp.thumbnail_not_older(&meta));
            stamp.unix.2 += 1;
            assert!(!stamp.thumbnail_not_older(&meta), "same mtime key cannot bless older ctime thumbnail");
        }
    }

    #[test]
    fn w52_recording_ebml_checks_bounded_siblings_after_first_block() {
        use std::io::Cursor;
        let valid = |bytes: &[u8]| clip_has_media_payload(&mut Cursor::new(bytes));
        let header = [0x1a, 0x45, 0xdf, 0xa3, 0x80];
        let segment_unknown = [0x18, 0x53, 0x80, 0x67, 0xff];
        // One structural block: track 1, two-byte timecode, flags, sample byte.
        let block = [0xa3, 0x85, 0x81, 0, 0, 0, 1];
        let cluster = [0x1f, 0x43, 0xb6, 0x75, 0x87];
        let whole = [&header[..], &segment_unknown, &cluster, &block].concat();
        assert!(valid(&whole));
        let finite_segment = [0x18, 0x53, 0x80, 0x67, 0x8c];
        assert!(valid(&[&header[..], &finite_segment, &cluster, &block].concat()));
        let truncated_next = [0x1f, 0x43, 0xb6, 0x75, 0x87, 0xa3];
        assert!(!valid(&[whole.as_slice(), &truncated_next].concat()));
        let cluster_unknown = [0x1f, 0x43, 0xb6, 0x75, 0xff];
        let indefinite = [&header[..], &segment_unknown, &cluster_unknown, &block].concat();
        assert!(valid(&indefinite));
        assert!(valid(&[indefinite.as_slice(), &cluster, &block].concat()));
        assert!(!valid(&[indefinite.as_slice(), &[0xa3, 0x85, 0x81]].concat()),
            "first complete sample cannot mask a truncated next block");
        let invalid_track = [0xa3, 0x85, 0x01, 0, 0, 0, 1];
        assert!(!valid(&[&header[..], &segment_unknown, &cluster, &invalid_track].concat()));
        // The bounded outer probe does not claim decoder/ownership validity.
        assert!(!valid(&[&header[..], &segment_unknown, &cluster[..4]].concat()));
    }

    #[test]
    fn w52_recording_huge_duration_does_not_wrap_or_round_past_limit() {
        use std::io::Cursor;
        let movie = |scale: u32, ticks: u64| {
            let mut mvhd = vec![0; 32];
            mvhd[0] = 1;
            mvhd[20..24].copy_from_slice(&scale.to_be_bytes());
            mvhd[24..32].copy_from_slice(&ticks.to_be_bytes());
            mp4_fixture_box(b"moov", &mp4_fixture_box(b"mvhd", &mvhd))
        };
        let max = u64::from(u32::MAX);
        assert_eq!(clip_duration_secs(&mut Cursor::new(movie(1, max))), Some(u32::MAX));
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(movie(1, max))), Some(max * 1000));
        for ticks in [max + 1, u64::MAX] {
            assert_eq!(clip_duration_secs(&mut Cursor::new(movie(1, ticks))), None);
            assert_eq!(clip_trim_limit_ms(&mut Cursor::new(movie(1, ticks))), None);
        }
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(movie(1000, 29_999))), Some(29_999));
        assert_eq!(clip_duration_secs(&mut Cursor::new(movie(1000, 29_999))), Some(30));
    }

    #[test]
    fn w52_ebml_index_requires_unique_valid_timing_declarations() {
        use std::io::Cursor;
        let element = |tag: &[u8], body: &[u8]| {
            assert!(body.len() < 127);
            [tag, &[(0x80 | body.len()) as u8], body].concat()
        };
        let mkv = |info: &[u8]| {
            [&[0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x18, 0x53, 0x80, 0x67, 0xff][..],
                &element(&[0x15, 0x49, 0xa9, 0x66], info)].concat()
        };
        let duration = element(&[0x44, 0x89], &1500.0f32.to_be_bytes());
        let other_duration = element(&[0x44, 0x89], &3000.0f64.to_be_bytes());
        let scale = element(&[0x2a, 0xd7, 0xb1], &2_000_000u32.to_be_bytes());
        let other_scale = element(&[0x2a, 0xd7, 0xb1], &4_000_000u64.to_be_bytes());
        let assert_bounds = |info: &[u8], trim, display| {
            let bytes = mkv(info);
            assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&bytes)), trim);
            assert_eq!(clip_duration_secs(&mut Cursor::new(&bytes)), display);
        };
        assert_bounds(&duration, Some(1500), Some(2)); // omitted scale uses 1 ms
        assert_bounds(&[duration.as_slice(), &scale].concat(), Some(3000), Some(3));
        assert_bounds(&[other_scale.as_slice(), &duration].concat(), Some(6000), Some(6));
        for (value, trim, display) in [(1_000u32, 1, 1), (1_000_000_000, 1_500_000, 1500)] {
            let edge_scale = element(&[0x2a, 0xd7, 0xb1], &value.to_be_bytes());
            assert_bounds(&[duration.as_slice(), &edge_scale].concat(), Some(trim), Some(display));
        }
        assert_bounds(&scale, None, None);
        for info in [
            [duration.as_slice(), &duration].concat(),
            [duration.as_slice(), &other_duration].concat(),
            [scale.as_slice(), &duration, &scale].concat(),
            [scale.as_slice(), &duration, &other_scale].concat(),
        ] {
            assert_bounds(&info, None, None);
        }
        for body in [&[][..], &[1; 9][..], &[0][..],
            &999u32.to_be_bytes(), &1_000_000_001u32.to_be_bytes()] {
            let malformed = element(&[0x2a, 0xd7, 0xb1], body);
            assert_bounds(&[duration.as_slice(), &malformed].concat(), None, None);
        }
        for body in [&[][..], &[0; 7][..], &f64::NAN.to_be_bytes(),
            &f64::INFINITY.to_be_bytes(), &0.0f64.to_be_bytes()] {
            assert_bounds(&element(&[0x44, 0x89], body), None, None);
        }
    }

    #[test]
    fn w52_ebml_index_returns_unknown_if_bounded_info_walk_is_incomplete() {
        use std::io::Cursor;
        let mkv = |info: &[u8]| {
            assert!(info.len() < 16_383);
            let size = (0x4000 | info.len() as u16).to_be_bytes();
            [&[0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x18, 0x53, 0x80, 0x67, 0xff,
                0x15, 0x49, 0xa9, 0x66][..], &size, info].concat()
        };
        let duration = [&[0x44, 0x89, 0x84][..], &1500.0f32.to_be_bytes()].concat();
        let scale = [&[0x2a, 0xd7, 0xb1, 0x84][..], &2_000_000u32.to_be_bytes()].concat();
        let void = [0xec, 0x80]; // valid zero-byte Void child
        // Three outer elements plus 253 Info children exhaust 256 steps exactly.
        let exact = [&duration[..], &void.repeat(252)].concat();
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(mkv(&exact))), Some(1500));
        assert_eq!(clip_duration_secs(&mut Cursor::new(mkv(&exact))), Some(2));
        for tail in [&void[..], duration.as_slice(), scale.as_slice()] {
            let incomplete = mkv(&[exact.as_slice(), tail].concat());
            assert_eq!(clip_trim_limit_ms(&mut Cursor::new(&incomplete)), None);
            assert_eq!(clip_duration_secs(&mut Cursor::new(&incomplete)), None);
        }
        let complete = mkv(&exact);
        let truncated = &complete[..complete.len()-1];
        assert_eq!(clip_trim_limit_ms(&mut Cursor::new(truncated)), None);
        assert_eq!(clip_duration_secs(&mut Cursor::new(truncated)), None);
    }

    #[cfg(unix)]
    #[test]
    fn w52_recording_index_accepts_only_the_current_thumbnail_generation() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempMediaDir::new("clip-thumb-generation");
        let src = tmp.write_file("recordings/aurora_clip_42_100.mp4", &indexed_movie(4, 1));
        let root = tmp.path().join("recordings");
        let m = fs::metadata(src).unwrap();
        let name = |ns| recording_thumbnail_cache_key(m.dev(), m.ino(), m.len(),
            (m.mtime(), m.mtime_nsec()), (m.ctime(), ns));
        let legacy = format!("thumb_{}_{}_{}_{}_{}.jpg", m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec());
        let put = |key: &str| tmp.write_file(&format!("recordings/.thumbnails/{key}"), b"fixture");
        let indexed = || {
            let items = scan_recordings_dir(&root, Some(42)).unwrap();
            assert_eq!(items.len(), 1);
            items[0].thumbnail_path.clone()
        };
        put(&legacy);
        put(&name(m.ctime_nsec() ^ 1));
        assert_eq!(indexed(), None);
        let current = put(&name(m.ctime_nsec()));
        assert_eq!(indexed(), Some(fs::canonicalize(current).unwrap()));
    }

    #[test]
    fn g17_media_manager_indexes_trimmed_clip_without_duplicating_or_mutating_source() {
        let tmp = TempMediaDir::new("trim-index");
        let source_bytes = indexed_movie(4, 1);
        let output_bytes = indexed_movie(2, 2);
        let src = tmp.write_file("recordings/aurora_clip_42_100.mp4", &source_bytes);
        let cut = tmp.write_file("recordings/aurora_clip_42_100_trim_1_3.mp4", &output_bytes);
        let outside = tmp.write_file("outside/unrelated.mp4", b"unchanged");
        tmp.write_file("recordings/empty.mp4", b"");
        tmp.write_file("recordings/damaged.mp4", &output_bytes[..output_bytes.len()-1]);
        tmp.write_file("recordings/metadata-only.mp4", &output_bytes[..output_bytes.len()-12]);
        tmp.write_file("recordings/.trim-partial.tmp", &output_bytes);
        let root = tmp.path().join("recordings");
        #[cfg(unix)]
        fs::hard_link(&cut, root.join("aurora_clip_42_100_trim_1_3_alias.mp4")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = fs::metadata(&root).unwrap().permissions();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
            let in_read_only_dir = scan_recordings_dir(&root, None);
            fs::set_permissions(&root, permissions).unwrap();
            assert_eq!(in_read_only_dir.unwrap().len(), 2);
        }
        let scan = || scan_recordings_dir(&root, None).unwrap();
        let items = scan();
        assert_eq!(items, scan());
        assert_eq!(items.len(), 2);
        for (p, seconds) in [(&src, 4), (&cut, 2)] {
            let expected = fs::canonicalize(p).unwrap();
            assert!(items.iter().any(|i| i.file_path == expected && i.duration_secs == Some(seconds)));
        }
        assert!(scan_media_roots(None, Some(&tmp.path().join("absent")), None).is_empty());
        assert_eq!(fs::read(src).unwrap(), source_bytes);
        assert_eq!(fs::read(cut).unwrap(), output_bytes);
        assert_eq!(fs::read(outside).unwrap(), b"unchanged");
    }

    #[test]
    fn scan_recordings_dir_indexes_clips_skips_ring_and_rejects_symlinks() {
        let tmp = TempMediaDir::new("scan-recordings");
        let rec_root = tmp.path().join("recordings");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&rec_root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let clip_a = tmp.write_file("recordings/aurora_clip_70300_1700000100.mp4", &indexed_movie(2, 0));
        let replay_a = tmp.write_file("recordings/aurora_replay_70300_1700000200.mkv", &indexed_movie(2, 1));
        let _clip_b = tmp.write_file("recordings/aurora_clip_553420_1700000300.mp4", &indexed_movie(2, 2));
        let _hidden_part = tmp.write_file("recordings/.aurora_clip_70300_1700000400.part.mkv", &indexed_movie(2, 5));
        // A valid-looking finished stage container is still not published.
        let _visible_part = tmp.write_file("recordings/aurora_clip_70300_1700000400.part.mkv", &indexed_movie(2, 6));
        let _visible_tmp = tmp.write_file("recordings/aurora_replay_70300_1700000400.tmp.mp4", &indexed_movie(2, 7));
        let _ring_seg = tmp.write_file("recordings/.ring/ring_1000_000001.ts", b"ts-seg");
        let outside_clip = tmp.write_file("outside/escape.mp4", b"outside-mp4");

        let link_clip = rec_root.join("aurora_clip_70300_1700000500.mp4");
        let link_root = tmp.path().join("link_recordings");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_clip, &link_clip).expect("symlink clip");
            std::os::unix::fs::symlink(&rec_root, &link_root).expect("symlink root");
        }
        #[cfg(windows)]
        {
            let _ = std::os::windows::fs::symlink_file(&outside_clip, &link_clip);
            let _ = std::os::windows::fs::symlink_dir(&rec_root, &link_root);
        }

        if link_root.exists() {
            assert!(matches!(
                scan_recordings_dir(&link_root, None),
                Err(MediaError::SymlinkEscape(_))
            ));
        }

        let import = tmp.write_file("recordings/import.mp4", &indexed_movie(2, 3));
        let global = scan_recordings_dir(&rec_root, Some(0)).expect("scan global media page");
        assert_eq!(global.len(), 4);
        assert!(global.iter().any(|clip| clip.app_id.is_none() && clip.file_path == fs::canonicalize(&import).unwrap()));
        let all_clips = scan_recordings_dir(&rec_root, None).expect("scan all recordings");
        assert_eq!(all_clips.len(), global.len());
        assert!(all_clips.iter().all(|c| c.local_only && c.kind == MediaKind::Clip));

        let vvvvvv_clips = scan_recordings_dir(&rec_root, Some(70300)).expect("scan app 70300");
        assert_eq!(vvvvvv_clips.len(), 2);
        assert_eq!(vvvvvv_clips[0].file_path, fs::canonicalize(&replay_a).unwrap());
        assert_eq!(vvvvvv_clips[1].file_path, fs::canonicalize(&clip_a).unwrap());
        assert_eq!(vvvvvv_clips[0].captured_epoch_secs, 1_700_000_200);

        // Merge screenshots + recordings cleanly via scan_media_roots.
        let shots_root = tmp.path().join("shots");
        let _shot = tmp.write_file("shots/70300/20260415183045_1.png", b"png");
        let merged = scan_media_roots(Some(&shots_root), Some(&rec_root), Some(70300));
        assert_eq!(merged.len(), 3);
        assert_eq!(
            merged.iter().filter(|i| i.kind == MediaKind::Screenshot).count(),
            1
        );
        assert_eq!(
            merged.iter().filter(|i| i.kind == MediaKind::Clip).count(),
            2
        );
    }

    #[test]
    fn recording_scope_keeps_game_when_capture_time_cannot_be_represented() {
        use std::ffi::OsStr;
        let huge = u64::MAX;
        assert!(UNIX_EPOCH.checked_add(std::time::Duration::from_secs(huge)).is_none());
        let name = OsStr::new("aurora_clip_42_18446744073709551615.mp4");
        assert_eq!(recording_in_scope(name, Some(42)), Some((Some(42), None)));
        assert_eq!(recording_in_scope(name, Some(99)), None);
        assert_eq!(
            recording_in_scope(OsStr::new("aurora_clip_42_1700000000.mp4"), Some(42)),
            Some((Some(42), Some(1_700_000_000)))
        );
    }

    #[test]
    fn refresh_keeps_same_second_recordings_and_sorts_invalid_time_by_mtime() {
        use std::time::Duration;
        let tmp = TempMediaDir::new("m46r-recording-refresh");
        let root = tmp.path().join("recordings");
        let clips = [
            "aurora_clip_42_1700000000_a.mp4",
            "aurora_clip_42_1700000000_b.mp4",
            "aurora_clip_42_18446744073709551615.mp4",
            "aurora_clip_42_0.mp4",
        ];
        for index in [1, 0, 2, 3] {
            let path = tmp.write_file(&format!("recordings/{}", clips[index]), &indexed_movie(2, index as u8));
            if index >= 2 {
                let time = if index == 2 {
                    UNIX_EPOCH + Duration::from_secs(1_699_999_999)
                } else {
                    UNIX_EPOCH - Duration::from_secs(1)
                };
                fs::OpenOptions::new().write(true).open(path).unwrap()
                    .set_times(fs::FileTimes::new().set_modified(time)).unwrap();
            }
        }
        tmp.write_file("recordings/aurora_clip_43_1700000001.mp4", &indexed_movie(2, 4));
        tmp.write_file("recordings/aurora_clip_42_1700000001.tmp.mp4", &indexed_movie(2, 5));

        let scan = || scan_recordings_dir(&root, Some(42)).unwrap();
        let before = scan();
        assert_eq!(before, scan(), "fast rescan must not change stable rows");
        let names = |rows: &[LocalMediaItem]| rows.iter().map(|i| {
            i.file_path.file_name().unwrap().to_str().unwrap().to_owned()
        }).collect::<Vec<_>>();
        assert_eq!(names(&before), clips);
        assert_eq!(
            before.iter().map(|i| i.captured_epoch_secs).collect::<Vec<_>>(),
            [1_700_000_000, 1_700_000_000, 1_699_999_999, 0]
        );
        assert!(before.iter().all(|i| {
            i.app_id == Some(42) && i.local_only && i.thumbnail_path.is_none()
        }));
        assert_ne!(before[0].id, before[1].id);

        fs::remove_file(&before[0].file_path).unwrap();
        let after = scan();
        assert_eq!(names(&after), clips[1..]);
        assert_eq!(after[0].id, before[1].id, "remaining same-second row keeps its ID");
    }

    #[test]
    fn same_name_screenshots_keep_independent_thumbnail_and_filter_state() {
        let tmp = TempMediaDir::new("m46r-screenshot-refresh");
        let root = tmp.path().join("shots");
        let leaf = "20260415183045_1.png";
        let a = tmp.write_file(&format!("shots/42/{leaf}"), b"a");
        let b = tmp.write_file(&format!("shots/43/{leaf}"), b"b");
        let thumb = tmp.write_file(&format!("shots/42/thumbnails/{leaf}"), b"preview");
        let shots = scan_screenshot_dir(&root).unwrap();
        assert_eq!(shots.len(), 2);
        assert_eq!(shots[0].captured_epoch_secs, shots[1].captured_epoch_secs);
        assert_ne!(shots[0].id, shots[1].id);
        assert_eq!(shots[0].file_path, fs::canonicalize(&a).unwrap());
        assert_eq!(shots[0].thumbnail_path, Some(fs::canonicalize(&thumb).unwrap()));
        assert_eq!(shots[1].file_path, fs::canonicalize(&b).unwrap());
        assert_eq!(shots[1].thumbnail_path, None);

        fs::remove_file(&thumb).unwrap();
        let again = scan_media_roots(Some(&root), None, Some(42));
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, shots[0].id);
        assert_eq!(again[0].thumbnail_path, None);
        assert_eq!(query_media(&shots, &MediaFilter {
            app_id: Some(43), kind: Some(MediaKind::Screenshot), ..Default::default()
        }), vec![shots[1].clone()]);
    }
}
