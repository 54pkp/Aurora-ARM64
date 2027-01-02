//! Managed on-demand local cache for authenticated owned startup movies.
//!
//! Files are strictly partitioned by 64-bit owner, community item ID, and
//! canonical asset version (`items/<app_id>/<file>`). Downloads validate HTTPS
//! Steam CDN origin, redirects, peer IP, bounded size, and container structure
//! before staging atomically. Failed, cancelled, or switched-account downloads
//! never overwrite an existing intact clip or leak across logins.

use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Matches `crates/video/src/webm.rs::BYTES`: bounded startup movie budget.
pub(crate) const MAX_MOVIE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_RECEIPT_BYTES: u64 = 64 * 1024;
const MAX_OFFLINE_ITEMS: usize = 128;
const MAX_CONCURRENT_DOWNLOADS: usize = 2;
/// A current admitted movie request can fail before any job exists. Distinguish
/// capacity from other denials so UI never invents a queue or promises a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadRejection {
    NotCurrent,
    AlreadyDownloading,
    AlreadyCached,
    NoSlot,
}


const MAX_MOVIE_DURATION_SECS: f64 = 60.5;
const SCHEMA_VERSION: u32 = 1;

const CDN_PREFIXES: [&str; 3] = [
    "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/",
    "https://shared.akamai.steamstatic.com/community_assets/images/",
    "https://shared.fastly.steamstatic.com/community_assets/images/",
];

static NEXT_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_TICKET_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LoginScope {
    pub(crate) owner: u64,
    pub(crate) epoch: u64,
}

impl LoginScope {
    pub(crate) fn new(owner: u64, epoch: u64) -> Option<Self> {
        (owner != 0 && epoch != 0).then_some(Self { owner, epoch })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum MediaFormat {
    Mp4,
    Webm,
}

impl MediaFormat {
    pub(crate) fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
        }
    }

    pub(crate) fn from_canonical_path(path: &str) -> Option<Self> {
        if path.ends_with(".mp4") {
            Some(Self::Mp4)
        } else if path.ends_with(".webm") {
            Some(Self::Webm)
        } else {
            None
        }
    }

    /// `video::Player::new_local` currently decodes verified H.264/AAC MP4
    /// via `aurora_local_codec`. WebM assets are still cached and integrity-
    /// verified on disk, falling back to verified HTTPS streaming while online.
    pub(crate) fn local_player_supported(self) -> bool {
        verified_status(self) == CacheStatus::Downloaded
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CacheStatus {
    NotDownloaded,
    Downloading,
    Downloaded,
    /// Verified bytes, but not locally decodable on this build.
    CachedOnly,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfflineStatus { Unconfirmed, Missing, NoLocalDecoder, Playable }

fn verified_readout(format: MediaFormat, local_decoder: bool) -> (CacheStatus, OfflineStatus) {
    if format == MediaFormat::Mp4 && local_decoder {
        (CacheStatus::Downloaded, OfflineStatus::Playable)
    } else {
        (CacheStatus::CachedOnly, OfflineStatus::NoLocalDecoder)
    }
}

fn verified_status(format: MediaFormat) -> CacheStatus {
    verified_readout(format, video::local_decode_available()).0
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AssetKey {
    pub(crate) owner: u64,
    pub(crate) item_id: u64,
    pub(crate) version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AssetSpec {
    pub(crate) owner: u64,
    pub(crate) item_id: u64,
    pub(crate) app_id: model::AppId,
    /// Canonical CDN-independent asset version: `items/<app_id>/<file>`.
    pub(crate) version: String,
    pub(crate) format: MediaFormat,
    /// Canonical validated official HTTPS Steam CDN URL.
    pub(crate) source_url: String,
    /// Sanitized title persisted for offline readback.
    pub(crate) name: String,
    /// Optional validated official HTTPS Steam CDN thumbnail URL.
    pub(crate) thumbnail: Option<String>,
}

impl AssetSpec {
    pub(crate) fn from_parts(
        owner: u64,
        item_id: u64,
        app_id: model::AppId,
        raw_url: &str,
        raw_name: &str,
        raw_thumbnail: Option<&str>,
    ) -> Option<Self> {
        if owner == 0 || item_id == 0 || app_id == 0 {
            return None;
        }
        let (version, format, source_url) = canonical_version(app_id, raw_url)?;
        let name = sanitize_title(raw_name);
        let thumbnail = raw_thumbnail
            .and_then(|thumb| model::art::startup_movie_art_url(app_id, thumb));
        Some(Self {
            owner,
            item_id,
            app_id,
            version,
            format,
            source_url,
            name,
            thumbnail,
        })
    }

    pub(crate) fn from_item(owner: u64, item: &model::ProfileItemChoice) -> Option<Self> {
        let thumb = (!item.image.is_empty()).then_some(item.image.as_str());
        Self::from_parts(owner, item.id, item.app_id, &item.movie, &item.name, thumb)
    }

    pub(crate) fn key(&self) -> AssetKey {
        AssetKey {
            owner: self.owner,
            item_id: self.item_id,
            version: self.version.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedClip {
    pub(crate) owner: u64,
    pub(crate) item_id: u64,
    pub(crate) app_id: model::AppId,
    pub(crate) version: String,
    pub(crate) format: MediaFormat,
    pub(crate) source_url: String,
    pub(crate) name: String,
    pub(crate) thumbnail: Option<String>,
    pub(crate) path: PathBuf,
    pub(crate) len: u64,
    pub(crate) sha256: String,
    pub(crate) cached_at_unix: u64,
}

// A cheap invalidation hint for repaint/readout only. Playback opens a pinned
// descriptor and verifies the complete digest independently. An unavailable or
// changed stamp never certifies a file; the next read must check the digest.
#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    change: (u64, u64, i64, i64),
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) { return None; }
    Some(FileStamp {
        len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok(),
        #[cfg(unix)]
        change: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        },
    })
}

type ClipStamp = (FileStamp, FileStamp);

fn clip_stamp(root: &Path, key: &AssetKey, format: MediaFormat) -> Option<ClipStamp> {
    let dir = owner_dir(root, key.owner);
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() || is_symlink_or_reparse(&meta) { return None; }
    Some((
        file_stamp(&dir.join(receipt_filename(key.item_id, &key.version)))?,
        file_stamp(&dir.join(media_filename(key.item_id, &key.version, format)))?,
    ))
}

impl VerifiedClip {
    pub(crate) fn to_profile_choice(&self) -> model::ProfileItemChoice {
        model::ProfileItemChoice {
            id: self.item_id,
            name: self.name.clone(),
            image: self.thumbnail.clone().unwrap_or_default(),
            app_id: self.app_id,
            large: self.thumbnail.clone().unwrap_or_default(),
            movie: self.source_url.clone(),
            app_name: String::new(),
        }
    }

    pub(crate) fn open_verified_file(&self) -> std::io::Result<File> {
        let file = open_regular_readonly(&self.path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() != self.len || self.len == 0 || self.len > MAX_MOVIE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Cached startup movie metadata changed",
            ));
        }
        Ok(file)
    }

    pub(crate) fn verify_bytes_digest(&self, bytes: &[u8]) -> bool {
        bytes.len() as u64 == self.len && sha256_hex(bytes) == self.sha256
    }

    pub(crate) fn file_stat_matches(&self) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return false;
        };
        !is_symlink_or_reparse(&meta) && meta.is_file() && meta.len() == self.len
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Receipt {
    schema_version: u32,
    owner: u64,
    item_id: u64,
    app_id: model::AppId,
    version: String,
    format: MediaFormat,
    source_url: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    thumbnail: Option<String>,
    file_name: String,
    len: u64,
    sha256: String,
    cached_at_unix: u64,
}

impl Receipt {
    fn validate(&self, expected_owner: u64) -> Option<String> {
        if self.schema_version != SCHEMA_VERSION
            || expected_owner == 0
            || self.owner != expected_owner
            || self.item_id == 0
            || self.app_id == 0
            || self.len == 0
            || self.len > MAX_MOVIE_BYTES
            || !is_valid_sha256_hex(&self.sha256)
        {
            return None;
        }
        let (canonical, format, canonical_url) = canonical_version(self.app_id, &self.source_url)?;
        if canonical != self.version || format != self.format {
            return None;
        }
        if self.file_name != media_filename(self.item_id, &self.version, self.format) {
            return None;
        }
        Some(canonical_url)
    }

    fn validated_thumbnail(&self) -> Option<String> {
        self.thumbnail
            .as_deref()
            .and_then(|thumb| model::art::startup_movie_art_url(self.app_id, thumb))
    }
}

/// Canonicalize an owned startup movie URL into its CDN-independent version key
/// (`items/<app_id>/<file>`), media format, and canonical HTTPS URL.
pub(crate) fn canonical_version(
    app_id: model::AppId,
    raw_url: &str,
) -> Option<(String, MediaFormat, String)> {
    let url = model::art::startup_movie_url(app_id, raw_url)?;
    let canonical = CDN_PREFIXES
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))?;
    let format = MediaFormat::from_canonical_path(canonical)?;
    // Keep parity with playback's admitted source filter.
    super::playback::source(&url)?;
    Some((canonical.to_owned(), format, url))
}

fn same_canonical_url(raw: &str, app_id: model::AppId, expected_version: &str) -> bool {
    canonical_version(app_id, raw).is_some_and(|(canon, _, _)| canon == expected_version)
}

fn sanitize_title(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        i18n::t!("Startup movie").to_owned()
    } else {
        trimmed.chars().take(160).collect()
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for &b in digest.iter() {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn version_tag(version: &str) -> String {
    let digest = Sha256::digest(version.as_bytes());
    let mut out = String::with_capacity(16);
    for &b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn owner_dir(root: &Path, owner: u64) -> PathBuf {
    root.join(format!("u-{owner}"))
}

fn media_filename(item_id: u64, version: &str, format: MediaFormat) -> String {
    format!("clip-{item_id}-{}.{}", version_tag(version), format.ext())
}

fn receipt_filename(item_id: u64, version: &str) -> String {
    format!("meta-{item_id}-{}.json", version_tag(version))
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & 0x0400) != 0 {
            return true;
        }
    }
    false
}

fn open_regular_readonly(path: &Path) -> std::io::Result<File> {
    let pre = std::fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&pre) || !pre.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Cache entry must be a regular file",
        ));
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Opened cache entry is not a regular file",
        ));
    }
    Ok(file)
}

fn ensure_safe_dir(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Cache directory cannot be a symlink or file",
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(path)?;
            let meta = std::fs::symlink_metadata(path)?;
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Created cache directory is unsafe",
                ));
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Atomically stage and replace `final_name` inside `dir`. On any failure,
/// only the unique staging `.part` file is removed; an existing intact target
/// file is never truncated or deleted before atomic rename succeeds.
fn atomic_write_file(dir: &Path, final_name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let seq = NEXT_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_path = dir.join(format!(".stage-{}-{seq}.part", std::process::id()));
    let target_path = dir.join(final_name);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&stage_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&stage_path);
        return Err(err);
    }
    if let Ok(meta) = std::fs::symlink_metadata(&target_path)
        && is_symlink_or_reparse(&meta)
    {
        let _ = std::fs::remove_file(&stage_path);
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Refusing to replace symlink target",
        ));
    }
    if let Err(err) = std::fs::rename(&stage_path, &target_path) {
        let _ = std::fs::remove_file(&stage_path);
        return Err(err);
    }
    Ok(())
}

fn file_matches_digest(path: &Path, expected_len: u64, expected_sha256: &str) -> bool {
    let Ok(mut file) = open_regular_readonly(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if meta.len() != expected_len || expected_len == 0 || expected_len > MAX_MOVIE_BYTES {
        return false;
    }
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 32 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                if total > expected_len {
                    return false;
                }
                hasher.update(&buf[..n]);
            }
            Err(_) => return false,
        }
    }
    if total != expected_len {
        return false;
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for &b in digest.iter() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex == expected_sha256
}

// ---------------------------------------------------------------- container validation

fn ebml_vint(input: &mut &[u8], is_id: bool) -> Result<(u64, bool), &'static str> {
    let head = *input.first().ok_or("Truncated WebM header")?;
    let n = head.leading_zeros() as usize + 1;
    if n > if is_id { 4 } else { 8 } {
        return Err("Invalid WebM VINT");
    }
    let bytes = input.get(..n).ok_or("Truncated WebM VINT")?;
    let mut value = if is_id {
        u64::from(head)
    } else {
        u64::from(head) & (0xffu64 >> n)
    };
    for &b in &bytes[1..] {
        value = (value << 8) | u64::from(b);
    }
    *input = &input[n..];
    Ok((value, !is_id && value == ((1u64 << (7 * n)) - 1)))
}

fn ebml_element<'a>(
    input: &mut &'a [u8],
    budget: &mut usize,
) -> Result<(u64, &'a [u8]), &'static str> {
    *budget = budget.checked_sub(1).ok_or("WebM element budget exceeded")?;
    let (id, _) = ebml_vint(input, true)?;
    let (len, open) = ebml_vint(input, false)?;
    let size = if open && id == 0x1853_8067 {
        input.len()
    } else if open {
        return Err("Unexpected open-sized WebM element");
    } else {
        usize::try_from(len).map_err(|_| "WebM element length overflow")?
    };
    let rem: &'a [u8] = *input;
    let body = rem.get(..size).ok_or("Truncated WebM element")?;
    *input = &rem[size..];
    Ok((id, body))
}

/// Validate complete downloaded bytes against container structure before
/// committing to disk. Never trust HTTP headers or file extension alone.
pub(crate) fn validate_media_bytes(format: MediaFormat, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_MOVIE_BYTES {
        return Err("Startup movie size out of bounds");
    }
    match format {
        MediaFormat::Mp4 => {
            let movie =
                video::mp4::parse_movie(bytes).map_err(|_| "Invalid MP4 startup movie container")?;
            let track = movie
                .video()
                .ok_or("MP4 startup movie has no supported H.264 video track")?;
            if track.samples.is_empty()
                || track.timescale == 0
                || track.duration == 0
                || track.width == 0
                || track.height == 0
                || track.width > 1920
                || track.height > 1920
            {
                return Err("MP4 startup movie video track metadata invalid");
            }
            let duration = track.duration as f64 / track.timescale as f64;
            if !duration.is_finite() || duration <= 0.0 || duration > MAX_MOVIE_DURATION_SECS {
                return Err("MP4 startup movie duration out of bounds");
            }
            for sample in &track.samples {
                if sample.size == 0
                    || sample
                        .offset
                        .checked_add(sample.size)
                        .is_none_or(|end| end > bytes.len())
                {
                    return Err("MP4 startup movie sample range invalid");
                }
            }
            Ok(())
        }
        MediaFormat::Webm => {
            let mut root = bytes;
            let mut budget = 16_384usize;
            let (id, mut header) = ebml_element(&mut root, &mut budget)?;
            if id != 0x1a45_dfa3 {
                return Err("Missing WebM EBML header");
            }
            let mut doc_type = None;
            while !header.is_empty() {
                let (eid, body) = ebml_element(&mut header, &mut budget)?;
                if eid == 0x4282 {
                    doc_type = Some(body);
                }
            }
            if doc_type != Some(&b"webm"[..]) {
                return Err("Container is not WebM");
            }
            let (seg_id, mut seg) = ebml_element(&mut root, &mut budget)?;
            if seg_id != 0x1853_8067 || !root.is_empty() || seg.is_empty() {
                return Err("Invalid WebM Segment");
            }
            let (mut saw_info, mut saw_tracks, mut saw_cluster) = (false, false, false);
            while !seg.is_empty() {
                let (eid, body) = ebml_element(&mut seg, &mut budget)?;
                match eid {
                    0x1549_a966 => saw_info |= !body.is_empty(),
                    0x1654_ae6b => saw_tracks |= !body.is_empty(),
                    0x1f43_b675 => saw_cluster |= !body.is_empty(),
                    _ => {}
                }
                if saw_info && saw_tracks && saw_cluster {
                    return Ok(());
                }
            }
            Err("Incomplete WebM startup movie")
        }
    }
}

// ---------------------------------------------------------------- disk store

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_receipt_file(path: &Path, expected_owner: u64) -> Option<Receipt> {
    let file = open_regular_readonly(path).ok()?;
    let meta = file.metadata().ok()?;
    if meta.len() == 0 || meta.len() > MAX_RECEIPT_BYTES {
        return None;
    }
    let mut raw = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_RECEIPT_BYTES {
        return None;
    }
    let receipt: Receipt = serde_json::from_slice(&raw).ok()?;
    receipt.validate(expected_owner)?;
    Some(receipt)
}

fn clip_from_receipt(dir: &Path, receipt: Receipt, expected_owner: u64) -> Option<VerifiedClip> {
    let canonical_url = receipt.validate(expected_owner)?;
    let media_path = dir.join(&receipt.file_name);
    let meta = std::fs::symlink_metadata(&media_path).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() || meta.len() != receipt.len {
        return None;
    }
    if !file_matches_digest(&media_path, receipt.len, &receipt.sha256) { return None; }
    let thumbnail = receipt.validated_thumbnail();
    Some(VerifiedClip {
        owner: receipt.owner,
        item_id: receipt.item_id,
        app_id: receipt.app_id,
        version: receipt.version,
        format: receipt.format,
        source_url: canonical_url,
        name: sanitize_title(&receipt.name),
        thumbnail,
        path: media_path,
        len: receipt.len,
        sha256: receipt.sha256,
        cached_at_unix: receipt.cached_at_unix,
    })
}

/// Inspect the on-disk receipt and regular media file for one exact
/// `(owner, item_id, app_id, version)` specification.
pub(crate) fn inspect_verified_clip(root: &Path, spec: &AssetSpec) -> Option<VerifiedClip> {
    if spec.owner == 0 || spec.item_id == 0 || spec.app_id == 0 {
        return None;
    }
    let dir = owner_dir(root, spec.owner);
    let dir_meta = std::fs::symlink_metadata(&dir).ok()?;
    if is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
        return None;
    }
    let meta_path = dir.join(receipt_filename(spec.item_id, &spec.version));
    let receipt = read_receipt_file(&meta_path, spec.owner)?;
    if receipt.item_id != spec.item_id
        || receipt.app_id != spec.app_id
        || receipt.version != spec.version
        || receipt.format != spec.format
    {
        return None;
    }
    clip_from_receipt(&dir, receipt, spec.owner)
}

/// Validate complete bytes and commit them atomically under `<root>/u-<owner>/`.
/// Any failure leaves previously intact clips and receipts untouched.
pub(crate) fn commit_verified_bytes(
    root: &Path,
    spec: &AssetSpec,
    bytes: &[u8],
) -> Result<VerifiedClip, String> {
    commit_downloaded_bytes(root, spec, bytes, None)
}

// A validated, immutable version is preserved unless this exact digest already
// failed in the active local decoder. A user retry may replace that bad copy.
fn commit_downloaded_bytes(
    root: &Path, spec: &AssetSpec, bytes: &[u8], rejected_sha: Option<&str>,
) -> Result<VerifiedClip, String> {
    let (canonical, format, canonical_url) = canonical_version(spec.app_id, &spec.source_url)
        .ok_or_else(|| "Unverified startup movie source URL".to_owned())?;
    if spec.owner == 0 || spec.item_id == 0 || canonical != spec.version || format != spec.format {
        return Err("Startup movie identity mismatch".to_owned());
    }
    validate_media_bytes(spec.format, bytes).map_err(str::to_owned)?;

    // Valid, immutable versions must not be replaced by a later response.
    // Failure to write a different/new receipt cannot damage the last good clip.
    if let Some(existing) = inspect_verified_clip(root, spec)
        && rejected_sha != Some(existing.sha256.as_str()) { return Ok(existing); }
    let len = bytes.len() as u64;
    let sha256 = sha256_hex(bytes);
    let file_name = media_filename(spec.item_id, &spec.version, spec.format);
    let meta_name = receipt_filename(spec.item_id, &spec.version);

    ensure_safe_dir(root).map_err(|_| "Startup movie cache root unavailable".to_owned())?;
    let dir = owner_dir(root, spec.owner);
    ensure_safe_dir(&dir).map_err(|_| "Owner startup movie cache directory unavailable".to_owned())?;

    let media_path = dir.join(&file_name);
    if !file_matches_digest(&media_path, len, &sha256) {
        atomic_write_file(&dir, &file_name, bytes)
            .map_err(|_| "Failed to commit startup movie media file".to_owned())?;
    }

    let receipt = Receipt {
        schema_version: SCHEMA_VERSION,
        owner: spec.owner,
        item_id: spec.item_id,
        app_id: spec.app_id,
        version: spec.version.clone(),
        format: spec.format,
        source_url: canonical_url,
        name: sanitize_title(&spec.name),
        thumbnail: spec
            .thumbnail
            .as_deref()
            .and_then(|thumb| model::art::startup_movie_art_url(spec.app_id, thumb)),
        file_name,
        len,
        sha256,
        cached_at_unix: now_unix_secs(),
    };
    let receipt_bytes =
        serde_json::to_vec(&receipt).map_err(|_| "Failed to encode cache receipt".to_owned())?;
    atomic_write_file(&dir, &meta_name, &receipt_bytes)
        .map_err(|_| "Failed to commit startup movie cache receipt".to_owned())?;

    inspect_verified_clip(root, spec)
        .ok_or_else(|| "Startup movie cache readback verification failed".to_owned())
}

/// Scan only `owner`'s verified cache receipts for offline availability.
/// Corrupt entries, symlinks, or foreign-owner receipts are silently ignored.
pub(crate) fn scan_offline_clips(root: &Path, owner: u64) -> Vec<VerifiedClip> {
    if owner == 0 {
        return Vec::new();
    }
    let dir = owner_dir(root, owner);
    let Ok(dir_meta) = std::fs::symlink_metadata(&dir) else {
        return Vec::new();
    };
    if is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut by_item: BTreeMap<u64, VerifiedClip> = BTreeMap::new();
    let mut scanned = 0usize;
    for entry in entries.flatten() {
        if scanned >= MAX_OFFLINE_ITEMS * 4 {
            break;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("meta-") || !name_str.ends_with(".json") {
            continue;
        }
        scanned += 1;
        let path = entry.path();
        let Some(receipt) = read_receipt_file(&path, owner) else {
            continue;
        };
        if name_str != receipt_filename(receipt.item_id, &receipt.version) {
            continue;
        }
        let Some(clip) = clip_from_receipt(&dir, receipt, owner) else {
            continue;
        };
        by_item
            .entry(clip.item_id)
            .and_modify(|existing| {
                let newer = (clip.cached_at_unix, &clip.version)
                    > (existing.cached_at_unix, &existing.version);
                if newer {
                    *existing = clip.clone();
                }
            })
            .or_insert(clip);
        if by_item.len() >= MAX_OFFLINE_ITEMS {
            break;
        }
    }
    by_item.into_values().collect()
}

// ---------------------------------------------------------------- hardened HTTPS download

fn is_allowed_trusted_cdn_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, _, _, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || a == 0
        || a >= 240)
}

fn is_allowed_trusted_cdn_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_allowed_trusted_cdn_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_allowed_trusted_cdn_ipv4(v4);
            }
            let segs = v6.segments();
            (segs[0] & 0xffc0) != 0xfe80
        }
    }
}

fn is_startup_movie_cdn_host(host: &str) -> bool {
    matches!(
        host.trim_end_matches('.').to_ascii_lowercase().as_str(),
        "cdn.akamai.steamstatic.com"
            | "shared.akamai.steamstatic.com"
            | "shared.fastly.steamstatic.com"
    )
}

fn resolve_trusted_movie_cdn_addrs(host: &str) -> Result<Vec<std::net::SocketAddr>, String> {
    if !is_startup_movie_cdn_host(host) {
        return Err("Blocked non-Steam startup movie host".into());
    }
    use std::net::ToSocketAddrs;
    let mut out = Vec::new();
    for addr in (host, 0).to_socket_addrs().map_err(|e| e.to_string())? {
        if !is_allowed_trusted_cdn_ip(addr.ip()) {
            return Err("Blocked disallowed Steam CDN IP".into());
        }
        out.push(addr);
    }
    if out.is_empty() {
        return Err("DNS returned no addresses".into());
    }
    Ok(out)
}

struct TrustedMovieCdnDnsResolver;

impl reqwest::dns::Resolve for TrustedMovieCdnDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || resolve_trusted_movie_cdn_addrs(&host))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .map_err(|e| {
                    Box::new(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))
                        as Box<dyn std::error::Error + Send + Sync>
                })?;
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

#[derive(Clone)]
struct TrustedLoopbackProxy {
    url: reqwest::Url,
    peer: std::net::SocketAddr,
    no_proxy: Vec<String>,
}

impl TrustedLoopbackProxy {
    fn from_env() -> Option<Self> {
        if std::env::var_os("REQUEST_METHOD").is_some() {
            return None;
        }
        let first = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok());
        let https = first(&["HTTPS_PROXY", "https_proxy"]);
        let all = first(&["ALL_PROXY", "all_proxy"]);
        let no = first(&["NO_PROXY", "no_proxy"]);
        Self::from_values(https.as_deref(), all.as_deref(), no.as_deref())
    }

    fn from_values(https: Option<&str>, all: Option<&str>, no: Option<&str>) -> Option<Self> {
        let raw = https.filter(|s| !s.is_empty()).or(all)?;
        if raw.is_empty()
            || raw
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return None;
        }
        let url = if raw.contains("://") {
            reqwest::Url::parse(raw).ok()?
        } else {
            reqwest::Url::parse(&format!("http://{raw}")).ok()?
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let host = url.host_str()?;
        let ip = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host)
            .parse::<std::net::IpAddr>()
            .ok()?;
        if !ip.is_loopback() {
            return None;
        }
        let port = url.port_or_known_default()?;
        if port == 0 {
            return None;
        }
        let no_proxy = no
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        Some(Self {
            url,
            peer: std::net::SocketAddr::new(ip, port),
            no_proxy,
        })
    }

    fn bypasses(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.no_proxy.iter().any(|entry| {
            if entry == "*" {
                return true;
            }
            let domain = entry.trim_start_matches('.').trim_end_matches('.');
            !domain.is_empty()
                && (host == domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.')))
        })
    }

    fn applies_to(&self, destination: &reqwest::Url) -> bool {
        destination.scheme() == "https"
            && destination.port_or_known_default() == Some(443)
            && destination
                .host_str()
                .is_some_and(|host| is_startup_movie_cdn_host(host) && !self.bypasses(host))
    }
}

fn response_peer_allowed(
    destination: &reqwest::Url,
    remote: Option<std::net::SocketAddr>,
    proxy: Option<&TrustedLoopbackProxy>,
) -> bool {
    let Some(peer) = remote else {
        return false;
    };
    if let Some(proxy) = proxy
        && proxy.applies_to(destination)
    {
        return peer == proxy.peer;
    }
    is_allowed_trusted_cdn_ip(peer.ip())
}

async fn download_verified_bytes(
    spec: &AssetSpec,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_owned());
    }
    if client::store::preview_root().is_some() {
        return Err("Downloads unavailable in preview mode".to_owned());
    }
    let (expected_version, expected_format, canonical_url) =
        canonical_version(spec.app_id, &spec.source_url)
            .ok_or_else(|| "Unverified startup movie URL".to_owned())?;
    if expected_version != spec.version || expected_format != spec.format {
        return Err("Startup movie URL mismatch".to_owned());
    }
    let parsed = reqwest::Url::parse(&canonical_url)
        .map_err(|_| "Invalid startup movie URL".to_owned())?;

    static PROXY: LazyLock<Option<Arc<TrustedLoopbackProxy>>> =
        LazyLock::new(|| TrustedLoopbackProxy::from_env().map(Arc::new));
    let proxy = PROXY.clone();

    let redirect_app = spec.app_id;
    let redirect_version = expected_version.clone();
    let mut builder = reqwest::Client::builder()
        .user_agent(concat!("Aurora/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .dns_resolver(Arc::new(TrustedMovieCdnDnsResolver))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() < 3
                && same_canonical_url(attempt.url().as_str(), redirect_app, &redirect_version)
            {
                attempt.follow()
            } else {
                attempt.error("Blocked startup movie redirect")
            }
        }));
    if let Some(policy) = &proxy {
        let policy = Arc::clone(policy);
        builder = builder.no_proxy().proxy(reqwest::Proxy::custom(move |dest| {
            policy.applies_to(dest).then(|| policy.url.clone())
        }));
    } else {
        builder = builder.no_proxy();
    }
    let http = builder
        .build()
        .map_err(|_| "Startup movie HTTPS client unavailable".to_owned())?;

    let mut resp = http
        .get(parsed)
        .send()
        .await
        .map_err(|_| "Startup movie HTTPS download failed".to_owned())?;
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".to_owned());
    }
    if resp.status() != reqwest::StatusCode::OK
        || !same_canonical_url(resp.url().as_str(), spec.app_id, &expected_version)
        || !response_peer_allowed(resp.url(), resp.remote_addr(), proxy.as_deref())
    {
        return Err("Rejected startup movie HTTPS response".to_owned());
    }
    let declared_len = resp.content_length();
    if declared_len.is_some_and(|n| n == 0 || n > MAX_MOVIE_BYTES) {
        return Err("Startup movie exceeds size limit".to_owned());
    }
    let mut buf = Vec::new();
    if let Some(cap) = declared_len {
        buf.try_reserve_exact(cap as usize)
            .map_err(|_| "Startup movie allocation failed".to_owned())?;
    }
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| "Startup movie download interrupted".to_owned())?
    {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".to_owned());
        }
        if buf
            .len()
            .checked_add(chunk.len())
            .is_none_or(|next| next as u64 > MAX_MOVIE_BYTES || declared_len.is_some_and(|n| next as u64 > n))
        {
            return Err("Startup movie exceeds size limit".to_owned());
        }
        buf.extend_from_slice(&chunk);
    }
    if declared_len.is_some_and(|n| n != buf.len() as u64) || buf.is_empty() {
        return Err("Startup movie download truncated".to_owned());
    }
    Ok(buf)
}

// ---------------------------------------------------------------- manager state machine

#[derive(Clone, Debug)]
pub(crate) struct DownloadTicket {
    pub(crate) id: u64,
    pub(crate) scope: LoginScope,
    pub(crate) generation: u64,
    pub(crate) key: AssetKey,
    pub(crate) spec: AssetSpec,
    pub(crate) cancel: Arc<AtomicBool>,
    rejected_sha: Option<String>,
}

struct InFlight {
    ticket_id: u64,
    cancel: Arc<AtomicBool>,
    abort: Option<tokio::task::AbortHandle>,
}

impl InFlight {
    fn cancel_now(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

// BEGIN current-inventory (pure policy shared by the runtime and source-only regression)
/// Disk receipts prove bytes, never current ownership. A pending generation
/// immediately fences old media. A terminal result for that generation is
/// immutable: neither an old ready nor a duplicate/late transition reopens it.
#[derive(Default)]
struct InventoryWitness {
    generation: u64,
    terminal: bool,
    keys: HashSet<AssetKey>,
}

impl InventoryWitness {
    fn accepts(&self, generation: u64, terminal: bool) -> bool {
        generation != 0 && (generation > self.generation ||
            (generation == self.generation && terminal && !self.terminal))
    }

    fn update(&mut self, generation: u64, terminal: bool, keys: HashSet<AssetKey>) -> bool {
        if !self.accepts(generation, terminal) { return false; }
        self.generation = generation;
        self.terminal = terminal;
        self.keys = if terminal { keys } else { HashSet::new() };
        true
    }

    fn admits(&self, key: &AssetKey) -> bool { self.terminal && self.keys.contains(key) }
}

#[cfg(test)]
mod current_inventory_regression {
    use super::{AssetKey, InventoryWitness};
    fn key(owner: u64, version: &str) -> AssetKey {
        AssetKey { owner, item_id: 7, version: version.to_owned() }
    }

    #[test]
    fn m30zt_current_inventory_rejects_late_ready_failure_and_repeated_pending() {
        let own = key(11, "items/42/movie.mp4");
        let mut w = InventoryWitness::default();
        assert!(!w.update(0, true, [own.clone()].into()));
        assert!(w.update(1, false, [own.clone()].into()));
        assert!(!w.admits(&own));
        assert!(w.update(1, true, [own.clone()].into()));
        assert!(w.admits(&own));
        assert!(!w.update(1, false, Default::default()));
        assert!(w.update(2, false, Default::default()));
        assert!(!w.admits(&own));
        assert!(!w.update(1, true, [own.clone()].into()));
        assert!(w.update(2, true, Default::default())); // failed
        assert!(!w.update(2, true, [own.clone()].into()));
        assert!(!w.admits(&own));
    }

    #[test]
    fn m30zt_current_inventory_reopen_requires_exact_owner_item_version_and_revocation_wins() {
        let old = key(11, "items/42/old.mp4");
        let new = key(11, "items/42/new.mp4");
        let foreign = key(22, "items/42/new.mp4");
        let mut w = InventoryWitness::default();
        assert!(!w.admits(&old));
        assert!(w.update(5, true, [old.clone()].into()));
        for _ in 0..3 { assert!(w.admits(&old)); }
        assert!(w.update(6, true, [new.clone()].into()));
        assert!(!w.admits(&old));
        assert!(w.admits(&new));
        assert!(!w.admits(&foreign));
        assert!(w.update(7, true, Default::default()));
        assert!(!w.admits(&new));
        assert!(!w.update(6, true, [new.clone()].into()));
        assert!(!InventoryWitness::default().admits(&new));
    }
}
// END current-inventory

/// Pure, directory-scoped startup movie cache manager. Production binds this to
/// `<cache_dir>/startup_movies`; tests instantiate it on an isolated `TempDir`.
pub(crate) struct CacheManager {
    root: PathBuf,
    scope: Option<LoginScope>,
    generation: u64,
    in_flight: HashMap<AssetKey, InFlight>,
    failed: HashMap<AssetKey, String>,
    verified: HashMap<AssetKey, VerifiedClip>,
    stamps: HashMap<AssetKey, ClipStamp>,
    rejected: HashMap<AssetKey, String>,
    inventory_confirmed: bool,
    offline_cache: Option<Vec<VerifiedClip>>,
    inventory: InventoryWitness,
    admitted: Option<Vec<VerifiedClip>>,
}

impl CacheManager {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            scope: None,
            generation: 1,
            in_flight: HashMap::new(),
            failed: HashMap::new(),
            verified: HashMap::new(),
            stamps: HashMap::new(),
            rejected: HashMap::new(),
            inventory_confirmed: false,
            offline_cache: None,
            inventory: InventoryWitness::default(),
            admitted: None,
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn bind_login(&mut self, next: Option<LoginScope>) -> bool {
        if self.scope == next {
            return false;
        }
        self.generation = self.generation.saturating_add(1);
        for job in self.in_flight.values() {
            job.cancel_now();
        }
        self.in_flight.clear();
        self.failed.clear();
        self.verified.clear();
        self.stamps.clear();
        self.rejected.clear();
        self.inventory_confirmed = false;
        self.offline_cache = None;
        self.inventory = InventoryWitness::default();
        self.admitted = None;
        self.scope = next;
        true
    }

    pub(crate) fn verified_clip(
        &mut self,
        scope: LoginScope,
        spec: &AssetSpec,
    ) -> Option<VerifiedClip> {
        if self.scope != Some(scope) || spec.owner != scope.owner {
            return None;
        }
        let key = spec.key();
        if self.rejected.contains_key(&key) { return None; }
        let before = clip_stamp(&self.root, &key, spec.format);
        // A decoder handoff must not accept even same-size bytes on stat alone.
        let Some(clip) = inspect_verified_clip(&self.root, spec) else {
            if let Some(previous) = self.verified.get(&key).cloned() {
                self.reject_clip(scope, &previous);
            }
            return None;
        };
        let after = clip_stamp(&self.root, &key, spec.format);
        if before != after { return None; }
        if let Some(stamp) = after { self.stamps.insert(key.clone(), stamp); }
        else { self.stamps.remove(&key); }
        self.verified.insert(key, clip.clone());
        Some(clip)
    }

    fn fresh(&self, key: &AssetKey, clip: &VerifiedClip) -> bool {
        self.stamps.get(key).is_some_and(|stamp|
            clip_stamp(&self.root, key, clip.format).as_ref() == Some(stamp))
    }

    fn reject_clip(&mut self, scope: LoginScope, clip: &VerifiedClip) -> bool {
        let key = AssetKey { owner:clip.owner, item_id:clip.item_id, version:clip.version.clone() };
        // No late result may poison another owner's, epoch's or version's copy.
        if self.scope != Some(scope) || scope.owner != clip.owner
            || self.verified.get(&key) != Some(clip) { return false; }
        self.verified.remove(&key);
        self.stamps.remove(&key);
        self.rejected.insert(key.clone(), clip.sha256.clone());
        self.failed.insert(key, "Cached startup movie failed local verification or decoding".into());
        self.offline_cache = None;
        self.admitted = None;
        true
    }

    pub(crate) fn status_of(&mut self, scope: LoginScope, spec: &AssetSpec) -> CacheStatus {
        if self.scope != Some(scope) || spec.owner != scope.owner {
            return CacheStatus::NotDownloaded;
        }
        let key = spec.key();
        if self.in_flight.contains_key(&key) {
            return CacheStatus::Downloading;
        }
        if self.verified.get(&key).is_some_and(|clip| self.fresh(&key, clip))
            || self.verified_clip(scope, spec).is_some() {
            return verified_status(spec.format);
        }
        if self.failed.contains_key(&key) || self.rejected.contains_key(&key) {
            CacheStatus::Failed
        } else {
            CacheStatus::NotDownloaded
        }
    }

    // The UI-thread caller, and synthetic tests for that same admission,
    // must present a current confirmed inventory for this exact asset.
    fn begin_current_download(
        &mut self, scope: LoginScope, spec: AssetSpec,
    ) -> Result<DownloadTicket, DownloadRejection> {
        if self.scope != Some(scope) || !self.inventory.admits(&spec.key()) {
            return Err(DownloadRejection::NotCurrent);
        }
        self.begin_download(scope, spec)
    }

    pub(crate) fn begin_download(
        &mut self,
        scope: LoginScope,
        spec: AssetSpec,
    ) -> Result<DownloadTicket, DownloadRejection> {
        if self.scope != Some(scope)
            || spec.owner != scope.owner
            || spec.item_id == 0
            || spec.app_id == 0
        {
            return Err(DownloadRejection::NotCurrent);
        }
        let key = spec.key();
        if self.in_flight.contains_key(&key) {
            return Err(DownloadRejection::AlreadyDownloading);
        }
        if self.in_flight.len() >= MAX_CONCURRENT_DOWNLOADS {
            // Capacity rejection must not mutate cached readout or error state.
            // Use the same existing asset/scope-checked receipt verification,
            // without owning or updating a job, to avoid reporting a completed
            // clip (or an authoritative repeated request) as slot pressure.
            let already_cached = !self.rejected.contains_key(&key) && {
                let before = clip_stamp(&self.root, &key, spec.format);
                let verified = inspect_verified_clip(&self.root, &spec).is_some();
                verified && before == clip_stamp(&self.root, &key, spec.format)
            };
            return Err(if already_cached { DownloadRejection::AlreadyCached } else { DownloadRejection::NoSlot });
        }
        if self.verified_clip(scope, &spec).is_some() {
            return Err(DownloadRejection::AlreadyCached);
        }
        self.failed.remove(&key);

        let id = NEXT_TICKET_ID.fetch_add(1, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.in_flight.insert(
            key.clone(),
            InFlight {
                ticket_id: id,
                cancel: Arc::clone(&cancel),
                abort: None,
            },
        );
        Ok(DownloadTicket {
            id,
            scope,
            generation: self.generation,
            rejected_sha: self.rejected.get(&key).cloned(),
            key,
            spec,
            cancel,
        })
    }

    pub(crate) fn attach_abort(&mut self, ticket: &DownloadTicket, abort: tokio::task::AbortHandle) {
        if self.scope == Some(ticket.scope)
            && self.generation == ticket.generation
            && let Some(job) = self.in_flight.get_mut(&ticket.key)
            && job.ticket_id == ticket.id
        {
            job.abort = Some(abort);
        } else {
            abort.abort();
        }
    }

    pub(crate) fn cancel_download(&mut self, scope: LoginScope, key: &AssetKey) -> bool {
        if self.scope != Some(scope) || key.owner != scope.owner {
            return false;
        }
        if let Some(job) = self.in_flight.remove(key) {
            job.cancel_now();
            self.failed.remove(key);
            true
        } else {
            false
        }
    }

    pub(crate) fn prune_revoked(&mut self, scope: LoginScope, live_keys: &HashSet<AssetKey>) {
        if self.scope != Some(scope) {
            return;
        }
        self.in_flight.retain(|key, job| {
            let keep = live_keys.contains(key);
            if !keep {
                job.cancel_now();
            }
            keep
        });
        self.failed.retain(|key, _| live_keys.contains(key));
    }

    pub(crate) fn finish_download(
        &mut self,
        ticket: DownloadTicket,
        result: Result<VerifiedClip, String>,
    ) -> bool {
        if self.scope != Some(ticket.scope) || self.generation != ticket.generation {
            return false;
        }
        let matches_active = self
            .in_flight
            .get(&ticket.key)
            .is_some_and(|job| job.ticket_id == ticket.id);
        if !matches_active {
            return false;
        }
        self.in_flight.remove(&ticket.key);
        if ticket.cancel.load(Ordering::Acquire) {
            return false;
        }
        match result {
            Ok(clip)
                if clip.owner == ticket.scope.owner
                    && clip.item_id == ticket.spec.item_id
                    && clip.app_id == ticket.spec.app_id
                    && clip.version == ticket.spec.version =>
            {
                self.failed.remove(&ticket.key);
                self.rejected.remove(&ticket.key);
                self.stamps.remove(&ticket.key);
                self.verified.insert(ticket.key, clip);
                self.offline_cache = None;
                self.admitted = None;
                true
            }
            Ok(_) => {
                self.failed
                    .insert(ticket.key, "Startup movie cache identity mismatch".to_owned());
                true
            }
            Err(err) => {
                self.failed.insert(ticket.key, err);
                true
            }
        }
    }

    /// Complete a download ticket using an injected byte fetcher (used by
    /// offline/synthetic unit tests without touching the network).
    #[cfg(test)]
    pub(crate) fn execute_with_fetcher(
        &mut self,
        ticket: DownloadTicket,
        fetcher: impl FnOnce(&AssetSpec, &AtomicBool) -> Result<Vec<u8>, String>,
    ) -> bool {
        let root = self.root.clone();
        let outcome = if ticket.cancel.load(Ordering::Acquire) {
            Err("Cancelled".to_owned())
        } else {
            fetcher(&ticket.spec, &ticket.cancel).and_then(|bytes| {
                if ticket.cancel.load(Ordering::Acquire) {
                    Err("Cancelled".to_owned())
                } else {
                    commit_downloaded_bytes(&root, &ticket.spec, &bytes, ticket.rejected_sha.as_deref())
                }
            })
        };
        self.finish_download(ticket, outcome)
    }

    pub(crate) fn offline_clips(&mut self, scope: LoginScope) -> Vec<VerifiedClip> {
        if self.scope != Some(scope) {
            return Vec::new();
        }
        if let Some(cached) = &self.offline_cache {
            if cached.iter().all(|clip| clip.owner == scope.owner
                && file_matches_digest(&clip.path, clip.len, &clip.sha256)) {
                return cached.clone();
            }
        }
        let mut fresh = scan_offline_clips(&self.root, scope.owner);
        fresh.retain(|clip| !self.rejected.contains_key(&AssetKey {
            owner:clip.owner, item_id:clip.item_id, version:clip.version.clone(),
        }));
        self.offline_cache = Some(fresh.clone());
        fresh
    }

    fn observe_inventory(&mut self, scope: LoginScope, generation: u64,
        terminal: bool, items: Option<&[model::ProfileItemChoice]>) {
        if self.scope != Some(scope) || !self.inventory.accepts(generation, terminal) {
            return;
        }
        let mut keys = HashSet::new();
        if let Some(items) = items {
            let mut seen = HashSet::new();
            let duplicates: HashSet<_> = items.iter()
                .filter_map(|item| (!seen.insert(item.id)).then_some(item.id)).collect();
            for item in items.iter().filter(|item| !duplicates.contains(&item.id)) {
                if let Some(spec) = AssetSpec::from_item(scope.owner, item) { keys.insert(spec.key()); }
            }
        }
        self.prune_revoked(scope, &keys);
        self.inventory_confirmed = terminal && items.is_some();
        self.inventory.update(generation, terminal, keys);
        self.admitted = None;
    }

    fn admitted_offline_clips(&mut self, scope: LoginScope) -> Vec<VerifiedClip> {
        if self.scope != Some(scope) || !self.inventory.terminal || self.inventory.keys.is_empty() {
            return Vec::new();
        }
        // Pick the CM-selected version, not whichever same-item receipt on
        // disk has the newest wall clock. Old intact versions stay untouched.
        if let Some(cached) = &self.admitted
            && cached.iter().all(|clip| self.fresh(&AssetKey {
                owner:clip.owner, item_id:clip.item_id, version:clip.version.clone(),
            }, clip)) { return cached.clone(); }
        let mut keys: Vec<_> = self.inventory.keys.iter().cloned().collect();
        keys.sort_by_key(|key| key.item_id);
        let mut admitted: Vec<_> = keys.into_iter().take(MAX_OFFLINE_ITEMS).filter_map(|key| {
            let path = owner_dir(&self.root, scope.owner).join(receipt_filename(key.item_id, &key.version));
            let receipt = read_receipt_file(&path, scope.owner)?;
            let spec = AssetSpec::from_parts(scope.owner, key.item_id, receipt.app_id, &key.version, &receipt.name, receipt.thumbnail.as_deref())?;
            if spec.key() != key { return None; }
            let clip = self.verified_clip(scope, &spec)?;
            self.inventory.admits(&key).then_some(clip)
        }).collect();
        admitted.sort_by_key(|clip| clip.item_id);
        self.admitted = Some(admitted.clone());
        admitted
    }

    fn offline_admits_source(&self, scope: LoginScope, item_id: u64, app_id: model::AppId, url: &str) -> bool {
        self.scope == Some(scope) && self.inventory_confirmed && canonical_version(app_id, url)
            .is_some_and(|(version, _, _)| self.inventory.admits(&AssetKey { owner:scope.owner, item_id, version }))
    }

    // Read only: no catalog refresh, network request, download, or decoder
    // probe. Pending/failed/new-epoch inventory is not a negative cache result.
    fn offline_status(&self, scope: LoginScope, item_id: u64) -> OfflineStatus {
        if self.scope != Some(scope) || !self.inventory_confirmed { return OfflineStatus::Unconfirmed; }
        let Some(key) = self.inventory.keys.iter().find(|key| key.item_id == item_id && key.owner == scope.owner)
            else { return OfflineStatus::Missing; };
        if self.rejected.contains_key(key) { return OfflineStatus::Missing; }
        let classify = |clip: &VerifiedClip| verified_readout(clip.format, video::local_decode_available()).1;
        if let Some(clip) = self.verified.get(key) && self.fresh(key, clip) { return classify(clip); }
        let dir = owner_dir(&self.root, scope.owner);
        let meta = std::fs::symlink_metadata(&dir).ok();
        if !meta.is_some_and(|m| m.is_dir() && !is_symlink_or_reparse(&m)) { return OfflineStatus::Missing; }
        read_receipt_file(&dir.join(receipt_filename(item_id, &key.version)), scope.owner)
            .filter(|r| r.item_id == item_id && r.version == key.version)
            .and_then(|r| clip_from_receipt(&dir, r, scope.owner))
            .as_ref().map_or(OfflineStatus::Missing, classify)
    }

    pub(crate) fn offline_clip_matching(
        &mut self,
        scope: LoginScope,
        item_id: u64,
        app_id: model::AppId,
        url: &str,
    ) -> Option<VerifiedClip> {
        let (version, format, _) = canonical_version(app_id, url)?;
        self.admitted_offline_clips(scope).into_iter().find(|clip| {
            clip.owner == scope.owner
                && clip.item_id == item_id
                && clip.app_id == app_id
                && clip.version == version
                && clip.format == format
                && clip.file_stat_matches()
        })
    }
}

// ---------------------------------------------------------------- UI-thread runtime singleton

/// Returns the managed startup movie cache directory next to `image_cache::dir()`.
/// Always returns `None` in preview mode and unit tests so tests never read or
/// write real user directories.
#[cfg(test)]
pub(crate) fn default_cache_root() -> Option<PathBuf> {
    None
}

#[cfg(not(test))]
pub(crate) fn default_cache_root() -> Option<PathBuf> {
    if client::store::preview_root().is_some() {
        return None;
    }
    Some(crate::image_cache::dir().with_file_name("startup_movies"))
}

struct RuntimeState {
    manager: Option<CacheManager>,
    tx: mpsc::Sender<(DownloadTicket, Result<VerifiedClip, String>)>,
    rx: mpsc::Receiver<(DownloadTicket, Result<VerifiedClip, String>)>,
}

impl RuntimeState {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let manager = default_cache_root().map(CacheManager::new);
        Self { manager, tx, rx }
    }

    fn drain(&mut self) -> bool {
        let mut changed = false;
        while let Ok((ticket, result)) = self.rx.try_recv() {
            if let Some(manager) = self.manager.as_mut() {
                changed |= manager.finish_download(ticket, result);
            }
        }
        changed
    }
}

struct CardReadoutState {
    by_key: HashMap<String, (CacheStatus, u64)>,
    offline_thumbs: HashMap<(u64, u64), String>,
}

impl CardReadoutState {
    fn new() -> Self {
        Self {
            by_key: HashMap::new(),
            offline_thumbs: HashMap::new(),
        }
    }

    fn clear(&mut self) {
        self.by_key.clear();
        self.offline_thumbs.clear();
    }
}

thread_local! {
    static RUNTIME: RefCell<RuntimeState> = RefCell::new(RuntimeState::new());
    static CARD_READOUTS: RefCell<CardReadoutState> = RefCell::new(CardReadoutState::new());
}

fn key_hash(key: &str) -> u64 {
    egui::Id::new(("startup-movie-card-readout", key)).value()
}

pub(crate) fn clear_card_readouts() {
    CARD_READOUTS.with(|slot| slot.borrow_mut().clear());
}

pub(crate) fn publish_card_readout(
    key: String,
    item_id: u64,
    status: CacheStatus,
    offline_thumbnail: Option<String>,
) {
    let hash = key_hash(&key);
    CARD_READOUTS.with(|slot| {
        let mut state = slot.borrow_mut();
        state.by_key.insert(key, (status, hash));
        if let Some(thumb) = offline_thumbnail {
            state.offline_thumbs.insert((item_id, hash), thumb);
        }
    });
}

pub(crate) fn lookup_card_status(key: &str) -> Option<(CacheStatus, u64)> {
    CARD_READOUTS.with(|slot| slot.borrow().by_key.get(key).copied())
}

pub(crate) fn lookup_offline_thumbnail(item_id: u64, hash: u64) -> Option<String> {
    CARD_READOUTS.with(|slot| slot.borrow().offline_thumbs.get(&(item_id, hash)).cloned())
}

pub(crate) fn observe_login(scope: Option<LoginScope>) {
    let switched = RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        let switched = state.manager.as_mut().is_some_and(|manager| manager.bind_login(scope));
        state.drain();
        switched
    });
    if switched || scope.is_none() {
        clear_card_readouts();
    }
}

pub(crate) fn status_of(scope: LoginScope, spec: &AssetSpec) -> Option<CacheStatus> {
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        let manager = state.manager.as_mut()?;
        Some(manager.status_of(scope, spec))
    })
}

pub(crate) fn verified_clip(scope: LoginScope, spec: &AssetSpec) -> Option<VerifiedClip> {
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        let manager = state.manager.as_mut()?;
        manager.verified_clip(scope, spec)
    })
}

/// Only the live launcher's authenticated transport may create this lease.
pub(crate) fn observe_cm(scope: LoginScope, state: &client::State) {
    if !state.online() { return; } // disconnect may retain this exact login's last ready inventory
    RUNTIME.with(|slot| {
        let mut runtime = slot.borrow_mut();
        let Some(manager) = runtime.manager.as_mut() else { return; };
        if manager.scope != Some(scope) { return; }
        if let Some(receipt) = state.startup_movies_receipt() {
            let ticket = receipt.ticket;
            if (ticket.owner, ticket.epoch) == (scope.owner, scope.epoch) {
                manager.observe_inventory(scope, ticket.generation,
                    !matches!(receipt.status, model::StartupMovieStatus::Pending), state.owned_startup_movies());
            }
        } else if manager.inventory.generation != 0 {
            // The actor retired its login/receipt without producing a new one.
            manager.prune_revoked(scope, &HashSet::new());
            manager.inventory = InventoryWitness::default();
            manager.inventory_confirmed = false;
            manager.admitted = None;
        }
    });
}

pub(crate) fn cancel_download(scope: LoginScope, key: &AssetKey) -> bool {
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        state
            .manager
            .as_mut()
            .is_some_and(|manager| manager.cancel_download(scope, key))
    })
}

pub(crate) fn offline_status(scope: LoginScope, item_id: u64) -> OfflineStatus {
    RUNTIME.with(|slot| slot.borrow().manager.as_ref()
        .map_or(OfflineStatus::Unconfirmed, |m| m.offline_status(scope, item_id)))
}

pub(super) fn offline_admits_source(scope: LoginScope, item_id: u64, app_id: model::AppId, url: &str) -> bool {
    RUNTIME.with(|slot| slot.borrow().manager.as_ref()
        .is_some_and(|m| m.offline_admits_source(scope, item_id, app_id, url)))
}

pub(super) fn reject_local(scope: LoginScope, clip: &VerifiedClip) {
    let rejected = RUNTIME.with(|slot| slot.borrow_mut().manager.as_mut()
        .is_some_and(|m| m.reject_clip(scope, clip)));
    if rejected { clear_card_readouts(); }
}

pub(crate) fn offline_catalog(scope: LoginScope) -> Vec<VerifiedClip> {
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        let Some(manager) = state.manager.as_mut() else {
            return Vec::new();
        };
        manager.admitted_offline_clips(scope)
    })
}

pub(crate) fn offline_clip_matching(
    scope: LoginScope,
    item_id: u64,
    app_id: model::AppId,
    url: &str,
) -> Option<VerifiedClip> {
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        let manager = state.manager.as_mut()?;
        manager.offline_clip_matching(scope, item_id, app_id, url)
    })
}

pub(crate) fn request_download(
    rt: &tokio::runtime::Handle,
    ctx: &egui::Context,
    scope: LoginScope,
    spec: AssetSpec,
) -> Result<(), DownloadRejection> {
    let (root, ticket, tx) = RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        state.drain();
        let manager = state.manager.as_mut().ok_or(DownloadRejection::NotCurrent)?;
        let root = manager.root().to_path_buf();
        let ticket = manager.begin_current_download(scope, spec)?;
        Ok::<_, DownloadRejection>((root, ticket, state.tx.clone()))
    })?;

    let worker_ticket = ticket.clone();
    let wake = ctx.clone();
    let handle = rt.spawn(async move {
        let result = match download_verified_bytes(&worker_ticket.spec, &worker_ticket.cancel).await
        {
            Ok(bytes) => {
                if worker_ticket.cancel.load(Ordering::Acquire) {
                    Err("Cancelled".to_owned())
                } else {
                    let spec = worker_ticket.spec.clone();
                    let cancel = Arc::clone(&worker_ticket.cancel);
                    let rejected_sha = worker_ticket.rejected_sha.clone();
                    tokio::task::spawn_blocking(move || {
                        if cancel.load(Ordering::Acquire) {
                            Err("Cancelled".to_owned())
                        } else {
                            commit_downloaded_bytes(&root, &spec, &bytes, rejected_sha.as_deref())
                        }
                    })
                    .await
                    .unwrap_or_else(|_| Err("Startup movie cache commit task stopped".to_owned()))
                }
            }
            Err(err) => Err(err),
        };
        if tx.send((worker_ticket, result)).is_ok() {
            wake.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
    let abort = handle.abort_handle();
    RUNTIME.with(|slot| {
        let mut state = slot.borrow_mut();
        if let Some(manager) = state.manager.as_mut() {
            manager.attach_abort(&ticket, abort);
        } else {
            abort.abort();
        }
    });
    ctx.request_repaint_of(egui::ViewportId::ROOT);
    Ok(())
}

#[cfg(test)]
pub(super) fn with_fixture_inventory<T>(scope: LoginScope, items: &[model::ProfileItemChoice], run: impl FnOnce() -> T) -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut manager = CacheManager::new(dir.path().to_owned());
    manager.bind_login(Some(scope));
    manager.observe_inventory(scope, 1, true, Some(items));
    struct Reset(Option<CacheManager>);
    impl Drop for Reset {
        fn drop(&mut self) { RUNTIME.with(|slot| slot.borrow_mut().manager = self.0.take()); }
    }
    let _reset = Reset(RUNTIME.with(|slot| slot.borrow_mut().manager.replace(manager)));
    run()
}

#[cfg(test)]
pub(crate) use tests::synthetic_mp4;

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal valid synthetic WebM (three 16x16 black VP8 frames, no network or private input).
    const SYNTHETIC_WEBM_HEX: &str = "1a45dfa39f4286810142f7810142f2810442f381084282847765626d42878102428581021853806701ffffffffffffff114d9b74ab4dbb8b53ab841549a96653ac81a14dbb8b53ab841654ae6b53ac81cb4dbb8c53ab841254c36753ac820118ec010000000000006800000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001549a966a52ad7b1830f42404d808c4c61766636312e372e31303057418c4c61766636312e372e3130301654ae6bc8ae010000000000003fd7810173c5886640452afda1942f9c810022b59c83756e648881008685565f56503883810123e3838405f5e100e090b08110ba81109a810255b08455b981011254c367d773739f63c08067c89945a387454e434f44455244878c4c61766636312e372e3130307373b263c08b63c5886640452afda1942f67c8a145a387454e434f4445524487944c61766336312e31392e313031206c69627670781f43b675f2e78100a3a3810000801002009d012a100010000047088585888584880202000c0d6000feffab5080a3a3810064801002009d012a100010000047088585888584880202000c0d6000feffab5080a3a38100c8801002009d012a100010000047088585888584880202000c0d6000feffab5080";

    fn synthetic_webm() -> Vec<u8> {
        SYNTHETIC_WEBM_HEX
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn mp4_box(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        out
    }

    fn mp4_full_box(tag: &[u8; 4], version: u8, flags: [u8; 3], payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(4 + payload.len());
        body.push(version);
        body.extend_from_slice(&flags);
        body.extend_from_slice(payload);
        mp4_box(tag, &body)
    }

    /// Minimal valid synthetic H.264 MP4 container parseable by `video::mp4::parse_movie`.
    pub(crate) fn synthetic_mp4(sample_fill: u8) -> Vec<u8> {
        let mut avcc = vec![
            1, 0x42, 0x00, 0x1e, 0xff, // version, profile, compat, level, 4-byte nal len
            0xe1, // 1 SPS
            0x00, 0x04, 0x67, 0x42, 0x00, 0x1e, // 4-byte SPS
            0x01, // 1 PPS
            0x00, 0x02, 0x68, 0xce, // 2-byte PPS
        ];
        let avcc_box = mp4_box(b"avcC", &avcc);
        avcc.clear();

        let mut avc1 = vec![0u8; 78];
        avc1[24..26].copy_from_slice(&16u16.to_be_bytes()); // width
        avc1[26..28].copy_from_slice(&16u16.to_be_bytes()); // height
        avc1.extend_from_slice(&avcc_box);
        let avc1_box = mp4_box(b"avc1", &avc1);

        let mut stsd = Vec::new();
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&avc1_box);
        let stsd_box = mp4_full_box(b"stsd", 0, [0; 3], &stsd);

        let mut stts = Vec::new();
        stts.extend_from_slice(&1u32.to_be_bytes()); // entry count
        stts.extend_from_slice(&1u32.to_be_bytes()); // sample count
        stts.extend_from_slice(&1000u32.to_be_bytes()); // sample delta
        let stts_box = mp4_full_box(b"stts", 0, [0; 3], &stts);

        let mut stsc = Vec::new();
        stsc.extend_from_slice(&1u32.to_be_bytes()); // entry count
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // samples per chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // sample desc index
        let stsc_box = mp4_full_box(b"stsc", 0, [0; 3], &stsc);

        let sample_payload = [0x00, 0x00, 0x00, 0x04, 0x65, sample_fill, sample_fill, sample_fill];
        let mut stsz = Vec::new();
        stsz.extend_from_slice(&0u32.to_be_bytes()); // variable sizes
        stsz.extend_from_slice(&1u32.to_be_bytes()); // sample count
        stsz.extend_from_slice(&(sample_payload.len() as u32).to_be_bytes());
        let stsz_box = mp4_full_box(b"stsz", 0, [0; 3], &stsz);

        let mut stss = Vec::new();
        stss.extend_from_slice(&1u32.to_be_bytes());
        stss.extend_from_slice(&1u32.to_be_bytes());
        let stss_box = mp4_full_box(b"stss", 0, [0; 3], &stss);

        // Compute ftyp + mdat first so stco offset points directly into mdat payload.
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isomavc1");
        let mdat = mp4_box(b"mdat", &sample_payload);
        let sample_offset = (ftyp.len() + 8) as u32;

        let mut stco = Vec::new();
        stco.extend_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&sample_offset.to_be_bytes());
        let stco_box = mp4_full_box(b"stco", 0, [0; 3], &stco);

        let mut stbl_body = Vec::new();
        for b in [&stsd_box, &stts_box, &stsc_box, &stsz_box, &stco_box, &stss_box] {
            stbl_body.extend_from_slice(b);
        }
        let stbl = mp4_box(b"stbl", &stbl_body);
        let minf = mp4_box(b"minf", &stbl);

        let mut mdhd = vec![0u8; 20];
        mdhd[8..12].copy_from_slice(&1000u32.to_be_bytes()); // timescale = 1000
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // duration = 1.0s
        let mdhd_box = mp4_full_box(b"mdhd", 0, [0; 3], &mdhd);

        let mut hdlr = vec![0u8; 20];
        hdlr[4..8].copy_from_slice(b"vide");
        let hdlr_box = mp4_full_box(b"hdlr", 0, [0; 3], &hdlr);

        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mdhd_box);
        mdia_body.extend_from_slice(&hdlr_box);
        mdia_body.extend_from_slice(&minf);
        let mdia = mp4_box(b"mdia", &mdia_body);

        let mut tkhd = vec![0u8; 80];
        tkhd[8..12].copy_from_slice(&1u32.to_be_bytes()); // track_id = 1
        let tkhd_box = mp4_full_box(b"tkhd", 0, [0, 0, 3], &tkhd);

        let mut trak_body = Vec::new();
        trak_body.extend_from_slice(&tkhd_box);
        trak_body.extend_from_slice(&mdia);
        let trak = mp4_box(b"trak", &trak_body);

        let mut mvhd = vec![0u8; 96];
        mvhd[8..12].copy_from_slice(&1000u32.to_be_bytes());
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mvhd_box = mp4_full_box(b"mvhd", 0, [0; 3], &mvhd);

        let mut moov_body = Vec::new();
        moov_body.extend_from_slice(&mvhd_box);
        moov_body.extend_from_slice(&trak);
        let moov = mp4_box(b"moov", &moov_body);

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&mdat);
        out.extend_from_slice(&moov);
        out
    }

    fn spec(owner: u64, item_id: u64, app_id: u32, path: &str) -> AssetSpec {
        AssetSpec::from_parts(
            owner,
            item_id,
            app_id,
            path,
            "Synthetic Intro",
            Some(&format!("items/{app_id}/poster.png")),
        )
        .expect("valid synthetic asset spec")
    }

    #[test]
    fn w52_m27q_cache_scopes_by_owner_item_and_version_and_preserves_intact_clip_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = CacheManager::new(dir.path().to_path_buf());
        let alice = LoginScope::new(1001, 1).unwrap();
        let bob = LoginScope::new(2002, 1).unwrap();
        mgr.bind_login(Some(alice));

        let v1_akamai = spec(1001, 7, 42, "items/42/intro_v1.mp4");
        let v1_fastly = spec(
            1001,
            7,
            42,
            "https://shared.fastly.steamstatic.com/community_assets/images/items/42/intro_v1.mp4",
        );
        let v2 = spec(1001, 7, 42, "items/42/intro_v2.mp4");
        assert_eq!(v1_akamai.version, v1_fastly.version);
        assert_ne!(v1_akamai.version, v2.version);

        assert_eq!(mgr.status_of(alice, &v1_akamai), CacheStatus::NotDownloaded);

        // On-demand download succeeds and commits atomically.
        let ticket = mgr.begin_download(alice, v1_akamai.clone()).unwrap();
        assert_eq!(mgr.status_of(alice, &v1_akamai), CacheStatus::Downloading);
        assert_eq!(mgr.begin_download(alice, v1_akamai.clone()).err(), Some(DownloadRejection::AlreadyDownloading), "no duplicate job");
        let mp4_v1 = synthetic_mp4(0x11);
        assert!(mgr.execute_with_fetcher(ticket, |_, _| Ok(mp4_v1.clone())));
        assert_eq!(mgr.status_of(alice, &v1_akamai), verified_status(MediaFormat::Mp4));
        // CDN mirror migration keeps exact canonical version hit.
        assert_eq!(mgr.status_of(alice, &v1_fastly), verified_status(MediaFormat::Mp4));
        let clip_v1 = mgr.verified_clip(alice, &v1_akamai).unwrap();
        assert!(clip_v1.verify_bytes_digest(&mp4_v1));
        assert!(clip_v1.open_verified_file().is_ok());

        // New version v2 is NOT reported as downloaded; failing v2 leaves v1 intact on disk.
        assert_eq!(mgr.status_of(alice, &v2), CacheStatus::NotDownloaded);
        let t_fail = mgr.begin_download(alice, v2.clone()).unwrap();
        assert!(mgr.execute_with_fetcher(t_fail, |_, _| Ok(b"<html>502 bad gateway</html>".to_vec())));
        assert_eq!(mgr.status_of(alice, &v2), CacheStatus::Failed);
        assert_eq!(mgr.status_of(alice, &v1_akamai), verified_status(MediaFormat::Mp4));
        assert_eq!(std::fs::read(&clip_v1.path).unwrap(), mp4_v1);

        // Failed commit on v1 itself with corrupt bytes never overwrites intact v1 on disk.
        assert!(commit_verified_bytes(dir.path(), &v1_akamai, b"corrupt").is_err());
        assert_eq!(std::fs::read(&clip_v1.path).unwrap(), mp4_v1);
        assert!(inspect_verified_clip(dir.path(), &v1_akamai).is_some());

        // Retry v2 succeeds and keeps both verified files cleanly.
        let t_retry = mgr.begin_download(alice, v2.clone()).unwrap();
        assert_eq!(mgr.status_of(alice, &v2), CacheStatus::Downloading);
        let mp4_v2 = synthetic_mp4(0x22);
        assert!(mgr.execute_with_fetcher(t_retry, |_, _| Ok(mp4_v2.clone())));
        assert_eq!(mgr.status_of(alice, &v2), verified_status(MediaFormat::Mp4));
        assert_eq!(std::fs::read(&clip_v1.path).unwrap(), mp4_v1);

        // Account switch immediately invalidates in-memory state and isolates disk readback.
        assert!(mgr.bind_login(Some(bob)));
        let bob_v1 = spec(2002, 7, 42, "items/42/intro_v1.mp4");
        assert_eq!(mgr.status_of(bob, &bob_v1), CacheStatus::NotDownloaded);
        assert!(mgr.verified_clip(bob, &bob_v1).is_none());
        assert!(mgr.offline_clips(bob).is_empty());

        // Re-binding Alice reads back her intact offline catalog from disk without network.
        assert!(mgr.bind_login(Some(alice)));
        let offline = mgr.offline_clips(alice);
        assert_eq!(offline.len(), 1);
        assert_eq!(offline[0].owner, alice.owner);
        assert_eq!(offline[0].item_id, 7);
    }

    #[test]
    fn m30zt_local_mp4_versions_validate_before_publish_and_reject_incomplete_container() {
        for fill in [0x11, 0x22] {
            let bytes = synthetic_mp4(fill);
            assert!(validate_media_bytes(MediaFormat::Mp4, &bytes).is_ok());
            assert!(validate_media_bytes(MediaFormat::Mp4, &bytes[..bytes.len() / 2]).is_err());
        }
        assert!(validate_media_bytes(MediaFormat::Mp4, &[]).is_err());
        assert!(validate_media_bytes(MediaFormat::Mp4, &synthetic_webm()).is_err());
        assert!(validate_media_bytes(MediaFormat::Webm, &synthetic_webm()).is_ok());
    }

    #[test]
    fn m30zt_current_cm_generation_controls_offline_reopen_revocation_and_same_id_rollover() {
        let dir = tempfile::tempdir().unwrap();
        let old = spec(1001, 7, 42, "items/42/old.mp4");
        let new = spec(1001, 7, 42, "items/42/new.mp4");
        let old_clip = commit_verified_bytes(dir.path(), &old, &synthetic_mp4(11)).unwrap();
        let new_clip = commit_verified_bytes(dir.path(), &new, &synthetic_mp4(22)).unwrap();
        let a = LoginScope::new(1001, 1).unwrap();
        let b = LoginScope::new(2002, 2).unwrap();
        let mut mgr = CacheManager::new(dir.path().to_path_buf());
        mgr.bind_login(Some(a));
        assert!(mgr.admitted_offline_clips(a).is_empty(), "disk data alone is not authority");
        mgr.observe_inventory(a, 5, true, Some(&[old_clip.to_profile_choice()]));
        assert_eq!(mgr.admitted_offline_clips(a), vec![old_clip.clone()]);
        mgr.observe_inventory(a, 6, false, None); // pending/failed new read fences old result
        mgr.observe_inventory(a, 5, true, Some(&[old_clip.to_profile_choice()]));
        assert!(mgr.admitted_offline_clips(a).is_empty());
        mgr.observe_inventory(a, 6, true, Some(&[new_clip.to_profile_choice()]));
        assert_eq!(mgr.admitted_offline_clips(a), vec![new_clip.clone()]);
        assert!(mgr.offline_clip_matching(a, old.item_id, old.app_id, &old.source_url).is_none());
        mgr.observe_inventory(a, 7, true, Some(&[]));
        assert!(mgr.admitted_offline_clips(a).is_empty());
        assert!(inspect_verified_clip(dir.path(), &old).is_some(), "revocation is not deletion");
        mgr.bind_login(Some(b));
        mgr.observe_inventory(a, 8, true, Some(&[new_clip.to_profile_choice()]));
        assert!(mgr.admitted_offline_clips(b).is_empty());
        mgr.bind_login(None);
        assert!(mgr.admitted_offline_clips(a).is_empty());
    }

    #[test]
    fn w53_movie_full_admission_distinguishes_duplicate_cached_revoked_and_real_release() {
        use DownloadRejection::*;
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = CacheManager::new(dir.path().to_path_buf());
        let alice = LoginScope::new(1001, 1).unwrap();
        let bob = LoginScope::new(2002, 2).unwrap();
        let specs: Vec<_> = (1..=5).map(|i|
            spec(alice.owner, i, 42, &format!("items/42/fixture_{i}.mp4"))).collect();
        let [a,b,c,d,cached] = specs.as_slice() else {unreachable!()};
        // Exact owned inventory as in the real UI route. No real network,
        // decoder or user files: the already-cached clip is synthetic.
        let items: Vec<_> = specs.iter().map(|asset| model::ProfileItemChoice {
            id: asset.item_id, app_id: asset.app_id, name: asset.name.clone(),
            movie: asset.source_url.clone(), ..Default::default()
        }).collect();
        assert!(mgr.bind_login(Some(alice)));
        mgr.observe_inventory(alice,1,true,Some(&items));
        commit_verified_bytes(dir.path(), cached, &synthetic_mp4(9)).unwrap();
        let failed = mgr.begin_current_download(alice,c.clone()).unwrap();
        assert!(mgr.finish_download(failed,Err("synthetic failure".into())));
        let first = mgr.begin_current_download(alice,a.clone()).unwrap();
        let second = mgr.begin_current_download(alice,b.clone()).unwrap();
        assert_eq!(mgr.in_flight.len(),MAX_CONCURRENT_DOWNLOADS);
        for _ in 0..3 {
            assert_eq!(mgr.begin_current_download(alice,c.clone()).err(),Some(NoSlot));
            assert_eq!(mgr.begin_current_download(alice,d.clone()).err(),Some(NoSlot));
            assert_eq!(mgr.begin_current_download(alice,a.clone()).err(),Some(AlreadyDownloading));
            assert_eq!(mgr.begin_current_download(alice,cached.clone()).err(),Some(AlreadyCached));
            assert_eq!(mgr.begin_current_download(bob,c.clone()).err(),Some(NotCurrent));
            let stale = spec(alice.owner,c.item_id,42,"items/42/unadmitted.mp4");
            assert_eq!(mgr.begin_current_download(alice,stale).err(),Some(NotCurrent));
            assert_eq!(mgr.in_flight.len(),2);
            assert_eq!(mgr.status_of(alice,c),CacheStatus::Failed);
            assert_eq!(mgr.status_of(alice,d),CacheStatus::NotDownloaded);
        }
        assert!(mgr.cancel_download(alice,&a.key()));
        assert!(first.cancel.load(Ordering::Acquire));
        assert_eq!(mgr.in_flight.len(),1,"cancel must not promote a rejected request");
        assert!(!mgr.finish_download(first,Err("late cancelled worker".into())));
        assert_eq!(mgr.in_flight.len(),1);
        let explicit = mgr.begin_current_download(alice,c.clone()).unwrap();
        assert_eq!(mgr.in_flight.len(),2);
        // Confirmed success of another worker releases a real slot, but
        // cannot start the previously refused fourth request by itself.
        assert!(mgr.execute_with_fetcher(second,|_,_| Ok(synthetic_mp4(22))));
        assert_eq!(mgr.in_flight.len(),1);
        assert_eq!(mgr.status_of(alice,d),CacheStatus::NotDownloaded);
        let fresh = mgr.begin_current_download(alice,d.clone()).unwrap();
        assert_eq!(mgr.in_flight.len(),2);
        assert_eq!(mgr.begin_current_download(alice,c.clone()).err(),Some(AlreadyDownloading));
        mgr.bind_login(Some(bob));
        assert!(explicit.cancel.load(Ordering::Acquire) && fresh.cancel.load(Ordering::Acquire));
        assert!(mgr.in_flight.is_empty());
        assert_eq!(mgr.begin_current_download(alice,d.clone()).err(),Some(NotCurrent));
        assert!(!mgr.finish_download(fresh,Err("late old owner".into())));
        assert!(!mgr.finish_download(explicit,Err("late old owner".into())));
        mgr.bind_login(Some(alice));
        assert_eq!(mgr.begin_current_download(alice,d.clone()).err(),Some(NotCurrent));
        mgr.observe_inventory(alice,2,true,Some(&items));
        let new_action = mgr.begin_current_download(alice,d.clone()).unwrap();
        assert_eq!(mgr.in_flight.len(),1);
        assert!(mgr.cancel_download(alice,&d.key()));
        assert!(new_action.cancel.load(Ordering::Acquire));
    }


    #[test]
    fn w52_m27q_account_switch_and_cancel_retire_inflight_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = CacheManager::new(dir.path().to_path_buf());
        let alice = LoginScope::new(1001, 1).unwrap();
        let bob = LoginScope::new(2002, 2).unwrap();
        mgr.bind_login(Some(alice));

        let webm_spec = spec(1001, 9, 55, "items/55/clip.webm");
        let ticket = mgr.begin_download(alice, webm_spec.clone()).unwrap();
        assert_eq!(mgr.status_of(alice, &webm_spec), CacheStatus::Downloading);

        // Switching accounts cancels the ticket; late completion is ignored and does not write.
        assert!(mgr.bind_login(Some(bob)));
        assert!(ticket.cancel.load(Ordering::Acquire));
        assert!(!mgr.execute_with_fetcher(ticket, |_, _| Ok(synthetic_webm())));
        assert!(inspect_verified_clip(dir.path(), &webm_spec).is_none());

        // Explicit cancel returns to NotDownloaded (not Failed) and leaves no file.
        mgr.bind_login(Some(alice));
        let t2 = mgr.begin_download(alice, webm_spec.clone()).unwrap();
        assert!(mgr.cancel_download(alice, &webm_spec.key()));
        assert!(t2.cancel.load(Ordering::Acquire));
        assert_eq!(mgr.status_of(alice, &webm_spec), CacheStatus::NotDownloaded);
        assert!(!mgr.execute_with_fetcher(t2, |_, _| Ok(synthetic_webm())));
        assert!(inspect_verified_clip(dir.path(), &webm_spec).is_none());

        // Fresh retry after cancel commits valid WebM cleanly.
        let t3 = mgr.begin_download(alice, webm_spec.clone()).unwrap();
        assert!(mgr.execute_with_fetcher(t3, |_, _| Ok(synthetic_webm())));
        assert_eq!(mgr.status_of(alice, &webm_spec), CacheStatus::CachedOnly);
    }

    #[test]
    fn m32i_verified_readouts_follow_format_and_decoder_capability_on_both_surfaces() {
        let local = (CacheStatus::Downloaded, OfflineStatus::Playable);
        let cache_only = (CacheStatus::CachedOnly, OfflineStatus::NoLocalDecoder);
        assert_eq!(verified_readout(MediaFormat::Mp4, true), local);
        assert_eq!(verified_readout(MediaFormat::Mp4, false), cache_only);
        assert_eq!(verified_readout(MediaFormat::Webm, true), cache_only);
        assert_eq!(verified_readout(MediaFormat::Webm, false), cache_only);
    }

    #[test]
    fn m32i_real_cache_distinguishes_receipt_missing_decoder_and_login() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = CacheManager::new(dir.path().to_owned());
        let a = LoginScope::new(1001, 7).unwrap();
        let b = LoginScope::new(1001, 8).unwrap();
        mgr.bind_login(Some(a));
        let mp4 = spec(a.owner, 7, 42, "items/42/play.mp4");
        let webm = spec(a.owner, 8, 42, "items/42/cache.webm");
        let m = commit_verified_bytes(dir.path(), &mp4, &synthetic_mp4(33)).unwrap();
        let w = commit_verified_bytes(dir.path(), &webm, &synthetic_webm()).unwrap();
        let items = [m.to_profile_choice(),w.to_profile_choice()];
        assert_eq!(mgr.offline_status(a, 7), OfflineStatus::Unconfirmed);
        assert_eq!(mgr.offline_status(a, 0), OfflineStatus::Unconfirmed);
        mgr.observe_inventory(a, 1, false, None);
        mgr.observe_inventory(a, 1, true, None); // failed, not known empty
        assert_eq!(mgr.offline_status(a, 7), OfflineStatus::Unconfirmed);
        mgr.observe_inventory(a, 2, true, Some(&items));
        assert_eq!(mgr.offline_status(a, 0), OfflineStatus::Missing);
        assert_eq!(mgr.offline_status(a, 99), OfflineStatus::Missing);
        assert_eq!(mgr.offline_status(a, 8), OfflineStatus::NoLocalDecoder);
        assert_eq!(mgr.status_of(a, &webm), CacheStatus::CachedOnly);
        let local = video::local_decode_available();
        assert_eq!(mgr.offline_status(a, 7), if local { OfflineStatus::Playable } else { OfflineStatus::NoLocalDecoder });
        assert_eq!(mgr.status_of(a, &mp4), if local { CacheStatus::Downloaded } else { CacheStatus::CachedOnly });
        assert_eq!(mgr.offline_status(b, 7), OfflineStatus::Unconfirmed);
        mgr.observe_inventory(a, 3, true, Some(&[]));
        assert_eq!(mgr.offline_status(a, 7), OfflineStatus::Missing);
        assert!(inspect_verified_clip(dir.path(), &mp4).is_some(), "readout/revocation must not delete anything");
    }

    #[test]
    fn m32i_same_length_corruption_and_decoder_rejection_are_retryable_not_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let a = LoginScope::new(1001, 7).unwrap();
        let b = LoginScope::new(1001, 8).unwrap();
        let mut mgr = CacheManager::new(dir.path().to_owned());
        mgr.bind_login(Some(a));
        let spec = spec(a.owner, 7, 42, "items/42/restore.mp4");
        let original = synthetic_mp4(1);
        let fixed = synthetic_mp4(2);
        let clip = commit_verified_bytes(dir.path(), &spec, &original).unwrap();
        mgr.observe_inventory(a, 1, true, Some(&[clip.to_profile_choice()]));
        assert_eq!(mgr.admitted_offline_clips(a), vec![clip.clone()]);
        let mut corrupt = original;
        let last = corrupt.len()-1; corrupt[last] ^= 0x3f;
        std::fs::write(&clip.path, corrupt).unwrap();
        assert!(clip.file_stat_matches(), "a same-sized corrupt MP4 still passes the old length check");
        assert!(mgr.verified_clip(a, &spec).is_none());
        assert_eq!(mgr.status_of(a, &spec), CacheStatus::Failed);
        assert_eq!(mgr.offline_status(a, 7), OfflineStatus::Missing);
        assert!(mgr.offline_clip_matching(a, 7, 42, &spec.source_url).is_none());
        let ticket = mgr.begin_download(a, spec.clone()).unwrap();
        assert!(mgr.cancel_download(a, &spec.key()));
        assert!(!mgr.execute_with_fetcher(ticket, |_,_| panic!("cancelled fetch")));
        assert_eq!(mgr.status_of(a, &spec), CacheStatus::Failed);
        let ticket = mgr.begin_download(a, spec.clone()).unwrap();
        assert!(mgr.execute_with_fetcher(ticket, |_,_| Ok(fixed.clone())));
        let repaired = mgr.verified_clip(a, &spec).unwrap();
        assert!(repaired.verify_bytes_digest(&fixed));
        assert!(!mgr.reject_clip(b, &repaired)); // stale login
        assert!(!mgr.reject_clip(a, &clip)); // stale digest
        assert!(mgr.reject_clip(a, &repaired)); // actual decoder rejected an intact copy
        assert_eq!(mgr.status_of(a, &spec), CacheStatus::Failed);
        assert!(mgr.admitted_offline_clips(a).is_empty());
        let replacement = synthetic_mp4(3);
        let ticket = mgr.begin_download(a, spec.clone()).unwrap();
        assert!(mgr.execute_with_fetcher(ticket, |_,_| Ok(replacement.clone())));
        assert!(mgr.verified_clip(a, &spec).unwrap().verify_bytes_digest(&replacement));
    }

    #[test]
    fn m55n_offline_transport_failure_and_short_read_only_retire_the_affected_clip() {
        let scope = LoginScope::new(1001, 7).unwrap();
        let good = spec(scope.owner, 7, 42, "items/42/keep.mp4");
        let current = spec(scope.owner, 8, 42, "items/42/current.mp4");
        let retired = spec(scope.owner, 8, 42, "items/42/retired.mp4");
        let missing = spec(scope.owner, 9, 42, "items/42/missing.mp4");
        let items: Vec<_> = [&good, &current, &missing]
            .into_iter()
            .map(|asset| model::ProfileItemChoice {
                id: asset.item_id,
                app_id: asset.app_id,
                name: asset.name.clone(),
                movie: asset.source_url.clone(),
                ..Default::default()
            })
            .collect();

        with_fixture_inventory(scope, &items, || {
            // Use the same manager the UI reads, but only with isolated files.
            let valid_bytes = synthetic_mp4(1);
            let (good_copy, current_copy, retired_copy, ticket) = RUNTIME.with(|slot| {
                let mut state = slot.borrow_mut();
                let manager = state.manager.as_mut().unwrap();
                (
                    commit_verified_bytes(manager.root(), &good, &valid_bytes).unwrap(),
                    commit_verified_bytes(manager.root(), &current, &synthetic_mp4(2)).unwrap(),
                    commit_verified_bytes(manager.root(), &retired, &synthetic_mp4(3)).unwrap(),
                    manager
                        .begin_current_download(scope, missing.clone())
                        .unwrap(),
                )
            });
            let installed_status =
                verified_readout(MediaFormat::Mp4, video::local_decode_available());
            assert_eq!(offline_catalog(scope), vec![good_copy.clone(), current_copy.clone()]);
            assert_eq!(offline_status(scope, good.item_id), installed_status.1);

            // No new authoritative receipt arrives, and the outstanding miss
            // fails without touching either installed copy.
            let mut disconnected = client::State::default();
            disconnected.link = client::Link::Reconnecting { attempt: 1, retry_in: 3 };
            assert!(!disconnected.online());
            observe_cm(scope, &disconnected);
            RUNTIME.with(|slot| {
                assert!(
                    slot.borrow_mut()
                        .manager
                        .as_mut()
                        .unwrap()
                        .finish_download(ticket, Err("synthetic transport unavailable".into()))
                );
            });
            assert_eq!(offline_catalog(scope), vec![good_copy.clone(), current_copy.clone()]);
            assert_eq!(status_of(scope, &missing), Some(CacheStatus::Failed));

            std::fs::OpenOptions::new()
                .write(true)
                .open(&current_copy.path)
                .unwrap()
                .set_len(current_copy.len - 1)
                .unwrap();
            assert!(current_copy.open_verified_file().is_err());
            assert_eq!(offline_status(scope, current.item_id), OfflineStatus::Missing);
            assert_eq!(offline_catalog(scope), vec![good_copy.clone()]);
            assert_eq!(offline_status(scope, good.item_id), installed_status.1);
            assert_eq!(
                offline_clip_matching(scope, good.item_id, good.app_id, &good.source_url),
                Some(good_copy.clone())
            );
            assert!(
                offline_clip_matching(scope, current.item_id, current.app_id, &current.source_url)
                    .is_none()
            );
            assert!(
                offline_clip_matching(scope, retired.item_id, retired.app_id, &retired.source_url)
                    .is_none()
            );
            assert_eq!(std::fs::read(&good_copy.path).unwrap(), valid_bytes);
            assert!(retired_copy.open_verified_file().is_ok(), "not admitted is not deletion");
        });
    }

    #[test]
    fn w52_m27q_offline_scan_rejects_foreign_owner_corrupt_receipt_and_truncated_file() {
        let dir = tempfile::tempdir().unwrap();
        let alice = LoginScope::new(1001, 1).unwrap();
        let alice_spec = spec(1001, 12, 42, "items/42/good.mp4");
        let good = commit_verified_bytes(dir.path(), &alice_spec, &synthetic_mp4(0x33)).unwrap();

        // Copy Alice's receipt + media into Bob's directory: owner check still rejects it.
        let bob_dir = owner_dir(dir.path(), 2002);
        std::fs::create_dir_all(&bob_dir).unwrap();
        let receipt_name = receipt_filename(12, &alice_spec.version);
        std::fs::copy(owner_dir(dir.path(), 1001).join(&receipt_name), bob_dir.join(&receipt_name))
            .unwrap();
        std::fs::copy(&good.path, bob_dir.join(good.path.file_name().unwrap())).unwrap();
        assert!(scan_offline_clips(dir.path(), 2002).is_empty());

        // Corrupt extra receipt in Alice's directory does not break valid entry.
        std::fs::write(owner_dir(dir.path(), 1001).join("meta-99-0000000000000000.json"), b"{bad")
            .unwrap();
        assert_eq!(scan_offline_clips(dir.path(), 1001).len(), 1);

        // Truncating media file invalidates readback immediately.
        std::fs::write(&good.path, b"short").unwrap();
        assert!(scan_offline_clips(dir.path(), 1001).is_empty());
        assert!(inspect_verified_clip(dir.path(), &alice_spec).is_none());
    }

    #[test]
    fn w52_m27q_container_validation_and_proxy_peer_policy_fail_closed() {
        assert!(validate_media_bytes(MediaFormat::Mp4, &synthetic_mp4(0x44)).is_ok());
        assert!(validate_media_bytes(MediaFormat::Webm, &synthetic_webm()).is_ok());
        assert!(validate_media_bytes(MediaFormat::Mp4, &synthetic_webm()).is_err());
        assert!(validate_media_bytes(MediaFormat::Webm, &synthetic_mp4(0x44)).is_err());
        assert!(validate_media_bytes(MediaFormat::Mp4, b"").is_err());
        assert!(validate_media_bytes(MediaFormat::Webm, b"\x1a\x45\xdf\xa3").is_err());

        let url = reqwest::Url::parse(
            "https://shared.fastly.steamstatic.com/community_assets/images/items/42/good.mp4",
        )
        .unwrap();
        assert!(same_canonical_url(url.as_str(), 42, "items/42/good.mp4"));
        assert!(!same_canonical_url(url.as_str(), 43, "items/42/good.mp4"));
        let proxy = TrustedLoopbackProxy::from_values(Some("http://127.0.0.1:7890"), None, None)
            .unwrap();
        assert!(response_peer_allowed(
            &url,
            Some("127.0.0.1:7890".parse().unwrap()),
            Some(&proxy)
        ));
        assert!(!response_peer_allowed(
            &url,
            Some("127.0.0.1:7891".parse().unwrap()),
            Some(&proxy)
        ));
        assert!(!response_peer_allowed(
            &url,
            Some("127.0.0.1:443".parse().unwrap()),
            None
        ));
        assert!(response_peer_allowed(
            &url,
            Some("198.18.0.1:443".parse().unwrap()),
            None
        ));
        assert!(default_cache_root().is_none(), "tests must never touch real cache root");
    }
}
