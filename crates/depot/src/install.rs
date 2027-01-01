//! Installing or updating depots into a game folder.
//!
//! - Files that are already correct are skipped.
//! - On updates, chunks that didn't change are copied from the installed file
//!   instead of downloaded (the old manifest says where they are).
//! - Chunks download in parallel; each is verified (SHA-1) before it's written.
//! - New files are written to `*.sirpart` and renamed when complete, so an
//!   interrupted install never leaves a half-written game file.

use crate::cdn::Cdn;
use crate::manifest::{Chunk, FileEntry, Manifest};
use crate::{Error, Result, chunk, crypto};
use futures_util::StreamExt;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub mod owned_parts;

pub struct DepotJob {
    pub depot: u32,
    pub manifest: Manifest,
    pub key: Vec<u8>,
    /// The currently installed version, if any (enables chunk reuse).
    pub old: Option<Manifest>,
}

/// Live progress, shared with the UI.
#[derive(Debug, Default)]
pub struct Progress {
    /// Bytes that must come over the network.
    pub download_total: AtomicU64,
    /// Completed network response bodies, including bodies charged to a retry.
    pub downloaded: AtomicU64,
    /// Completed and verified wire bytes, by source (never disk reuse).
    pub verified_peer_bytes: AtomicU64,
    pub verified_cdn_bytes: AtomicU64,
    pub peer_refusals: AtomicU64,
    pub peer_timeouts: AtomicU64,
    pub peer_bad_bodies: AtomicU64,
    #[doc(hidden)]
    pub peer_slot: crate::peer_source::PeerSlot,
    /// Bytes that end up on disk (including reused/skipped).
    pub disk_total: AtomicU64,
    pub disk_done: AtomicU64,
    pub files_total: AtomicUsize,
    pub files_done: AtomicUsize,
    pub paused: AtomicBool,
    pub cancel: AtomicBool,
    /// The download ended (done, failed or cancelled): progress updates stop.
    pub ended: AtomicBool,
    /// Bytes actually written to disk (not files found already complete),
    /// for an honest disk speed.
    pub written: AtomicU64,
    /// Bytes verified and reused from existing `.sirpart` staging or prior installs.
    pub bytes_reused: AtomicU64,
    /// KB/s, 0 = unlimited.
    pub limit_kbps: AtomicU64,
    /// Parallel chunk downloads.
    pub concurrency: AtomicU32,
    pub phase: std::sync::Mutex<Phase>,
    /// Things worth telling the user that don't stop the download,
    /// e.g. a part of the game this account doesn't include.
    pub notes: std::sync::Mutex<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Preparing,
    Checking,
    Downloading,
    Finishing,
    Done,
}

fn sub_sat(counter: &AtomicU64, delta: u64) {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = cur.saturating_sub(delta);
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(observed) => cur = observed,
        }
    }
}

impl Progress {
    // Staged bytes are already on disk. Neither throughput counter advances.
    fn credit_verified_stage(&self, bytes: u64, saved_wire: u64) {
        self.disk_done.fetch_add(bytes, Ordering::Relaxed);
        self.bytes_reused.fetch_add(bytes, Ordering::Relaxed);
        sub_sat(&self.download_total, saved_wire);
    }

    // A rejected response still used the network. Add its cost to the budget,
    // leaving the original reservation outstanding until the replacement verifies.
    pub(crate) fn credit_response(&self, bytes: u64, planned: u64, verified: bool) {
        let replaced = if verified { planned } else { 0 };
        if bytes >= replaced {
            self.download_total.fetch_add(bytes - replaced, Ordering::Relaxed);
        } else {
            sub_sat(&self.download_total, replaced - bytes);
        }
        self.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn set_phase(&self, p: Phase) {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner()) = p;
    }
    pub fn phase(&self) -> Phase {
        *self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn fraction(&self) -> f32 {
        let t = self.disk_total.load(Ordering::Relaxed).max(1);
        self.disk_done.load(Ordering::Relaxed) as f32 / t as f32
    }
}

#[derive(Debug, Default, Clone)]
pub struct Report {
    pub files: usize,
    pub skipped: usize,
    pub reused_bytes: u64,
    pub downloaded_bytes: u64,
    pub removed: usize,
}

/// One unit of work: produce `chunk` for `file` (download or copy).
struct Work {
    file: usize,
    chunk_index: usize,
    depot: u32,
    manifest_gid: u64,
    key: Arc<crypto::DepotKey>,
    chunk: Chunk,
    /// Where an identical chunk sits in the currently installed file.
    reuse_from: Option<(PathBuf, u64)>,
    alternate: Option<(PathBuf, u64)>,
}

/// Derive a deterministic 16-hex-char manifest fingerprint from `jobs` so
/// ARM64 resumable `.sirpart` stage directories bind tightly to depot GIDs.
pub fn manifest_hash_for_jobs(jobs: &[DepotJob]) -> String {
    let mut pairs: Vec<(u32, u64, usize)> = jobs
        .iter()
        .map(|j| (j.depot, j.manifest.gid, j.manifest.files.len()))
        .collect();
    pairs.sort_unstable();
    let mut h = Sha1::new();
    for (depot, gid, file_count) in pairs {
        h.update(depot.to_le_bytes());
        h.update(gid.to_le_bytes());
        h.update((file_count as u64).to_le_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn wait_if_paused_sync(progress: &Progress) -> Result<()> {
    loop {
        progress.check_job()?;
        if !progress.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

async fn wait_if_paused_async(progress: &Progress) -> Result<()> {
    loop {
        progress.check_job()?;
        if !progress.paused.load(Ordering::Acquire) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn verify_existing_part_chunks(file: &mut File, entry: &FileEntry, progress: &Progress) -> Result<Vec<bool>> {
    let mut verified = vec![false; entry.chunks.len()];
    let file_len = file.metadata()?.len();
    if file_len > entry.size {
        return Ok(verified);
    }
    let physical_len = file_len;
    let mut buf = Vec::new();
    for (ci, c) in entry.chunks.iter().enumerate() {
        wait_if_paused_sync(progress)?;
        if c.sha.len() != 20 || c.size == 0 || c.size as usize > chunk::MAX_CHUNK_SIZE
            || c.offset.checked_add(u64::from(c.size)).is_none_or(|end| end > physical_len)
        {
            continue;
        }
        let len = c.size as usize;
        buf.resize(len, 0);
        if file.seek(SeekFrom::Start(c.offset)).is_ok()
            && file.read_exact(&mut buf).is_ok()
            && chunk::verify(&buf, &c.sha)
        {
            verified[ci] = true;
        }
    }
    Ok(verified)
}

fn sha1_file_with_buf(path: &Path, expected_len: u64, buf: &mut [u8]) -> Option<[u8; 20]> {
    if buf.is_empty() {
        return None;
    }
    let mut f = fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) || meta.len() != expected_len {
        return None;
    }
    let mut h = Sha1::new();
    let mut remaining = expected_len;
    loop {
        // Always probe EOF, even when the expected size or remaining is zero.
        let n = f.read(buf).ok()?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64)?;
        h.update(&buf[..n]);
    }
    if remaining != 0 || f.metadata().ok()?.len() != expected_len {
        return None;
    }
    Some(h.finalize().into())
}

fn same_manifest_digest(old: &FileEntry, new: &FileEntry) -> bool {
    use crate::manifest::audit::{EMPTY_SHA1, file_digest_matches};
    // Keep the existing digest-equality protection. Add equivalence only for
    // two properly encoded empty entries; never normalize a nonempty digest.
    (new.sha.len() == 20 && old.sha == new.sha)
        || (old.size == 0 && new.size == 0 && old.chunks.is_empty() && new.chunks.is_empty()
            && file_digest_matches(0, &old.sha, &EMPTY_SHA1)
            && file_digest_matches(0, &new.sha, &EMPTY_SHA1))
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".sirpart");
    PathBuf::from(s)
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn is_windows_reserved(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return true;
    }
    if stem.len() > 3
        && stem.is_char_boundary(3)
        && (stem[..3].eq_ignore_ascii_case("COM") || stem[..3].eq_ignore_ascii_case("LPT"))
        && matches!(&stem[3..], "\u{00b9}" | "\u{00b2}" | "\u{00b3}")
    {
        return true;
    }
    false
}

fn is_valid_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    if seg.contains(['/', '\\', ':', '\0']) || seg.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    if seg.to_ascii_lowercase().ends_with(".sirpart") || is_windows_reserved(seg) {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(s)), None) if !s.is_empty())
}

/// Validate a single folder name (e.g. `<library>/steamapps/common/<folder>`).
pub fn validate_folder_name(name: &str) -> Result<String> {
    if !is_valid_segment(name) {
        return Err(Error::Format(format!("unsafe folder name: {name:?}")));
    }
    Ok(name.to_string())
}

/// Validate a relative manifest path (`\` normalized to `/`), allowing only
/// non-empty `Component::Normal` segments without reserved names or `.sirpart`.
pub fn validate_rel_path(rel: &str) -> Result<PathBuf> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(Error::Format(format!("unsafe manifest path: {rel:?}")));
    }
    let norm = rel.replace('\\', "/");
    let mut out = PathBuf::new();
    for seg in norm.split('/') {
        if !is_valid_segment(seg) {
            return Err(Error::Format(format!("unsafe manifest path: {rel:?}")));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty()
        || !out.components().all(|c| matches!(c, Component::Normal(s) if !s.is_empty()))
    {
        return Err(Error::Format(format!("unsafe manifest path: {rel:?}")));
    }
    Ok(out)
}

/// Verify `dir` (if it already exists) is a real directory, not a symlink/reparse point.
pub fn ensure_real_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if is_symlink_or_reparse(&m) => {
            Err(Error::Format(format!("refusing symlink directory: {}", dir.display())))
        }
        Ok(m) if !m.is_dir() => Err(Error::Format(format!("not a directory: {}", dir.display()))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

fn ensure_not_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if is_symlink_or_reparse(&m) => {
            Err(Error::Format(format!("refusing symlink target: {}", path.display())))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Validate `rel` and check via `symlink_metadata` that `dir` and every
/// existing component inside `dir` along `rel` is free of symlinks/reparse points.
pub fn resolve_inside(dir: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path = validate_rel_path(rel)?;
    ensure_real_dir(dir)?;
    let mut cur = dir.to_path_buf();
    let mut comps = rel_path.components().peekable();
    while let Some(c) = comps.next() {
        cur.push(c);
        let is_last = comps.peek().is_none();
        match fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) {
                    return Err(Error::Format(format!("refusing symlink path component in {rel:?}")));
                }
                if !is_last && !m.is_dir() {
                    return Err(Error::Format(format!("non-directory ancestor in {rel:?}")));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for rest in comps {
                    cur.push(rest);
                }
                break;
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
    Ok(cur)
}

/// Revocable authority for a caller whose write can be superseded while the
/// transfer is in flight. The short publish section and revocation serialize;
/// never hold this lock while awaiting network, chunks or verification.
#[derive(Clone)]
pub struct PublicationLease(Arc<Mutex<PublicationState>>);

struct PublicationState { live: bool, transfer: std::sync::Weak<Progress> }

impl PublicationLease {
    pub fn issue() -> Self {
        Self(Arc::new(Mutex::new(PublicationState { live: true, transfer: Default::default() })))
    }

    pub fn retire(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.live = false;
        if let Some(worker) = state.transfer.upgrade() { worker.cancel.store(true, Ordering::Release); }
    }

    pub fn while_current<T>(&self, operation: impl FnOnce() -> T) -> Option<T> {
        let state = self.0.lock().ok()?;
        if !state.live { return None; }
        let value = operation();
        drop(state);
        Some(value)
    }

    fn bind(&self, worker: &Arc<Progress>) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| Error::Cancelled)?;
        if !state.live { return Err(Error::Cancelled); }
        state.transfer = Arc::downgrade(worker);
        Ok(())
    }
}

fn publish_checked<T>(lease: Option<&PublicationLease>, publish: impl FnOnce() -> Result<T>) -> Result<T> {
    match lease {
        Some(lease) => lease.while_current(publish).ok_or(Error::Cancelled)?,
        None => publish(),
    }
}

pub async fn install_with_lease(cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    lease: PublicationLease) -> Result<Report>
{
    lease.bind(&progress)?;
    install_inner(cdn, dir, jobs, progress, Some(lease), None, None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None,
    ).await
}

pub async fn install(cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>) -> Result<Report> {
    install_inner(cdn, dir, jobs, progress, None, None, None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))] None,
    ).await
}

// Only the caller knows which drive was confirmed. Pass the final set of
// partial files after deduplication and verified skips, before the first write.
type Preflight = Box<dyn FnOnce(&[(PathBuf, u64)]) -> Result<()> + Send>;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub async fn install_checked(
    cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    preflight: impl FnOnce(&[(PathBuf, u64)]) -> Result<()> + Send + 'static,
) -> Result<Report> {
    install_inner(cdn, dir, jobs, progress, None, Some(Box::new(preflight)), None, None).await
}

/// Keep the locked directory descriptor and its FD-relative paths valid
/// until the last blocking task exits, even if its async parent is dropped.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub async fn install_pinned(
    cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    writer: Arc<File>, preflight: impl FnOnce(&[(PathBuf, u64)]) -> Result<()> + Send + 'static,
) -> Result<Report> {
    install_inner(cdn, dir, jobs, progress, None, Some(Box::new(preflight)), Some(writer), None).await
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub async fn install_recorded(
    cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    writer: Arc<File>, parts: Arc<owned_parts::Parts>,
    preflight: impl FnOnce(&[(PathBuf, u64)]) -> Result<()> + Send + 'static,
) -> Result<Report> {
    install_recorded_finishing(cdn, dir, jobs, progress, writer, parts, preflight, None).await
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub type RecordedFinish = Box<dyn FnOnce() -> Result<()> + Send>;

/// Finish product-specific installation while still holding the original
/// library lock, after regular permissions and before reporting Done.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub async fn install_recorded_finishing(
    cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    writer: Arc<File>, parts: Arc<owned_parts::Parts>,
    preflight: impl FnOnce(&[(PathBuf, u64)]) -> Result<()> + Send + 'static,
    finish: Option<RecordedFinish>,
) -> Result<Report> {
    let result = install_inner(cdn, dir, jobs, progress, None, Some(Box::new(preflight)), Some(writer.clone()), Some((parts.clone(), finish))).await;
    // Preserve `.sirpart` stage on transient 403/network/pause/suspend errors.
    // Run cleanup() ONLY on successful commit or explicit user cancel.
    let should_cleanup = matches!(result, Ok(_) | Err(Error::Cancelled));
    let _ = tokio::task::spawn_blocking(move || {
        let _pin = writer;
        if should_cleanup {
            parts.cleanup();
        } else {
            parts.flush_journal();
        }
    }).await;
    result
}

async fn install_inner(
    cdn: Arc<Cdn>, dir: &Path, jobs: Vec<DepotJob>, progress: Arc<Progress>,
    publication: Option<PublicationLease>, preflight: Option<Preflight>, writer: Option<Arc<File>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    recorded: Option<(Arc<owned_parts::Parts>, Option<RecordedFinish>)>,
) -> Result<Report> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (parts, finish) = match recorded {
        Some((parts, finish)) => (Some(parts), finish),
        None => (None, None),
    };
    let _peer_watch = progress.seal_peer(&jobs)?;
    progress.set_phase(Phase::Checking);
    wait_if_paused_async(&progress).await?;
    let dir_buf = dir.to_path_buf();
    let progress_plan = progress.clone();

    // Run blocking manifest validation, existing-file SHA-1 checking, and `.sirpart`
    // preallocation on a blocking thread so tokio's async workers stay responsive.
    let plan_writer = writer.clone();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let stage = parts.clone();
    let (jobs, mut report, files, skipped_rels, work, remaining_counts, pre_reused) = tokio::task::spawn_blocking(move || -> Result<_> {
        let _pin = plan_writer;
        let dir = dir_buf.as_path();
        let mut report = Report::default();
        wait_if_paused_sync(&progress_plan)?;
        ensure_real_dir(dir)?;
        for job in &jobs {
            for f in &job.manifest.files {
                validate_rel_path(&f.name)?;
            }
        }
        let mut directories = Vec::new();
        if preflight.is_none() {
            fs::create_dir_all(dir)?;
            ensure_real_dir(dir)?;
        }

        // A file can be in more than one depot (a language or platform depot
        // replacing a base file). Like Steam, the later depot's copy wins; the
        // earlier one is skipped, so the file is never written (and its
        // temporary file renamed) twice.
        let key_of = |name: &str| name.replace('\\', "/").to_lowercase();
        let mut owner: HashMap<String, usize> = HashMap::new();
        for (i, job) in jobs.iter().enumerate() {
            for f in job.manifest.files.iter().filter(|f| !f.directory) {
                owner.insert(key_of(&f.name), i);
            }
        }

        // Plan: which files need work, and where each chunk comes from.
        // The ARM commit receipt shares the checked manifest rather than
        // copying every chunk digest into another independent allocation.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        type Planned = Arc<FileEntry>;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        type Planned = FileEntry;
        let mut files: Vec<(PathBuf, String, Planned)> = Vec::new();
        let mut skipped_rels: Vec<String> = Vec::new();
        let mut work: Vec<Work> = Vec::new();
        // Reuse one 256 KiB buffer across all file checks instead of mmap/munmap per file.
        let mut hash_buf = vec![0u8; 256 * 1024];
        for (job_index, job) in jobs.iter().enumerate() {
            let mut selected = std::collections::HashSet::new();
            let key = Arc::new(crypto::DepotKey::new(&job.key)?);
            let mut old_files: HashMap<String, &FileEntry> = HashMap::new();
            // Index of every verified chunk in the installed version, for reuse.
            let mut old_chunks: HashMap<&[u8], (PathBuf, u64)> = HashMap::new();
            for f in job.old.iter().flat_map(|m| &m.files).filter(|f| !f.directory && f.link.is_none()) {
                let Ok(old_path) = resolve_inside(dir, &f.name) else { continue };
                let is_reg = fs::symlink_metadata(&old_path)
                    .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
                    .unwrap_or(false);
                if !is_reg {
                    continue;
                }
                old_files.insert(key_of(&f.name), f);
                for c in &f.chunks {
                    if c.sha.len() == 20 {
                        old_chunks.entry(c.sha.as_slice()).or_insert_with(|| (old_path.clone(), c.offset));
                    }
                }
            }
            for f in &job.manifest.files {
                wait_if_paused_sync(&progress_plan)?;
                let path = resolve_inside(dir, &f.name)?;
                if f.directory {
                    if preflight.is_some() {
                        directories.push(f.name.clone());
                    } else {
                        fs::create_dir_all(&path)?;
                        ensure_real_dir(&path)?;
                    }
                    continue;
                }
                let fkey = key_of(&f.name);
                if f.link.is_some() || owner.get(&fkey) != Some(&job_index) {
                    continue;
                }
                if !selected.insert(fkey.clone()) {
                    return Err(Error::Format("duplicate file in depot manifest".into()));
                }
                // The empty-file encoding must be valid before the existing-
                // file fast path, including installs without an owned stage.
                if f.size == 0 {
                    crate::manifest::audit::verify_layout(f)?;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if stage.is_some() && f.size != 0 {
                    crate::manifest::audit::verify_layout(f)?;
                }
                progress_plan.disk_total.fetch_add(f.size, Ordering::Relaxed);
                report.files += 1;
                // A cached manifest identifies expected content, not the bytes currently on disk.
                let physical_len = fs::symlink_metadata(&path).ok()
                    .filter(|m| !is_symlink_or_reparse(m) && m.is_file()).map(|m| m.len());
                let same_as_old = old_files.get(&fkey).is_some_and(|o| same_manifest_digest(o, f));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let checked = stage.as_ref().map(|parts| parts.intact(&path, f, &progress_plan, same_as_old)).transpose()?;
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let checked: Option<bool> = None;
                if checked.unwrap_or_else(|| {
                    physical_len == Some(f.size) && f.sha.len() == 20
                        && sha1_file_with_buf(&path, f.size, &mut hash_buf)
                            .is_some_and(|h| crate::manifest::audit::file_digest_matches(f.size, &f.sha, &h))
                }) {
                    report.skipped += 1;
                    skipped_rels.push(f.name.clone());
                    progress_plan.disk_done.fetch_add(f.size, Ordering::Relaxed);
                    continue;
                }
                if checked.is_none() && same_as_old && physical_len == Some(f.size) {
                    return Err(Error::Format("Local file differs from the unchanged manifest. Verify game files before retrying.".into()));
                }
                let idx = files.len();
                for (chunk_index, c) in f.chunks.iter().enumerate() {
                    // Either location may have changed since planning. Try the current
                    // file first, then the old manifest's location; never trust either.
                    let current = (c.sha.len() == 20 && intact_range(physical_len, c.offset, c.size))
                        .then(|| (path.clone(), c.offset));
                    let old = old_chunks.get(c.sha.as_slice()).filter(|v| Some(*v) != current.as_ref()).cloned();
                    let (reuse_from, alternate) = match current {
                        Some(found) => (Some(found), old),
                        None => (old, None),
                    };
                    if reuse_from.is_none() {
                        progress_plan.download_total.fetch_add(c.compressed as u64, Ordering::Relaxed);
                    }
                    work.push(Work { file: idx, chunk_index, depot: job.depot, manifest_gid: job.manifest.gid, key: key.clone(), chunk: c.clone(), reuse_from, alternate });
                }
                let planned = f.clone();
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let planned = Arc::new(planned);
                files.push((path, f.name.clone(), planned));
            }
        }
        progress_plan.files_total.store(files.len(), Ordering::Relaxed);

        if let Some(check) = preflight {
            if progress_plan.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(stage) = &stage {
                stage.check_plan(&report, files.len())?;
            }
            let staged: Vec<_> = files.iter().enumerate().map(|(_idx, (path, _, f))| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(stage) = &stage { return (stage.planned(dir, _idx), f.size); }
                (part_path(path), f.size)
            }).collect();
            check(&staged)?;
            if progress_plan.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            ensure_real_dir(dir)?;
            fs::create_dir_all(dir)?;
            ensure_real_dir(dir)?;
            for name in directories {
                let path = resolve_inside(dir, &name)?;
                fs::create_dir_all(&path)?;
                ensure_real_dir(&path)?;
            }
        }

        // Pre-allocate partial files and verify any existing `.sirpart` chunks via SHA-1.
        wait_if_paused_sync(&progress_plan)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(stage) = &stage {
            stage.begin(dir)?;
        }
        let mut verified_by_file: Vec<Vec<bool>> = Vec::with_capacity(files.len());
        for (_idx, (path, rel, f)) in files.iter().enumerate() {
            wait_if_paused_sync(&progress_plan)?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let checked = resolve_inside(dir, rel)?;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(stage) = &stage {
                let verified = stage.allocate(_idx, rel, Arc::clone(f))?;
                verified_by_file.push(verified);
                continue;
            }
            crate::manifest::audit::verify_layout(f)?;
            let part = part_path(&checked);
            ensure_not_symlink(&part)?;
            let mut file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&part)?;
            let meta = file.metadata()?;
            if !meta.is_file() || is_symlink_or_reparse(&meta) {
                return Err(Error::Format("not a regular partial download".into()));
            }
            // A short stage may still contain complete chunks after a drop.
            // Check physical bytes BEFORE extending; never credit padding or a
            // truncated tail. Preserve the separate ARM owned-stage policy.
            let verified = if meta.len() != 0 && meta.len() <= f.size && !f.chunks.is_empty() {
                verify_existing_part_chunks(&mut file, f, &progress_plan)?
            } else {
                vec![false; f.chunks.len()]
            };
            if meta.len() != f.size { file.set_len(f.size)?; }
            verified_by_file.push(verified);
        }

        // Skip chunks already SHA-1 verified in `.sirpart` and credit telemetry cleanly.
        let mut pre_reused = 0u64;
        let mut subtracted_download = 0u64;
        let mut remaining_counts: Vec<usize> = Vec::with_capacity(files.len());
        work.retain(|w| {
            let already_ok = verified_by_file
                .get(w.file)
                .and_then(|v| v.get(w.chunk_index))
                .copied()
                .unwrap_or(false);
            if already_ok {
                pre_reused = pre_reused.saturating_add(w.chunk.size as u64);
                if w.reuse_from.is_none() {
                    subtracted_download = subtracted_download.saturating_add(w.chunk.compressed as u64);
                }
                false
            } else {
                true
            }
        });
        progress_plan.credit_verified_stage(pre_reused, subtracted_download);

        // Empty files or files whose `.sirpart` chunks are 100% verified are already
        // staged; defer renaming into final paths until Phase::Finishing so an
        // interrupted multi-file update never leaves a half-updated directory.
        for (idx, (_path, _rel, f)) in files.iter().enumerate() {
            let unverified = verified_by_file[idx].iter().filter(|&&v| !v).count();
            if f.chunks.is_empty() || unverified == 0 {
                remaining_counts.push(usize::MAX);
                wait_if_paused_sync(&progress_plan)?;
                progress_plan.files_done.fetch_add(1, Ordering::Relaxed);
            } else {
                remaining_counts.push(unverified);
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(stage) = &stage {
            stage.flush_journal();
        }
        Ok((jobs, report, files, skipped_rels, work, remaining_counts, pre_reused))
    })
    .await
    .map_err(|e| Error::Format(format!("install plan task failed: {e}")))??;

    let remaining: Arc<Vec<AtomicUsize>> = Arc::new(
        remaining_counts.into_iter().map(AtomicUsize::new).collect(),
    );

    wait_if_paused_async(&progress).await?;
    progress.set_phase(Phase::Downloading);
    let files = Arc::new(files);
    // Keep a small bounded pool of open `.sirpart` handles so multi-thousand-chunk
    // files use positional writes (`pwrite`/`seek_write`) instead of open+close per chunk.
    let open_handles: Arc<Mutex<HashMap<usize, Arc<File>>>> = Arc::new(Mutex::new(HashMap::new()));
    let reused = Arc::new(AtomicU64::new(pre_reused));
    let clock = Arc::new(Mutex::new(RateClock::default()));
    let dir_buf = dir.to_path_buf();
    let concurrency = progress.concurrency.load(Ordering::Relaxed).clamp(1, 64) as usize;
    let writes = Arc::new(Semaphore::new(concurrency));
    let chunk_stream = futures_util::stream::iter(work.into_iter().map(|w| {
        let (cdn, files, remaining, open_handles, progress, reused, dir_buf) = (
            cdn.clone(),
            files.clone(),
            remaining.clone(),
            open_handles.clone(),
            progress.clone(),
            reused.clone(),
            dir_buf.clone(),
        );
        let writes = writes.clone();
        let clock = clock.clone();
        let chunk_writer = writer.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let stage = parts.clone();
        async move {
            loop {
                if progress.cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                if !progress.paused.load(Ordering::Relaxed) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let data = match &w.reuse_from {
                Some((src, off)) => {
                    let src = src.clone();
                    let off = *off;
                    let size = w.chunk.size as usize;
                    let sha = w.chunk.sha.clone();
                    let alternate = w.alternate.clone();
                    let read_pin = chunk_writer.clone();
                    let reused_data = tokio::task::spawn_blocking(move || {
                        let _pin = read_pin;
                        let verified = |p: &Path, at| read_range(p, at, size).filter(|d| chunk::verify(d, &sha));
                        verified(&src, off).or_else(|| alternate.as_ref().and_then(|(p, at)| verified(p, *at)))
                    })
                    .await
                    .ok()
                    .flatten();
                    match reused_data {
                        Some(d) => {
                            let len = d.len() as u64;
                            reused.fetch_add(len, Ordering::Relaxed);
                            progress.bytes_reused.fetch_add(len, Ordering::Relaxed);
                            d
                        }
                        None => {
                            progress.download_total.fetch_add(w.chunk.compressed as u64, Ordering::Relaxed);
                            download(&cdn, &w, &progress, &clock).await?
                        }
                    }
                }
                None => download(&cdn, &w, &progress, &clock).await?,
            };
            wait_if_paused_async(&progress).await?;
            if data.len() != w.chunk.size as usize || !chunk::verify(&data, &w.chunk.sha) {
                return Err(Error::Format("chunk length or digest differs from manifest".into()));
            }
            let data_len = data.len() as u64;
            let file_idx = w.file;
            let chunk_offset = w.chunk.offset;
            let permit = writes.acquire_owned().await.expect("write semaphore is never closed");
            tokio::task::spawn_blocking(move || -> Result<()> {
                let _pin = chunk_writer;
                let _permit = permit;
                if progress.cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let (path, rel, _entry) = &files[file_idx];
                let handle = {
                    let existing = open_handles.lock().unwrap_or_else(|e| e.into_inner()).get(&file_idx).cloned();
                    match existing {
                        Some(h) => h,
                        None => {
                            resolve_inside(&dir_buf, rel)?;
                            let open = || -> Result<File> {
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                if let Some(stage) = &stage { return stage.open(file_idx); }
                                let part = part_path(path);
                                ensure_not_symlink(&part)?;
                                Ok(OpenOptions::new().write(true).open(&part)?)
                            };
                            let f = Arc::new(open()?);
                            let mut map = open_handles.lock().unwrap_or_else(|e| e.into_inner());
                            if map.len() >= 32 {
                                map.clear();
                            }
                            map.entry(file_idx).or_insert_with(|| f.clone()).clone()
                        }
                    }
                };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(stage) = &stage { stage.check(file_idx, &handle, None)?; }
                write_file_at(&handle, chunk_offset, &data, &progress)?;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(stage) = &stage { stage.check(file_idx, &handle, Some((chunk_offset, data.len())))?; }
                drop(handle);
                progress.disk_done.fetch_add(data_len, Ordering::Relaxed);
                if remaining[file_idx].fetch_sub(1, Ordering::AcqRel) == 1 {
                    // Release any cached handle once all chunks for this file are staged
                    // (mandatory on Windows before Phase::Finishing verifies & renames).
                    open_handles.lock().unwrap_or_else(|e| e.into_inner()).remove(&file_idx);
                    progress.files_done.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            })
            .await
            .map_err(|e| Error::Format(format!("chunk write task failed: {e}")))?
        }
    }))
    .buffer_unordered(concurrency);

    let mut stream = chunk_stream;
    let mut failure = None;
    while let Some(result) = stream.next().await {
        if let Err(error) = result {
            failure = Some(error);
            break;
        }
    }
    drop(stream);
    // A dropped spawn_blocking handle does not stop its writes. Wait before
    // returning so cancellation cleanup or a retry cannot race a part-file write.
    if let Some(error) = failure {
        let _drained = writes.acquire_many(concurrency as u32).await.expect("write semaphore is never closed");
        return Err(error);
    }
    open_handles.lock().unwrap_or_else(|e| e.into_inner()).clear();

    // Verify all staged files before the first rename, commit atomically, remove
    // obsolete files, and apply executable bits on a blocking thread.
    progress.set_phase(Phase::Finishing);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let committed_by_owned_stage = if let Some(stage) = parts {
        let pin = writer.clone();
        let state = progress.clone();
        let count = files.len();
        tokio::task::spawn_blocking(move || {
            let _pin = pin;
            state.check_job()?;
            stage.commit(&state, count)
        }).await.map_err(|e| Error::Format(format!("install commit task failed: {e}")))??;
        true
    } else {
        false
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let committed_by_owned_stage = false;

    let dir_finish = dir.to_path_buf();
    let files_finish = files.clone();
    let progress_finish = progress.clone();
    let removed = tokio::task::spawn_blocking(move || -> Result<usize> {
        let _pin = writer;
        let dir = dir_finish.as_path();
        if !committed_by_owned_stage {
            // Barrier pass 1: verify & sync EVERY staged `.sirpart` BEFORE the first rename
            // so a corrupt/tampered stage or cancellation never leaves a torn update on disk.
            for (path, rel, entry) in files_finish.iter() {
                wait_if_paused_sync(&progress_finish)?;
                resolve_inside(dir, rel)?;
                verify_and_sync_part(path, entry, &progress_finish)?;
            }
            progress_finish.check_job()?;
        }
        // Linearization boundary: verification is complete but not one file
        // has been promoted. A retired Workshop ticket cannot alter live content.
        publish_checked(publication.as_ref(), || {
            if !committed_by_owned_stage {
                // Commit pass 2: promote every verified `.sirpart` into its final destination.
                for (path, rel, _) in files_finish.iter() {
                    resolve_inside(dir, rel)?;
                    finish_file(path)?;
                }
                // Post-commit cleanup: remove any stale `.sirpart` left beside verified skipped files.
                for rel in &skipped_rels {
                    if let Ok(path) = resolve_inside(dir, rel) {
                        let stale_part = part_path(&path);
                        if let Ok(meta) = fs::symlink_metadata(&stale_part) {
                            if !is_symlink_or_reparse(&meta) && meta.is_file() {
                                let _ = fs::remove_file(&stale_part);
                            }
                        }
                    }
                }
            }
            let mut removed = 0usize;
            for f in obsolete_files(&jobs) {
                if let Ok(path) = resolve_inside(dir, &f.name)
                    && fs::remove_file(path).is_ok()
                {
                    removed += 1;
                }
            }
            #[cfg(unix)]
            for job in &jobs {
                for f in job.manifest.files.iter().filter(|f| !f.directory && f.link.is_none()) {
                    match resolve_inside(dir, &f.name) {
                        Ok(p) if f.executable || looks_executable(&p) => {
                            if let Err(e) = make_executable(&p) {
                                tracing::warn!("couldn't mark {} executable: {e}", f.name);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!("couldn't mark {} executable: {e}", f.name),
                    }
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Some(finish) = finish { finish()?; }
            Ok(removed)
        })
    })
    .await
    .map_err(|e| Error::Format(format!("install finishing task failed: {e}")))??;
    report.removed = removed;
    report.reused_bytes = reused.load(Ordering::Relaxed);
    report.downloaded_bytes = progress.downloaded.load(Ordering::Relaxed);
    progress.set_phase(Phase::Done);
    Ok(report)
}

#[cfg(test)]
#[test]
fn w53_retired_publication_lease_preserves_verified_part_and_live_file() {
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("aurora-w53-lease-{}-{nonce}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("fixture.dat");
    fs::write(&path, b"existing local file").unwrap();
    fs::write(part_path(&path), b"verified candidate").unwrap();
    let old = PublicationLease::issue();
    let worker = Arc::new(Progress::default());
    old.bind(&worker).unwrap();
    old.retire();
    assert!(worker.cancel.load(Ordering::Acquire));
    assert!(matches!(publish_checked(Some(&old), || finish_file(&path)), Err(Error::Cancelled)));
    assert_eq!(fs::read(&path).unwrap(), b"existing local file");
    assert_eq!(fs::read(part_path(&path)).unwrap(), b"verified candidate");
    let fresh = PublicationLease::issue();
    publish_checked(Some(&fresh), || finish_file(&path)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"verified candidate");
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&root).unwrap();
}

// Ownership can move between depots on a branch or language change.
// Finalization must protect every path in the new plan, including files
// already present and skipped during the write phase.
fn obsolete_files(jobs: &[DepotJob]) -> impl Iterator<Item = &FileEntry> {
    let key = |name: &str| name.replace('\\', "/").to_lowercase();
    let mut keep = std::collections::HashSet::new();
    if jobs.iter().any(|job| job.old.is_some()) {
        keep.extend(jobs.iter().flat_map(|job| &job.manifest.files).map(|file| key(&file.name)));
    }
    jobs.iter().filter_map(|job| job.old.as_ref()).flat_map(|old| &old.files)
        .filter(move |file| !file.directory && !keep.contains(&key(&file.name)))
}

async fn decode_packet(raw: Vec<u8>, w: &Work) -> std::result::Result<Result<Vec<u8>>, tokio::task::JoinError> {
    let key = w.key.clone();
    let sha = w.chunk.sha.clone();
    let size = w.chunk.size;
    tokio::task::spawn_blocking(move || {
        chunk::decode_verified_with_key(&raw, &key, size, &sha, &mut Vec::new())
    }).await
}

// One optional packet before the original bounded CDN retry loop. The peer
// sees only manifest chunk metadata and never supplies paths, keys or URLs.
async fn try_peer(w: &Work, progress: &Progress, clock: &Mutex<RateClock>) -> Result<Option<Vec<u8>>> {
    progress.check_job()?;
    let Some(request) = crate::PeerChunkRequest::for_chunk(w.depot, w.manifest_gid, &w.chunk) else { return Ok(None); };
    let started = Instant::now();
    let Some((raw, _permit)) = progress.peer_packet(request).await? else { return Ok(None); };
    let bytes = raw.len() as u64;
    let planned = u64::from(request.wire_size);
    let decoded = if bytes == planned {
        decode_packet(raw, w).await.map_err(|e| Error::Format(format!("chunk decode task failed: {e}")))?
    } else { Err(Error::Format("incomplete peer chunk".into())) };
    let eligible = progress.check_job();
    let use_body = eligible.is_ok() && decoded.is_ok() && !progress.paused.load(Ordering::Acquire);
    progress.credit_response(bytes, planned, use_body);
    eligible?;
    throttle(progress, bytes, started, clock).await?;
    progress.check_job()?;
    if let Ok(body) = decoded {
        if use_body {
            progress.verified_peer_bytes.fetch_add(bytes, Ordering::Relaxed);
            return Ok(Some(body));
        }
    } else {
        progress.peer_bad_bodies.fetch_add(1, Ordering::Relaxed);
    }
    Ok(None)
}

async fn download(cdn: &Cdn, w: &Work, progress: &Progress, clock: &Mutex<RateClock>) -> Result<Vec<u8>> {
    select_download(w, progress, clock, download_cdn(cdn, w, progress, clock)).await
}

// The existing authorized CDN future is lazy: it is not polled on a verified
// peer hit, a cancelled install, or a revoked worker lease.
async fn select_download(
    w: &Work, progress: &Progress, clock: &Mutex<RateClock>,
    fallback: impl std::future::Future<Output = Result<Vec<u8>>>,
) -> Result<Vec<u8>> {
    if w.chunk.sha.len() != 20 || w.chunk.size == 0 || w.chunk.size as usize > chunk::MAX_CHUNK_SIZE {
        return Err(Error::Format("invalid chunk metadata in manifest".into()));
    }
    wait_if_paused_async(progress).await?;
    if let Some(body) = try_peer(w, progress, clock).await? { return Ok(body); }
    wait_if_paused_async(progress).await?;
    fallback.await
}

// Keep the existing origin retry signals distinct from transport/join/lease
// failure. Each completed wire body is charged once, including replacement.
async fn accept_cdn_body(w: &Work, progress: &Progress, clock: &Mutex<RateClock>,
    requested: Instant, raw: Vec<u8>) -> Result<Result<Vec<u8>>> {
    let bytes = raw.len() as u64;
    let decoded = decode_packet(raw, w).await;
    let eligible = progress.check_job();
    progress.credit_response(bytes, u64::from(w.chunk.compressed), eligible.is_ok() && matches!(&decoded, Ok(Ok(_))));
    eligible?;
    throttle(progress, bytes, requested, clock).await?;
    progress.check_job()?;
    let body = decoded.map_err(|e| Error::Format(format!("chunk decode task failed: {e}")))?;
    if body.is_ok() { progress.verified_cdn_bytes.fetch_add(bytes, Ordering::Relaxed); }
    Ok(body)
}

async fn download_cdn(cdn: &Cdn, w: &Work, progress: &Progress, clock: &Mutex<RateClock>) -> Result<Vec<u8>> {
    let mut last = None;
    let mut bad_origins = Vec::with_capacity(2);
    let mut all_close_delimited_trunc = true;
    for attempt in 0..3 {
        // Transport has its own bounded retries. Only back off here when the
        // previous HTTP payload failed decode/length/digest verification.
        if let Some(delay) = integrity_retry_delay(attempt, w.chunk.offset ^ u64::from(w.depot)) {
            let end = tokio::time::Instant::now() + delay;
            loop {
                wait_if_paused_async(progress).await?;
                let left = end.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() { break; }
                tokio::time::sleep(left.min(Duration::from_millis(50))).await;
            }
        }
        wait_if_paused_async(progress).await?;
        let requested = Instant::now();
        let (raw, meta) = cdn.chunk_from_meta(w.depot, &w.chunk.sha, &bad_origins).await?;
        let looks_truncated_wire = !meta.had_content_length
            && (raw.len() < 32
                || raw.len() % 16 != 0
                || (w.chunk.compressed > 0 && raw.len() < w.chunk.compressed as usize));
        match accept_cdn_body(w, progress, clock, requested, raw).await? {
            Ok(data) => return Ok(data),
            Err(e) => {
                if !looks_truncated_wire {
                    all_close_delimited_trunc = false;
                }
                // Demote the bad origin globally and reset pooled proxy sockets on
                // truncated/proxied responses so parallel workers do not keep hitting it.
                cdn.report_corrupt_origin(&meta.origin, looks_truncated_wire || cdn.uses_proxy());
                if !bad_origins.contains(&meta.origin) {
                    bad_origins.push(meta.origin);
                }
                last = Some(e);
            }
        }
    }
    if all_close_delimited_trunc && last.is_some() {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "truncated close-delimited CDN chunk response",
        )));
    }
    Err(last.unwrap_or(Error::NoServers))
}

// Separate retry timelines across chunks without disclosing content or credentials.
fn integrity_retry_delay(attempt: u8, salt: u64) -> Option<Duration> {
    match attempt {
        1 | 2 => Some(Duration::from_millis((200u64 << (attempt - 1)) + salt % 97)),
        _ => None,
    }
}

// FIFO byte tickets share one pacing budget. Reprice only the outstanding
// bytes on a limit change; already elapsed time and other workers' tickets
// are neither charged twice nor released as a burst.
const BYTE_NANOS: u128 = 1_000_000_000;
const RATE_POLL: Duration = Duration::from_millis(50);

#[derive(Default)]
struct RateClock {
    limit: u64,
    at: Option<Instant>,
    issued: u128,
    served: u128,
}

impl RateClock {
    fn advance(&mut self, now: Instant, limit: u64) {
        let previous = self.at.get_or_insert(now);
        if now > *previous {
            let elapsed = now.duration_since(*previous).as_nanos();
            let credit = elapsed.saturating_mul(u128::from(self.limit) * 1024);
            self.served = self.served.saturating_add(credit).min(self.issued);
            *previous = now;
        }
        self.limit = limit;
        if limit == 0 { self.served = self.issued; }
    }

    fn reserve(&mut self, requested: Instant, now: Instant, limit: u64, bytes: u64) -> u128 {
        // Overlapping requests can arrive out of order. Never rewind this
        // timeline or retroactively apply a new cap to a previous interval.
        let start = if self.at.is_some() && self.limit != limit { now } else { requested };
        self.advance(start, limit);
        self.issued += u128::from(bytes) * BYTE_NANOS;
        self.advance(now, limit);
        self.issued
    }

    fn delay(&mut self, ticket: u128, now: Instant, limit: u64) -> Duration {
        self.advance(now, limit);
        let debt = ticket.saturating_sub(self.served);
        if debt == 0 || limit == 0 { return Duration::ZERO; }
        let ns = debt.div_ceil(u128::from(limit) * 1024).min(RATE_POLL.as_nanos());
        Duration::from_nanos(ns as u64)
    }
}

async fn throttle(progress: &Progress, bytes: u64, requested: Instant, clock: &Mutex<RateClock>) -> Result<()> {
    let ticket = {
        let mut clock = clock.lock().unwrap_or_else(|e| e.into_inner());
        clock.reserve(requested, Instant::now(), progress.limit_kbps.load(Ordering::Acquire), bytes)
    };
    loop {
        if progress.cancel.load(Ordering::Acquire) { return Err(Error::Cancelled); }
        let delay = {
            let mut clock = clock.lock().unwrap_or_else(|e| e.into_inner());
            clock.delay(ticket, Instant::now(), progress.limit_kbps.load(Ordering::Acquire))
        };
        if delay.is_zero() { return Ok(()); }
        tokio::time::sleep(delay).await;
    }
}

#[test]
fn rate_clock_reprices_unpaid_bytes_without_releasing_other_workers() {
    let mut c = RateClock::default();
    let t = Instant::now();
    let ms = |n| t + Duration::from_millis(n);
    let a = c.reserve(t, t, 8, 8192);
    let b = c.reserve(t, t, 8, 8192);
    assert_eq!(c.delay(a, ms(500), 2), RATE_POLL); // 4096 bytes paid at 8 KiB/s
    assert!(!c.delay(a, ms(2499), 2).is_zero());
    assert!(c.delay(a, ms(2500), 2).is_zero());
    assert_eq!(c.delay(b, ms(2500), 16), RATE_POLL);
    assert!(!c.delay(b, ms(2999), 16).is_zero());
    assert!(c.delay(b, ms(3000), 16).is_zero());
    let d = c.reserve(ms(3000), ms(3000), 1, 1 << 20);
    assert!(c.delay(d, ms(3000), 0).is_zero());
    let e = c.reserve(ms(3000), ms(3000), 1, 1024);
    assert!(c.delay(d, ms(3000), 1).is_zero());
    assert_eq!(c.delay(e, ms(3000), 1), RATE_POLL);
    assert!(c.delay(e, ms(4000), 1).is_zero());
}

#[tokio::test]
async fn sleeping_throttle_observes_unlimited_and_cancellation() {
    for cancel in [false, true] {
        let p = Arc::new(Progress::default());
        p.limit_kbps.store(1, Ordering::Release);
        let pc = p.clone();
        let (ready, waiting) = tokio::sync::oneshot::channel();
        let worker = tokio::spawn(async move {
            let clock = Mutex::new(RateClock::default());
            let _ = ready.send(());
            throttle(&pc, 1 << 20, Instant::now(), &clock).await
        });
        waiting.await.unwrap();
        if cancel { p.cancel.store(true, Ordering::Release); } else { p.limit_kbps.store(0, Ordering::Release); }
        let result = tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap().unwrap();
        if cancel { assert!(matches!(result, Err(Error::Cancelled))); } else { result.unwrap(); }
    }
}

fn intact_range(physical_len: Option<u64>, offset: u64, size: u32) -> bool {
    size != 0 && size as usize <= chunk::MAX_CHUNK_SIZE
        && offset.checked_add(u64::from(size)).zip(physical_len).is_some_and(|(end, n)| end <= n)
}

fn read_range(path: &Path, offset: u64, len: usize) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return None;
    }
    if !intact_range(Some(meta.len()), offset, u32::try_from(len).ok()?) { return None; }
    let mut f = fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn write_file_at(file: &File, mut offset: u64, mut data: &[u8], progress: &Progress) -> Result<()> {
    while !data.is_empty() {
        progress.check_job()?;
        #[cfg(unix)]
        let next = std::os::unix::fs::FileExt::write_at(file, data, offset);
        #[cfg(windows)]
        let next = std::os::windows::fs::FileExt::seek_write(file, data, offset);
        let n = match next {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 { return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into()); }
        // Count even a short write followed by an I/O or publication error;
        // disk_done is a separate counter for fully materialized chunks.
        progress.written.fetch_add(n as u64, Ordering::Relaxed);
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Detect native executables and scripts by magic bytes so depots uploaded from
/// Windows without `EDepotFileFlag::Executable` (e.g. Celeste) still launch.
#[cfg(unix)]
fn looks_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() || meta.len() < 2 {
        return false;
    }
    if meta.permissions().mode() & 0o100 != 0 {
        return false;
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 4];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return false,
        }
    }
    if n >= 2 && &buf[..2] == b"#!" {
        return true;
    }
    if n == 4 && &buf == b"\x7fELF" {
        return true;
    }
    #[cfg(target_os = "macos")]
    if n == 4
        && matches!(
            buf,
            [0xfe, 0xed, 0xfa, 0xce | 0xcf]
                | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe]
                | [0xbe, 0xba, 0xfe, 0xca]
        )
    {
        return true;
    }
    false
}

/// Add the x bits wherever the r bits are (like `chmod +x` with a umask).
#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "refusing non-regular file"));
    }
    let mode = meta.permissions().mode();
    let want = mode | ((mode & 0o444) >> 2);
    if want != mode {
        fs::set_permissions(path, fs::Permissions::from_mode(want))?;
    }
    Ok(())
}

struct CancellableRead<'a>(&'a mut File, &'a Progress);

impl Read for CancellableRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.1.cancel.load(Ordering::Acquire) {
            return Err(std::io::Error::other("cancelled"));
        }
        self.0.read(buf)
    }
}

/// Verify the staged `.sirpart` file on disk (layout, exact size, every chunk
/// SHA-1, and whole-file SHA-1) and flush it to disk before commit.
fn verify_and_sync_part(path: &Path, entry: &FileEntry, progress: &Progress) -> Result<()> {
    if progress.cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    let part = part_path(path);
    ensure_not_symlink(&part)?;
    let mut file = OpenOptions::new().read(true).write(true).open(&part)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_symlink_or_reparse(&meta) {
        return Err(Error::Format("not a regular partial download".into()));
    }
    let verified = crate::manifest::audit::verify_contents(entry, CancellableRead(&mut file, progress));
    if progress.cancel.load(Ordering::Acquire) {
        return Err(Error::Cancelled);
    }
    verified?;
    file.sync_all()?;
    Ok(())
}

/// Promote a verified sibling stage with a *single* replacement. Isolating
/// the two operations lets the disk-full case be tested without filling a disk.
fn finish_file(path: &Path) -> Result<()> {
    finish_file_with(path, check_promotion_paths, |part, target| fs::rename(part, target))
}

fn check_promotion_paths(part: &Path, target: &Path) -> Result<()> {
    ensure_not_symlink(part)?;
    ensure_not_symlink(target)?;
    #[cfg(windows)]
    {
        let part_meta = fs::symlink_metadata(part)?;
        if is_symlink_or_reparse(&part_meta) {
            return Err(Error::Format(format!("refusing symlink target: {}", part.display())));
        }
    }
    Ok(())
}

fn finish_file_with(
    target: &Path,
    check: impl FnOnce(&Path, &Path) -> Result<()>,
    replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let part = part_path(target);
    check(&part, target)?;
    // std::fs::rename supports replacement on Windows too. Removing target
    // first loses the known-good version on a full disk or a sharing error.
    replace(&part, target)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod exec_tests {
    use super::*;

    #[test]
    fn marks_programs_executable() {
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("sir-exec-{}", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        super::make_executable(&p).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o755);
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn detects_elf_and_shebang_without_flag() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = std::env::temp_dir().join(format!("sir-magic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let elf = root.join("game.bin.x86_64");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00").unwrap();
        fs::set_permissions(&elf, fs::Permissions::from_mode(0o644)).unwrap();

        let script = root.join("launch");
        fs::write(&script, b"#!/bin/bash\nexec ./game.bin.x86_64\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

        let data = root.join("readme.txt");
        fs::write(&data, b"not a binary").unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o644)).unwrap();

        let empty = root.join("empty");
        fs::write(&empty, b"").unwrap();
        fs::set_permissions(&empty, fs::Permissions::from_mode(0o644)).unwrap();

        let link = root.join("link_elf");
        symlink(&elf, &link).unwrap();

        assert!(looks_executable(&elf));
        assert!(looks_executable(&script));
        assert!(!looks_executable(&data));
        assert!(!looks_executable(&empty));
        assert!(!looks_executable(&link));

        // Already-executable files are skipped without re-chmodding.
        make_executable(&elf).unwrap();
        assert!(!looks_executable(&elf));

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn install_marks_unflagged_elf_and_shebang_executable() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("sir-install-magic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let elf_bytes = b"\x7fELF\x02\x01\x01\x00";
        let script_bytes = b"#!/bin/sh\necho hi\n";
        let txt_bytes = b"plain text";
        for (name, bytes) in [("Celeste.bin.x86_64", &elf_bytes[..]), ("Celeste", &script_bytes[..]), ("readme.txt", &txt_bytes[..])] {
            let p = dir.join(name);
            fs::write(&p, bytes).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let entry = |name: &str, bytes: &[u8]| FileEntry {
            name: name.into(),
            size: bytes.len() as u64,
            sha: Sha1::digest(bytes).to_vec(),
            chunks: vec![],
            directory: false,
            executable: false,
            link: None,
        };
        let m = Manifest {
            depot: 1,
            gid: 1,
            files: vec![
                entry("Celeste.bin.x86_64", elf_bytes),
                entry("Celeste", script_bytes),
                entry("readme.txt", txt_bytes),
            ],
            ..Default::default()
        };
        let job = DepotJob { depot: 1, manifest: m, key: vec![0; 32], old: None };
        install(Arc::new(Cdn::new(vec![])), &dir, vec![job], Arc::new(Progress::default())).await.unwrap();

        assert_eq!(fs::metadata(dir.join("Celeste.bin.x86_64")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::metadata(dir.join("Celeste")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::metadata(dir.join("readme.txt")).unwrap().permissions().mode() & 0o777, 0o644);

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn finishing_keeps_files_that_move_between_depots() {
        let manifest = |names: &[&str]| Manifest {
            files: names.iter().map(|name| empty_file(name)).collect(),
            ..Default::default()
        };
        let jobs = [
            DepotJob { depot: 1, key: vec![], manifest: manifest(&["base"]),
                old: Some(manifest(&["shared.bin", "Audio\\line.wav", "obsolete.bin"])) },
            DepotJob { depot: 2, key: vec![], manifest: manifest(&["shared.bin", "audio/line.wav"]), old: None },
        ];
        let obsolete: Vec<_> = obsolete_files(&jobs).map(|f| f.name.as_str()).collect();
        assert_eq!(obsolete, ["obsolete.bin"]);
    }

    fn empty_file(name: &str) -> FileEntry {
        FileEntry {
            name: name.into(),
            size: 0,
            sha: Sha1::digest(b"").to_vec(),
            chunks: vec![],
            directory: false,
            executable: true,
            link: None,
        }
    }

    #[tokio::test]
    async fn steampipe_empty_files_install_and_skip_both_valid_digest_encodings() {
        use crate::manifest::audit::{EMPTY_SHA1, ZERO_SHA1};
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-empty-file-{}-{nonce}", std::process::id()));
        // Exclusive synthetic directory only. No recursive cleanup.
        fs::create_dir(&dir).unwrap();
        let steam = FileEntry { sha: ZERO_SHA1.to_vec(), executable: false, ..empty_file("steam") };
        let legacy = FileEntry { executable: false, ..empty_file("legacy") };
        let manifest = |files| Manifest { depot: 1, gid: 1, files, ..Default::default() };
        let make_job = |files, old| DepotJob { depot: 1, manifest: manifest(files), key: vec![0; 32], old };
        let cdn = Arc::new(Cdn::new(vec![]));
        let first = install(cdn.clone(), &dir, vec![make_job(vec![steam.clone(), legacy.clone()], None)],
            Arc::new(Progress::default())).await.unwrap();
        assert_eq!((first.files, first.skipped), (2, 0));
        assert_eq!(fs::read(dir.join("steam")).unwrap(), b"");
        assert_eq!(fs::read(dir.join("legacy")).unwrap(), b"");
        assert!(!dir.join("steam.sirpart").exists());
        assert!(!dir.join("legacy.sirpart").exists());

        let steam_canonical = FileEntry { sha: EMPTY_SHA1.to_vec(), ..steam.clone() };
        let legacy_sentinel = FileEntry { sha: ZERO_SHA1.to_vec(), ..legacy.clone() };
        assert!(same_manifest_digest(&steam, &steam_canonical));
        assert!(same_manifest_digest(&legacy, &legacy_sentinel));
        let nonempty = FileEntry { size: 1, ..steam.clone() };
        assert!(!same_manifest_digest(&nonempty, &steam_canonical));
        assert!(!same_manifest_digest(&steam, &FileEntry { sha: vec![0x11; 20], ..steam.clone() }));
        let second = install(cdn.clone(), &dir,
            vec![make_job(vec![steam_canonical, legacy_sentinel], Some(manifest(vec![steam.clone(), legacy.clone()])))],
            Arc::new(Progress::default())).await.unwrap();
        assert_eq!((second.files, second.skipped), (2, 2));

        // The existing-file fast path must reject malformed empty metadata
        // even when the installed bytes are exactly empty.
        let invalid_chunk = Chunk { sha: EMPTY_SHA1.to_vec(), size: 0, offset: 0, compressed: 0 };
        for invalid in [
            FileEntry { sha: vec![0x11; 20], ..steam.clone() },
            FileEntry { sha: vec![0; 19], ..steam.clone() },
            FileEntry { chunks: vec![invalid_chunk], ..steam.clone() },
        ] {
            let res = install(cdn.clone(), &dir, vec![make_job(vec![invalid], None)],
                Arc::new(Progress::default())).await;
            assert!(matches!(res, Err(Error::Format(_))));
            assert_eq!(fs::read(dir.join("steam")).unwrap(), b"");
            assert!(!dir.join("steam.sirpart").exists());
        }
        let path = dir.join("steam");
        let mut buf = [0; 8];
        assert_eq!(sha1_file_with_buf(&path, 0, &mut buf), Some(EMPTY_SHA1));
        fs::write(&path, b"x").unwrap();
        assert!(sha1_file_with_buf(&path, 0, &mut buf).is_none());
        assert!(sha1_file_with_buf(&path, 2, &mut buf).is_none());
        assert!(sha1_file_with_buf(&path, 1, &mut []).is_none());
        let one_sha: [u8; 20] = Sha1::digest(b"x").into();
        assert_eq!(sha1_file_with_buf(&path, 1, &mut buf), Some(one_sha));
        fs::remove_file(path).unwrap();
        fs::remove_file(dir.join("legacy")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[tokio::test]
    async fn odin_preflight_fails_before_creating_directories() {
        let dir = std::env::temp_dir().join(format!("aurora-storage-preflight-{}", std::process::id()));
        assert!(!dir.exists());
        let mut folder = empty_file("sub");
        folder.directory = true;
        let mut file = empty_file("sub/demo");
        file.size = 17;
        let manifest = Manifest { depot: 1, gid: 1, files: vec![folder, file], ..Default::default() };
        let job = DepotJob { depot: 1, manifest, key: vec![0; 32], old: None };
        let res = install_checked(Arc::new(Cdn::new(vec![])), &dir, vec![job], Arc::new(Progress::default()), |parts| {
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].1, 17);
            assert!(parts[0].0.ends_with("sub/demo.sirpart"));
            Err(Error::Io(std::io::Error::other("storage rejected")))
        }).await;
        assert!(matches!(res, Err(Error::Io(e)) if e.to_string() == "storage rejected"));
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn rejects_traversal_reserved_and_sirpart_manifest_names() {
        let root = std::env::temp_dir().join(format!("sir-aur02-trav-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();
        let cdn = Arc::new(Cdn::new(vec![]));

        for bad in [
            "../escaped.txt",
            "sub/../../escaped.txt",
            r"..\escaped.txt",
            "./dot.txt",
            "sub/./dot.txt",
            "/abs_escaped.txt",
            r"\abs_escaped.txt",
            r"C:\evil.dll",
            "C:evil.dll",
            "bad\0name.txt",
            "CON",
            "sub/NUL.txt",
            "com1.bin",
            "game.exe.sirpart",
            "GAME.EXE.SIRPART",
        ] {
            let m = Manifest { depot: 1, gid: 1, files: vec![empty_file(bad)], ..Default::default() };
            let job = DepotJob { depot: 1, manifest: m, key: vec![0; 32], old: None };
            let res = install(cdn.clone(), &dir, vec![job], Arc::new(Progress::default())).await;
            assert!(res.is_err(), "expected {bad:?} to be rejected");
        }
        assert!(!root.join("escaped.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_escape_and_old_manifest_traversal() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("sir-aur02-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let dir = root.join("game");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("victim.txt"), b"keep").unwrap();
        fs::write(outside.join("sym_victim.txt"), b"keep").unwrap();
        symlink(&outside, dir.join("sub")).unwrap();

        let cdn = Arc::new(Cdn::new(vec![]));
        let m = Manifest { depot: 1, gid: 2, files: vec![empty_file("sub/pwned.txt")], ..Default::default() };
        let job = DepotJob { depot: 1, manifest: m, key: vec![0; 32], old: None };
        assert!(install(cdn.clone(), &dir, vec![job], Arc::new(Progress::default())).await.is_err());
        assert!(!outside.join("pwned.txt").exists());

        // Old manifest removal must not delete ../victim.txt or traverse symlink dir/sub.
        let new_m = Manifest { depot: 1, gid: 3, files: vec![empty_file("ok.txt")], ..Default::default() };
        let old_m = Manifest {
            depot: 1,
            gid: 1,
            files: vec![empty_file("../victim.txt"), empty_file("sub/sym_victim.txt")],
            ..Default::default()
        };
        let job2 = DepotJob { depot: 1, manifest: new_m, key: vec![0; 32], old: Some(old_m) };
        install(cdn.clone(), &dir, vec![job2], Arc::new(Progress::default())).await.unwrap();
        assert!(root.join("victim.txt").exists());
        assert!(outside.join("sym_victim.txt").exists());

        // Symlinked .sirpart or top-level install dir must also be refused.
        symlink(outside.join("sym_victim.txt"), dir.join("evil.txt.sirpart")).unwrap();
        let m3 = Manifest { depot: 1, gid: 4, files: vec![empty_file("evil.txt")], ..Default::default() };
        assert!(install(cdn.clone(), &dir, vec![DepotJob { depot: 1, manifest: m3, key: vec![0; 32], old: None }], Arc::new(Progress::default())).await.is_err());
        assert_eq!(fs::read(outside.join("sym_victim.txt")).unwrap(), b"keep");

        let sym_game = root.join("sym_game");
        symlink(&outside, &sym_game).unwrap();
        let m4 = Manifest { depot: 1, gid: 5, files: vec![empty_file("ok.txt")], ..Default::default() };
        assert!(install(cdn, &sym_game, vec![DepotJob { depot: 1, manifest: m4, key: vec![0; 32], old: None }], Arc::new(Progress::default())).await.is_err());
        assert!(!outside.join("ok.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn does_not_skip_existing_file_when_manifest_sha_is_empty() {
        let root = std::env::temp_dir().join(format!("sir-aur02-sha-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("tampered.bin"), b"abcd").unwrap();

        let f = FileEntry {
            name: "tampered.bin".into(),
            size: 4,
            sha: vec![],
            chunks: vec![Chunk { sha: vec![], offset: 0, size: 4, compressed: 4 }],
            directory: false,
            executable: false,
            link: None,
        };
        let m = Manifest { depot: 1, gid: 2, files: vec![f], ..Default::default() };
        let job = DepotJob { depot: 1, manifest: m, key: vec![0; 32], old: None };
        let res = install(Arc::new(Cdn::new(vec![])), &dir, vec![job], Arc::new(Progress::default())).await;
        assert!(res.is_err(), "empty SHA must not skip verification");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn w53_m48z_late_disk_full_keeps_old_game_and_stage_until_new_attempt() {
        // Model names and sizes only. No host files, large allocation or install.
        let target = Path::new("game-a/content.pak");
        let stage = part_path(target);
        let other = part_path(Path::new("game-b/content.pak"));
        let mut files = HashMap::from([
            (target.to_owned(), (7_u64 << 30, "installed")),
            (stage.clone(), (8_u64 << 30, "verified")),
            (other.clone(), (8_u64 << 30, "other game")),
        ]);
        let before = files.clone();
        let check = |src: &Path, dst: &Path| {
            assert_eq!((src, dst), (stage.as_path(), target));
            Ok(())
        };
        let err = finish_file_with(target, check, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        }).unwrap_err();
        assert!(matches!(err, Error::Io(e) if e.kind() == std::io::ErrorKind::StorageFull));
        assert_eq!(files, before);

        let cancelled = finish_file_with(target, |_, _| Err(Error::Cancelled), |_, _| {
            panic!("a cancelled check must not publish")
        });
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        assert_eq!(files, before);

        // Only a fresh attempt with a successful replacement changes the game.
        finish_file_with(target, check, |src, dst| {
            let verified = files.remove(src).unwrap();
            assert_eq!(files.insert(dst.to_owned(), verified), Some((7_u64 << 30, "installed")));
            Ok(())
        }).unwrap();
        assert_eq!(files.get(target), Some(&(8_u64 << 30, "verified")));
        assert!(!files.contains_key(&stage));
        assert_eq!(files.get(&other), before.get(&other));
    }

    #[test]
    fn finish_file_replaces_existing_file_and_propagates_io_errors_intact() {
        let root = std::env::temp_dir().join(format!("sir-atomic-part-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let target = root.join("data.pak");
        let part = part_path(&target);
        fs::write(&target, b"old-verified-version").unwrap();
        fs::write(&part, b"new-verified-version").unwrap();

        finish_file(&target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-verified-version");
        assert!(!part.exists());

        // Missing .sirpart must leave existing target intact and propagate Error::Io.
        let err = finish_file(&target).unwrap_err();
        assert!(matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::NotFound));
        assert_eq!(fs::read(&target).unwrap(), b"new-verified-version");

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn resume_skips_already_verified_files_without_redownloading() {
        let root = std::env::temp_dir().join(format!("sir-resume-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let done_bytes = b"already-verified-content";
        fs::write(dir.join("done.bin"), done_bytes).unwrap();

        let done_entry = FileEntry {
            name: "done.bin".into(),
            size: done_bytes.len() as u64,
            sha: Sha1::digest(done_bytes).to_vec(),
            chunks: vec![Chunk {
                sha: Sha1::digest(done_bytes).to_vec(),
                offset: 0,
                size: done_bytes.len() as u32,
                compressed: done_bytes.len() as u32,
            }],
            directory: false,
            executable: false,
            link: None,
        };
        let empty_entry = empty_file("empty.txt");
        let manifest = Manifest {
            depot: 1,
            gid: 2,
            files: vec![done_entry, empty_entry],
            ..Default::default()
        };
        let job = DepotJob { depot: 1, manifest, key: vec![0; 32], old: None };
        let progress = Arc::new(Progress::default());
        // No CDN servers needed because done.bin is verified on disk and empty.txt has 0 chunks.
        let report = install(Arc::new(Cdn::new(vec![])), &dir, vec![job], progress.clone()).await.unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(report.skipped, 1);
        assert_eq!(report.downloaded_bytes, 0);
        assert_eq!(fs::read(dir.join("done.bin")).unwrap(), done_bytes);
        assert!(dir.join("empty.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_hash_for_jobs_is_deterministic_and_gid_sensitive() {
        let mk = |depot: u32, gid: u64| DepotJob {
            depot,
            manifest: Manifest { depot, gid, ..Default::default() },
            key: vec![0; 32],
            old: None,
        };
        let a = manifest_hash_for_jobs(&[mk(10, 100), mk(20, 200)]);
        let b = manifest_hash_for_jobs(&[mk(20, 200), mk(10, 100)]);
        let c = manifest_hash_for_jobs(&[mk(10, 101), mk(20, 200)]);
        assert_eq!(a.len(), 16);
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn wave5_partial_resume_credits_only_complete_intact_chunks() {
        use std::io::Write as _;
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("wave5-resume-{}-{nonce}.part", std::process::id()));
        let blocks = [b"AAAA", b"BBBB", b"CCCC"];
        let chunks = blocks.iter().enumerate().map(|(i, b)| Chunk {
            sha: Sha1::digest(&b[..]).to_vec(), offset: (i * 4) as u64, size: 4, compressed: 4,
        }).collect();
        let entry = FileEntry { chunks, size: 12, ..empty_file("resume.bin") };
        let mut f = OpenOptions::new().create_new(true).read(true).write(true).open(&path).unwrap();
        f.write_all(b"AAAA----CC").unwrap(); // corrupt middle; torn tail
        assert_eq!(verify_existing_part_chunks(&mut f, &entry, &Progress::default()).unwrap(), [true, false, false]);
        drop(f);
        fs::remove_file(path).unwrap();
        assert_eq!(integrity_retry_delay(0, 0), None);
        assert!(integrity_retry_delay(1, 7) < integrity_retry_delay(2, 7));
        assert_eq!(integrity_retry_delay(3, 0), None);
    }

    #[test]
    fn repair_only_fetches_missing_or_changed_ranges_without_an_old_manifest() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("aurora-repair-ranges-{}-{nonce}", std::process::id()));
        let mut file = OpenOptions::new().create_new(true).write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"ABCDxxxxYZ").unwrap();
        drop(file);
        let size = Some(10);
        let need = [b"ABCD", b"EFGH", b"YZ99"].iter().enumerate().filter_map(|(i, data)| {
            let off = i as u64 * 4;
            let candidate = intact_range(size, off, 4).then(|| read_range(&path, off, 4)).flatten();
            (!candidate.is_some_and(|v| chunk::verify(&v, &Sha1::digest(&data[..])))).then_some(i)
        }).collect::<Vec<_>>();
        assert_eq!(need, [1, 2]);
        assert!(!intact_range(None, 0, 4));
        assert!(!intact_range(Some(u64::MAX), u64::MAX, 1));
        assert_eq!(fs::read(&path).unwrap(), b"ABCDxxxxYZ");
        fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn resume_reuses_sha1_verified_chunks_from_existing_sirpart() {
        let root = std::env::temp_dir().join(format!("sir-chunk-reuse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let payload = b"chunk-zero-data!chunk-one-data!!";
        // Pre-populate the `.sirpart` file on disk with both verified chunks.
        fs::write(dir.join("resumed.bin.sirpart"), payload).unwrap();

        let chunks: Vec<Chunk> = payload
            .chunks(16)
            .enumerate()
            .map(|(i, data)| Chunk {
                sha: Sha1::digest(data).to_vec(),
                offset: (i * 16) as u64,
                size: data.len() as u32,
                compressed: data.len() as u32,
            })
            .collect();
        let entry = FileEntry {
            name: "resumed.bin".into(),
            size: payload.len() as u64,
            sha: Sha1::digest(payload).to_vec(),
            chunks,
            directory: false,
            executable: false,
            link: None,
        };
        let manifest = Manifest {
            depot: 1,
            gid: 7,
            files: vec![entry],
            ..Default::default()
        };
        let job = DepotJob { depot: 1, manifest, key: vec![0; 32], old: None };
        let progress = Arc::new(Progress::default());
        // With 0 CDN servers, install succeeds ONLY if both `.sirpart` chunks are SHA-1 verified & skipped.
        let report = install(Arc::new(Cdn::new(vec![])), &dir, vec![job], progress.clone()).await.unwrap();
        assert_eq!(report.reused_bytes, payload.len() as u64);
        assert_eq!(report.downloaded_bytes, 0);
        assert_eq!(progress.download_total.load(Ordering::Relaxed), 0);
        assert_eq!(progress.downloaded.load(Ordering::Relaxed), 0);
        assert_eq!(progress.written.load(Ordering::Relaxed), 0);
        assert_eq!(progress.bytes_reused.load(Ordering::Relaxed), payload.len() as u64);
        assert_eq!(fs::read(dir.join("resumed.bin")).unwrap(), payload);
        assert!(!dir.join("resumed.bin.sirpart").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn corrupt_resume_keeps_good_chunk_and_requires_replacement_without_a_server() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("sir-mixed-{}-{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let part = dir.join("mixed.bin.sirpart");
        fs::write(&part, b"good----").unwrap();
        let chunks = [b"good", b"next"].iter().enumerate().map(|(i, data)| Chunk {
            sha: Sha1::digest(&data[..]).to_vec(), offset: (i * 4) as u64,
            size: 4, compressed: 3,
        }).collect();
        let entry = FileEntry { chunks, size: 8, sha: Sha1::digest(b"goodnext").to_vec(), ..empty_file("mixed.bin") };
        let job = DepotJob { depot: 1, key: vec![0; 32], old: None,
            manifest: Manifest { depot: 1, gid: 7, files: vec![entry], ..Default::default() } };
        let p = Arc::new(Progress::default());
        let result = install(Arc::new(Cdn::new(vec![])), &dir, vec![job], p.clone()).await;
        assert!(matches!(result, Err(Error::NoServers)));
        assert_eq!((p.bytes_reused.load(Ordering::Relaxed), p.disk_done.load(Ordering::Relaxed)), (4, 4));
        assert_eq!(p.download_total.load(Ordering::Relaxed), 3);
        assert_eq!((p.downloaded.load(Ordering::Relaxed), p.written.load(Ordering::Relaxed)), (0, 0));
        assert_eq!(fs::read(&part).unwrap(), b"good----");
        assert!(!dir.join("mixed.bin").exists());
        fs::remove_file(part).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn retry_wire_and_actual_writes_are_not_resume_credit() {
        let p = Progress::default();
        p.download_total.store(6, Ordering::Relaxed);
        p.credit_verified_stage(4, 3);
        p.credit_response(2, 3, false);
        assert_eq!(p.download_total.load(Ordering::Relaxed) - p.downloaded.load(Ordering::Relaxed), 3);
        p.credit_response(4, 3, true);
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("sir-write-{}-{nonce}.sirpart", std::process::id()));
        let file = OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        write_file_at(&file, 0, b"next", &p).unwrap();
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"next");
        fs::remove_file(path).unwrap();
        assert_eq!(p.bytes_reused.load(Ordering::Relaxed), 4);
        assert_eq!(p.downloaded.load(Ordering::Relaxed), 6);
        assert_eq!(p.download_total.load(Ordering::Relaxed), 6);
        assert_eq!(p.written.load(Ordering::Relaxed), 4);
    }

    #[tokio::test]
    async fn checking_phase_honors_pause_and_cancel_without_failing() {
        let root = std::env::temp_dir().join(format!("sir-pause-check-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let manifest = Manifest {
            depot: 1,
            gid: 9,
            files: vec![empty_file("ok.txt")],
            ..Default::default()
        };
        let job = DepotJob { depot: 1, manifest, key: vec![0; 32], old: None };
        let progress = Arc::new(Progress::default());
        progress.paused.store(true, Ordering::Release);

        let dir_clone = dir.clone();
        let prog_clone = progress.clone();
        let handle = tokio::spawn(async move {
            install(Arc::new(Cdn::new(vec![])), &dir_clone, vec![job], prog_clone).await
        });
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!dir.join("ok.txt").exists(), "must stay paused in Checking before writing");

        progress.paused.store(false, Ordering::Release);
        let report = handle.await.unwrap().unwrap();
        assert_eq!(report.files, 1);
        assert!(dir.join("ok.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    // No HTTP clients, sockets, device probes or disk fixture. Only the lazy
    // fallback future and source of the already-admitted synthetic job vary.
    #[tokio::test]
    async fn managed_peer_selection_is_bound_verified_and_accounted() {
        struct Memory {
            bytes: Option<Vec<u8>>,
            calls: Arc<AtomicUsize>,
            revoke: Option<Arc<AtomicBool>>,
        }
        impl crate::PeerChunkSource for Memory {
            fn read<'a>(&'a self, request: crate::PeerChunkRequest, dst: &'a mut [u8]) -> crate::PeerRead<'a> {
                Box::pin(async move {
                    assert_eq!((request.depot, request.manifest_gid), (7, 41));
                    assert_eq!(request.wire_size as usize, dst.len());
                    self.calls.fetch_add(1, Ordering::Relaxed);
                    if let Some(live) = &self.revoke { live.store(false, Ordering::Release); }
                    match &self.bytes {
                        Some(body) => {
                            dst[..body.len()].copy_from_slice(body);
                            crate::PeerReadResult::Complete(body.len())
                        }
                        None => crate::PeerReadResult::Unavailable,
                    }
                })
            }
        }
        let payload = b"synthetic verified block";
        let key = [0x19; 32];
        let raw = encrypt_vzstd_chunk(payload, &key, [0x23; 16]);
        let swapped = encrypt_vzstd_chunk(b"synthetic replaced block", &key, [0x23; 16]);
        assert_eq!(swapped.len(), raw.len());
        let ck = Chunk { sha: Sha1::digest(payload).to_vec(), size: payload.len() as u32,
            compressed: raw.len() as u32, offset: 0 };
        let jobs = vec![DepotJob { depot: 7, key: key.to_vec(), old: None,
            manifest: Manifest { depot: 7, gid: 41, files: vec![FileEntry {
                name: "synth.bin".into(), size: ck.size.into(), sha: ck.sha.clone(), chunks: vec![ck.clone()],
                link: None, executable: false, directory: false,
            }], ..Default::default() },
        }];
        let w = Work { file: 0, chunk_index: 0, depot: 7, manifest_gid: 41,
            key: Arc::new(crypto::DepotKey::new(&key).unwrap()), chunk: ck.clone(), reuse_from: None, alternate: None };
        let clock = Mutex::new(RateClock::default());
        for (body, good, received, bad) in [
            (Some(raw.clone()), true, raw.len(), false),
            (Some(swapped), false, raw.len(), true),
            (Some(raw[..4].to_vec()), false, 4, true),
            (None, false, 0, false),
        ] {
            let progress = Arc::new(Progress::default());
            let calls = Arc::new(AtomicUsize::new(0));
            let source = Memory { bytes: body, calls: calls.clone(), revoke: None };
            progress.bind_peer_source(&jobs, Box::new(source), || true).unwrap();
            let _watch = progress.seal_peer(&jobs).unwrap();
            progress.download_total.store(raw.len() as u64, Ordering::Relaxed);
            let cdn_calls = AtomicUsize::new(0);
            let result = select_download(&w, &progress, &clock, async {
                cdn_calls.fetch_add(1, Ordering::Relaxed);
                // In-memory authorized-origin fixture; same verification and
                // accounting as the real CDN response, no socket or URI.
                accept_cdn_body(&w, &progress, &clock, Instant::now(), raw.clone()).await?
            }).await;
            assert_eq!(result.unwrap().as_slice(), &payload[..]);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert_eq!(cdn_calls.load(Ordering::Relaxed), usize::from(!good));
            assert_eq!(progress.verified_peer_bytes.load(Ordering::Relaxed), if good { received as u64 } else { 0 });
            let billed = (raw.len() + if good { 0 } else { received }) as u64;
            assert_eq!(progress.downloaded.load(Ordering::Relaxed), billed);
            assert_eq!(progress.download_total.load(Ordering::Relaxed), billed);
            assert_eq!(progress.peer_bad_bodies.load(Ordering::Relaxed), u64::from(bad));
            assert_eq!(progress.verified_cdn_bytes.load(Ordering::Relaxed), if good { 0 } else { raw.len() as u64 });
            assert_eq!(progress.bytes_reused.load(Ordering::Relaxed), 0);
            assert!(progress.seal_peer(&jobs).is_err());
        }
        let denied = Arc::new(Progress::default());
        let inert = || Box::new(Memory { bytes: None, calls: Arc::new(AtomicUsize::new(0)), revoke: None });
        assert!(matches!(denied.bind_peer_source(&jobs, inert(), || false), Err(Error::Cancelled)));
        assert!(denied.check_job().is_err());
        let changed = Arc::new(Progress::default());
        changed.bind_peer_source(&jobs, inert(), || true).unwrap();
        let mut wrong = jobs[0].manifest.clone();
        wrong.files[0].chunks[0].sha[0] ^= 1;
        assert!(changed.seal_peer(&[DepotJob { depot: 7, key: key.to_vec(), old: None, manifest: wrong }]).is_err());
        // The peer cannot expand the admitted manifest or make a late receipt
        // usable when the session is revoked or the work is cancelled.
        for revoke in [true, false] {
            let p = Arc::new(Progress::default());
            let live = Arc::new(AtomicBool::new(true));
            let calls = Arc::new(AtomicUsize::new(0));
            p.bind_peer_source(&jobs, Box::new(Memory { bytes: Some(raw.clone()), calls: calls.clone(),
                revoke: revoke.then(|| live.clone()) }), move || live.load(Ordering::Acquire)).unwrap();
            let _watch = p.seal_peer(&jobs).unwrap();
            let mut foreign = crate::PeerChunkRequest::for_chunk(7, 41, &ck).unwrap();
            foreign.sha[0] ^= 1;
            assert!(p.peer_packet(foreign).await.unwrap().is_none());
            foreign.manifest_gid += 1;
            assert!(p.peer_packet(foreign).await.unwrap().is_none());
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            if !revoke { p.cancel.store(true, Ordering::Release); }
            let got = select_download(&w, &p, &clock, async { panic!("must not start CDN") }).await;
            assert!(matches!(got, Err(Error::Cancelled)));
            assert!(p.cancel.load(Ordering::Acquire));
            assert_eq!(p.verified_peer_bytes.load(Ordering::Relaxed), 0);
        }
    }

    fn encrypt_vzstd_chunk(payload: &[u8], key: &[u8; 32], iv: [u8; 16]) -> Vec<u8> {
        let crc = chunk::crc32(payload);
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x00];
        let hdr = ((payload.len() as u32) << 3) | 1;
        frame.extend_from_slice(&hdr.to_le_bytes()[..3]);
        frame.extend_from_slice(payload);
        let mut vz = Vec::new();
        vz.extend_from_slice(b"VSZa");
        vz.extend_from_slice(&crc.to_le_bytes());
        vz.extend_from_slice(&frame);
        vz.extend_from_slice(&crc.to_le_bytes());
        vz.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        vz.extend_from_slice(&0u32.to_le_bytes());
        vz.extend_from_slice(b"zsv");
        crypto::symmetric_encrypt_for_tests(&vz, key, iv)
    }

    async fn spawn_chunk_server<F>(handler: F) -> String
    where
        F: Fn(String) -> Vec<u8> + Send + Sync + 'static,
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let target = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    let raw = handler(target);
                    let _ = sock.write_all(&raw).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        addr.to_string()
    }

    fn http_200(body: &[u8]) -> Vec<u8> {
        let mut raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    #[tokio::test]
    async fn l08_11_disconnect_mid_chunk_preserves_verified_chunk_and_resumes_cleanly() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-l0811-resume-{}-{nonce}", std::process::id()));
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let key = [0x22u8; 32];
        let c0 = b"chunk-0-verified-payload-alpha!!";
        let c1 = b"chunk-1-resumed-payload-bravo!!!";
        let mut full = Vec::new();
        full.extend_from_slice(c0);
        full.extend_from_slice(c1);

        let sha0 = Sha1::digest(c0).to_vec();
        let sha1 = Sha1::digest(c1).to_vec();
        let hex0 = chunk::hex(&sha0);
        let hex1 = chunk::hex(&sha1);
        let enc0 = encrypt_vzstd_chunk(c0, &key, [1u8; 16]);
        let enc1 = encrypt_vzstd_chunk(c1, &key, [2u8; 16]);

        let make_job = || DepotJob {
            depot: 10,
            key: key.to_vec(),
            old: None,
            manifest: Manifest {
                depot: 10,
                gid: 100,
                files: vec![FileEntry {
                    name: "level.pak".into(),
                    size: full.len() as u64,
                    sha: Sha1::digest(&full).to_vec(),
                    chunks: vec![
                        Chunk { sha: sha0.clone(), offset: 0, size: c0.len() as u32, compressed: enc0.len() as u32 },
                        Chunk { sha: sha1.clone(), offset: c0.len() as u64, size: c1.len() as u32, compressed: enc1.len() as u32 },
                    ],
                    directory: false,
                    executable: false,
                    link: None,
                }],
                ..Default::default()
            },
        };

        // Attempt 1: chunk 0 completes, chunk 1 disconnects mid-body (truncated HTTP response).
        let enc0_s = enc0.clone();
        let enc1_s = enc1.clone();
        let hex0_s = hex0.clone();
        let hex1_s = hex1.clone();
        let flaky = spawn_chunk_server(move |target| {
            if target.ends_with(&hex0_s) {
                http_200(&enc0_s)
            } else if target.ends_with(&hex1_s) {
                let mut truncated = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    enc1_s.len()
                )
                .into_bytes();
                truncated.extend_from_slice(&enc1_s[..16]);
                truncated
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        })
        .await;

        let p1 = Arc::new(Progress::default());
        p1.concurrency.store(1, Ordering::Relaxed);
        let cdn1 = Arc::new(Cdn::new_http_for_test(vec![crate::cdn::Server::simple(flaky, true, 0.0)]));
        assert!(install(cdn1, &dir, vec![make_job()], p1).await.is_err());
        assert!(!dir.join("level.pak").exists(), "incomplete download must never publish target");
        assert!(dir.join("level.pak.sirpart").exists(), "verified chunk 0 must remain staged");

        // Attempt 2 (resume): server serves ONLY chunk 1 and counts any redundant chunk 0 request.
        let c0_re_requests = Arc::new(AtomicUsize::new(0));
        let c0_hits = c0_re_requests.clone();
        let enc1_s2 = enc1.clone();
        let hex0_s2 = hex0.clone();
        let hex1_s2 = hex1.clone();
        let healthy = spawn_chunk_server(move |target| {
            if target.ends_with(&hex0_s2) {
                c0_hits.fetch_add(1, Ordering::SeqCst);
                b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else if target.ends_with(&hex1_s2) {
                http_200(&enc1_s2)
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        })
        .await;

        let p2 = Arc::new(Progress::default());
        p2.concurrency.store(1, Ordering::Relaxed);
        let cdn2 = Arc::new(Cdn::new_http_for_test(vec![crate::cdn::Server::simple(healthy, true, 0.0)]));
        let report = install(cdn2, &dir, vec![make_job()], p2.clone()).await.unwrap();
        assert_eq!(c0_re_requests.load(Ordering::SeqCst), 0, "verified chunk 0 must be reused from .sirpart");
        assert_eq!(report.reused_bytes, c0.len() as u64);
        assert_eq!(report.downloaded_bytes, enc1.len() as u64);
        assert_eq!(fs::read(dir.join("level.pak")).unwrap(), full);
        assert!(!dir.join("level.pak.sirpart").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn corrupt_chunk_origin_fails_over_to_healthy_origin_and_publishes_verified_file() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-corrupt-origin-{}-{nonce}", std::process::id()));
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let key = [0x77u8; 32];
        let payload = b"integrity-checked-depot-payload!";
        let sha = Sha1::digest(payload).to_vec();
        let valid_enc = encrypt_vzstd_chunk(payload, &key, [5u8; 16]);

        // Corrupt server returns an encrypted VZstd chunk with a flipped CRC byte.
        let mut corrupt_plain = crypto::symmetric_decrypt(&valid_enc, &key).unwrap();
        corrupt_plain[4] ^= 0x01; // flip VZstd header CRC
        let corrupt_enc = crypto::symmetric_encrypt_for_tests(&corrupt_plain, &key, [6u8; 16]);

        let bad_host = spawn_chunk_server(move |_| http_200(&corrupt_enc)).await;
        let good_enc = valid_enc.clone();
        let good_host = spawn_chunk_server(move |_| http_200(&good_enc)).await;

        let job = DepotJob {
            depot: 20,
            key: key.to_vec(),
            old: None,
            manifest: Manifest {
                depot: 20,
                gid: 200,
                files: vec![FileEntry {
                    name: "verified.bin".into(),
                    size: payload.len() as u64,
                    sha: sha.clone(),
                    chunks: vec![Chunk { sha, offset: 0, size: payload.len() as u32, compressed: valid_enc.len() as u32 }],
                    directory: false,
                    executable: false,
                    link: None,
                }],
                ..Default::default()
            },
        };

        let cdn = Arc::new(Cdn::new_http_for_test(vec![
            crate::cdn::Server::simple(bad_host, true, 0.0),
            crate::cdn::Server::simple(good_host, true, 10.0),
        ]));
        let report = install(cdn, &dir, vec![job], Arc::new(Progress::default())).await.unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(fs::read(dir.join("verified.bin")).unwrap(), payload);
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rejects_malformed_layout_whole_file_sha_mismatch_duplicate_entry_and_oversized_stale_part() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-layout-bounds-{}-{nonce}", std::process::id()));
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();
        let cdn = Arc::new(Cdn::new(vec![]));

        // 1. Non-empty file with zero chunks must never publish all-zero bytes.
        let zero_chunks = FileEntry {
            name: "missing_chunks.bin".into(),
            size: 16,
            sha: Sha1::digest([0u8; 16]).to_vec(),
            chunks: vec![],
            directory: false,
            executable: false,
            link: None,
        };
        let job = DepotJob { depot: 1, key: vec![0; 32], old: None, manifest: Manifest { depot: 1, gid: 1, files: vec![zero_chunks], ..Default::default() } };
        assert!(matches!(install(cdn.clone(), &dir, vec![job], Arc::new(Progress::default())).await, Err(Error::Format(_))));
        assert!(!dir.join("missing_chunks.bin").exists());

        // 2. Valid chunk SHA-1s whose combined bytes fail whole-file SHA-1 must not publish.
        let payload = b"AAAABBBB";
        fs::write(dir.join("bad_whole.bin.sirpart"), payload).unwrap();
        let mut wrong_whole = Sha1::digest(payload).to_vec();
        wrong_whole[0] ^= 0xff;
        let bad_whole_entry = FileEntry {
            name: "bad_whole.bin".into(),
            size: 8,
            sha: wrong_whole,
            chunks: payload.chunks(4).enumerate().map(|(i, b)| Chunk {
                sha: Sha1::digest(b).to_vec(),
                offset: (i * 4) as u64,
                size: 4,
                compressed: 4,
            }).collect(),
            directory: false,
            executable: false,
            link: None,
        };
        let job2 = DepotJob { depot: 1, key: vec![0; 32], old: None, manifest: Manifest { depot: 1, gid: 2, files: vec![bad_whole_entry], ..Default::default() } };
        assert!(matches!(install(cdn.clone(), &dir, vec![job2], Arc::new(Progress::default())).await, Err(Error::Format(_))));
        assert!(!dir.join("bad_whole.bin").exists());

        // 3. Duplicate filename within the same depot manifest must be rejected.
        let dup_job = DepotJob {
            depot: 1,
            key: vec![0; 32],
            old: None,
            manifest: Manifest { depot: 1, gid: 3, files: vec![empty_file("dup.bin"), empty_file("DUP.BIN")], ..Default::default() },
        };
        assert!(matches!(install(cdn.clone(), &dir, vec![dup_job], Arc::new(Progress::default())).await, Err(Error::Format(ref s)) if s.contains("duplicate")));

        // 4. Oversized stale .sirpart must credit 0 chunks in verify_existing_part_chunks.
        let part_path = dir.join("oversized.sirpart");
        fs::write(&part_path, b"AAAABBBBEXTRA").unwrap();
        let entry8 = FileEntry {
            name: "oversized".into(),
            size: 8,
            sha: Sha1::digest(b"AAAABBBB").to_vec(),
            chunks: [b"AAAA", b"BBBB"].iter().enumerate().map(|(i, b)| Chunk {
                sha: Sha1::digest(&b[..]).to_vec(),
                offset: (i * 4) as u64,
                size: 4,
                compressed: 4,
            }).collect(),
            directory: false,
            executable: false,
            link: None,
        };
        let mut f = OpenOptions::new().read(true).open(&part_path).unwrap();
        assert_eq!(verify_existing_part_chunks(&mut f, &entry8, &Progress::default()).unwrap(), [false, false]);

        // 5. Progress saturating subtraction never underflows download_total.
        let p = Progress::default();
        p.download_total.store(2, Ordering::Relaxed);
        p.credit_verified_stage(4, 100);
        assert_eq!(p.download_total.load(Ordering::Relaxed), 0);
        p.credit_response(1, 50, true);
        assert_eq!(p.download_total.load(Ordering::Relaxed), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn s4_3_workshop_multi_file_interrupted_update_never_publishes_half_updated_state_and_resumes_via_proxy() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-s43-ws-update-{}-{nonce}", std::process::id()));
        let dir = root.join("workshop/content/4200/9001");
        fs::create_dir_all(&dir).unwrap();

        let key = [0x41u8; 32];
        // Live V1 Workshop item on disk + unchanged file with a stale leftover `.sirpart`.
        let v1_desc = b"version=1;manifest=old";
        let v1_assets = b"V1_ASSETS_CONTENT_OLD_PAYLOAD_00";
        let unchanged = b"SHARED_UNMODIFIED_MOD_DATA_V1_V2";
        fs::write(dir.join("descriptor.mod"), v1_desc).unwrap();
        fs::write(dir.join("assets.pak"), v1_assets).unwrap();
        fs::write(dir.join("unchanged.dat"), unchanged).unwrap();
        fs::write(dir.join("unchanged.dat.sirpart"), b"stale-leftover").unwrap();

        // V2 updates descriptor.mod (1 chunk) and assets.pak (2 chunks); unchanged.dat stays identical.
        let v2_desc = b"version=2;manifest=new";
        let v2_a0 = b"V2_ASSETS_CHUNK_0_VERIFIED_DATA!";
        let v2_a1 = b"V2_ASSETS_CHUNK_1_RESUMED_DATA!!";
        let mut v2_assets = Vec::new();
        v2_assets.extend_from_slice(v2_a0);
        v2_assets.extend_from_slice(v2_a1);

        let sha_desc = Sha1::digest(v2_desc).to_vec();
        let sha_a0 = Sha1::digest(v2_a0).to_vec();
        let sha_a1 = Sha1::digest(v2_a1).to_vec();
        let sha_unch = Sha1::digest(unchanged).to_vec();

        let hex_desc = chunk::hex(&sha_desc);
        let hex_a0 = chunk::hex(&sha_a0);
        let hex_a1 = chunk::hex(&sha_a1);

        let enc_desc = encrypt_vzstd_chunk(v2_desc, &key, [10u8; 16]);
        let enc_a0 = encrypt_vzstd_chunk(v2_a0, &key, [11u8; 16]);
        let enc_a1 = encrypt_vzstd_chunk(v2_a1, &key, [12u8; 16]);

        let make_v2_job = || DepotJob {
            depot: 4200,
            key: key.to_vec(),
            old: None,
            manifest: Manifest {
                depot: 4200,
                gid: 2002,
                files: vec![
                    FileEntry {
                        name: "descriptor.mod".into(),
                        size: v2_desc.len() as u64,
                        sha: sha_desc.clone(),
                        chunks: vec![Chunk {
                            sha: sha_desc.clone(),
                            offset: 0,
                            size: v2_desc.len() as u32,
                            compressed: enc_desc.len() as u32,
                        }],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                    FileEntry {
                        name: "assets.pak".into(),
                        size: v2_assets.len() as u64,
                        sha: Sha1::digest(&v2_assets).to_vec(),
                        chunks: vec![
                            Chunk {
                                sha: sha_a0.clone(),
                                offset: 0,
                                size: v2_a0.len() as u32,
                                compressed: enc_a0.len() as u32,
                            },
                            Chunk {
                                sha: sha_a1.clone(),
                                offset: v2_a0.len() as u64,
                                size: v2_a1.len() as u32,
                                compressed: enc_a1.len() as u32,
                            },
                        ],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                    FileEntry {
                        name: "unchanged.dat".into(),
                        size: unchanged.len() as u64,
                        sha: sha_unch.clone(),
                        chunks: vec![Chunk {
                            sha: sha_unch.clone(),
                            offset: 0,
                            size: unchanged.len() as u32,
                            compressed: unchanged.len() as u32,
                        }],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                ],
                ..Default::default()
            },
        };

        // Pass 1 via mock STEAMINRUST_PROXY: descriptor.mod and assets.pak chunk 0 succeed,
        // while assets.pak chunk 1 fails with HTTP 502 Bad Gateway.
        let (hd1, ha01, ha11) = (hex_desc.clone(), hex_a0.clone(), hex_a1.clone());
        let (ed1, ea01) = (enc_desc.clone(), enc_a0.clone());
        let proxy_flaky = spawn_chunk_server(move |target| {
            if target.ends_with(&hd1) {
                http_200(&ed1)
            } else if target.ends_with(&ha01) {
                http_200(&ea01)
            } else if target.ends_with(&ha11) {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        })
        .await;

        let p1 = Arc::new(Progress::default());
        p1.concurrency.store(1, Ordering::Relaxed);
        let cdn1 = Arc::new(
            Cdn::new_http_for_test(vec![crate::cdn::Server::simple("ws-edge.invalid", true, 0.0)])
                .with_proxy(crate::ProxyConfig::Url(format!("http://{proxy_flaky}"))),
        );
        let err1 = install(cdn1, &dir, vec![make_v2_job()], p1).await.unwrap_err();
        assert_eq!(err1.classify(), crate::ErrorClass::ProxyOrGateway);
        assert!(err1.is_retryable());
        assert_eq!(err1.http_status(), Some(502));

        // CRITICAL: Neither live V1 file may be overwritten until ALL V2 files commit!
        assert_eq!(
            fs::read(dir.join("descriptor.mod")).unwrap(),
            v1_desc,
            "completed file 0 must stay staged in .sirpart until whole Workshop update commits"
        );
        assert_eq!(fs::read(dir.join("assets.pak")).unwrap(), v1_assets);
        assert!(dir.join("descriptor.mod.sirpart").is_file());
        assert!(dir.join("assets.pak.sirpart").is_file());
        assert!(dir.join("unchanged.dat.sirpart").is_file());

        // Pass 2 (resume after proxy recovers): ONLY assets.pak chunk 1 may be fetched.
        let desc_hits = Arc::new(AtomicUsize::new(0));
        let a0_hits = Arc::new(AtomicUsize::new(0));
        let a1_hits = Arc::new(AtomicUsize::new(0));
        let (dh, a0h, a1h) = (desc_hits.clone(), a0_hits.clone(), a1_hits.clone());
        let (hd2, ha02, ha12) = (hex_desc.clone(), hex_a0.clone(), hex_a1.clone());
        let ea12 = enc_a1.clone();
        let proxy_healthy = spawn_chunk_server(move |target| {
            if target.ends_with(&hd2) {
                dh.fetch_add(1, Ordering::SeqCst);
                b"HTTP/1.1 500 Unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else if target.ends_with(&ha02) {
                a0h.fetch_add(1, Ordering::SeqCst);
                b"HTTP/1.1 500 Unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            } else if target.ends_with(&ha12) {
                a1h.fetch_add(1, Ordering::SeqCst);
                http_200(&ea12)
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        })
        .await;

        let p2 = Arc::new(Progress::default());
        p2.concurrency.store(1, Ordering::Relaxed);
        let cdn2 = Arc::new(
            Cdn::new_http_for_test(vec![crate::cdn::Server::simple("ws-edge.invalid", true, 0.0)])
                .with_proxy(crate::ProxyConfig::Url(format!("http://{proxy_healthy}"))),
        );
        let report = install(cdn2, &dir, vec![make_v2_job()], p2).await.unwrap();
        assert_eq!(desc_hits.load(Ordering::SeqCst), 0, "verified descriptor.mod.sirpart must not re-download");
        assert_eq!(a0_hits.load(Ordering::SeqCst), 0, "verified chunk 0 must not re-download");
        assert_eq!(a1_hits.load(Ordering::SeqCst), 1, "only missing chunk 1 must be downloaded");
        assert_eq!(report.skipped, 1);
        assert_eq!(report.reused_bytes, (v2_desc.len() + v2_a0.len()) as u64);
        assert_eq!(report.downloaded_bytes, enc_a1.len() as u64);

        // Post-commit state: all files at V2 and zero `.sirpart` files remaining.
        assert_eq!(fs::read(dir.join("descriptor.mod")).unwrap(), v2_desc);
        assert_eq!(fs::read(dir.join("assets.pak")).unwrap(), v2_assets);
        assert_eq!(fs::read(dir.join("unchanged.dat")).unwrap(), unchanged);
        assert!(!dir.join("descriptor.mod.sirpart").exists());
        assert!(!dir.join("assets.pak.sirpart").exists());
        assert!(!dir.join("unchanged.dat.sirpart").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn s4_3_close_delimited_half_packet_chunk_recovers_on_retry_and_classifies_as_transport_drop_on_exhaustion() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-s43-halfpkt-{}-{nonce}", std::process::id()));
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();

        let key = [0x63u8; 32];
        let payload = b"full-aes-vzstd-verified-chunk-payload!";
        let sha = Sha1::digest(payload).to_vec();
        let enc = encrypt_vzstd_chunk(payload, &key, [7u8; 16]);
        // Close-delimited HTTP/1.1 200 OK (no Content-Length) truncated to a non-16-byte half-packet!
        let mut half_resp = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        half_resp.extend_from_slice(&enc[..23]);

        let make_job = || DepotJob {
            depot: 77,
            key: key.to_vec(),
            old: None,
            manifest: Manifest {
                depot: 77,
                gid: 7701,
                files: vec![FileEntry {
                    name: "chunked.bin".into(),
                    size: payload.len() as u64,
                    sha: sha.clone(),
                    chunks: vec![Chunk {
                        sha: sha.clone(),
                        offset: 0,
                        size: payload.len() as u32,
                        compressed: enc.len() as u32,
                    }],
                    directory: false,
                    executable: false,
                    link: None,
                }],
                ..Default::default()
            },
        };

        // 1) Exhausting retries on close-delimited half-packets must classify as retryable TransportDrop.
        let half_only = half_resp.clone();
        let half_srv = spawn_chunk_server(move |_| half_only.clone()).await;
        let cdn_fail = Arc::new(Cdn::new_http_for_test(vec![crate::cdn::Server::simple(
            half_srv.clone(),
            true,
            0.0,
        )]));
        let err = install(cdn_fail, &dir, vec![make_job()], Arc::new(Progress::default()))
            .await
            .unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::TransportDrop);
        assert!(err.is_retryable());
        assert!(err.is_transport_drop());
        assert!(!dir.join("chunked.bin").exists());

        // 2) With a healthy fallback edge, the half-packet origin is demoted and install succeeds.
        let good_enc = enc.clone();
        let good_srv = spawn_chunk_server(move |_| http_200(&good_enc)).await;
        let cdn_recover = Arc::new(Cdn::new_http_for_test(vec![
            crate::cdn::Server::simple(half_srv, true, 0.0),
            crate::cdn::Server::simple(good_srv, true, 10.0),
        ]));
        let report = install(cdn_recover, &dir, vec![make_job()], Arc::new(Progress::default()))
            .await
            .unwrap();
        assert_eq!(report.files, 1);
        assert_eq!(fs::read(dir.join("chunked.bin")).unwrap(), payload);
        assert!(!dir.join("chunked.bin.sirpart").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn s4_3_workshop_superseded_update_and_finishing_barrier_never_leave_corrupted_live_files() {
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("sir-s43-barrier-{}-{nonce}", std::process::id()));
        let dir = root.join("workshop/content/4200/9002");
        fs::create_dir_all(&dir).unwrap();

        // Part A: Multi-file Finishing barrier rejects corrupt whole-file SHA-1 on file 1
        // BEFORE promoting valid file 0, leaving both live V1 files untouched.
        fs::write(dir.join("descriptor.mod"), b"V1_DESC").unwrap();
        fs::write(dir.join("broken.pak"), b"V1_PAK!").unwrap();
        fs::write(dir.join("descriptor.mod.sirpart"), b"V2_DESC").unwrap();
        fs::write(dir.join("broken.pak.sirpart"), b"AAAABBBB").unwrap();

        let mut wrong_whole = Sha1::digest(b"AAAABBBB").to_vec();
        wrong_whole[0] ^= 0xff;
        let bad_barrier_job = DepotJob {
            depot: 4200,
            key: vec![0u8; 32],
            old: None,
            manifest: Manifest {
                depot: 4200,
                gid: 3001,
                files: vec![
                    FileEntry {
                        name: "descriptor.mod".into(),
                        size: 7,
                        sha: Sha1::digest(b"V2_DESC").to_vec(),
                        chunks: vec![Chunk {
                            sha: Sha1::digest(b"V2_DESC").to_vec(),
                            offset: 0,
                            size: 7,
                            compressed: 7,
                        }],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                    FileEntry {
                        name: "broken.pak".into(),
                        size: 8,
                        sha: wrong_whole,
                        chunks: [b"AAAA", b"BBBB"]
                            .iter()
                            .enumerate()
                            .map(|(i, b)| Chunk {
                                sha: Sha1::digest(&b[..]).to_vec(),
                                offset: (i * 4) as u64,
                                size: 4,
                                compressed: 4,
                            })
                            .collect(),
                        directory: false,
                        executable: false,
                        link: None,
                    },
                ],
                ..Default::default()
            },
        };
        let err = install(Arc::new(Cdn::new(vec![])), &dir, vec![bad_barrier_job], Arc::new(Progress::default()))
            .await
            .unwrap_err();
        assert_eq!(err.classify(), crate::ErrorClass::Integrity);
        assert_eq!(fs::read(dir.join("descriptor.mod")).unwrap(), b"V1_DESC", "file 0 must not publish if file 1 fails barrier");
        assert_eq!(fs::read(dir.join("broken.pak")).unwrap(), b"V1_PAK!");

        // Part B: Superseded Workshop update V3 (smaller payload) replaces oversized stale V2 `.sirpart`
        // cleanly and commits atomically without leaving leftover staging artifacts.
        let key = [0x88u8; 32];
        let v3_desc = b"V3!";
        let v3_pak = b"V3_SMALL";
        fs::write(dir.join("descriptor.mod.sirpart"), b"OVERSIZED_STALE_V2_DESCRIPTOR_STAGE").unwrap();
        fs::write(dir.join("broken.pak.sirpart"), b"OVERSIZED_STALE_V2_PAK_STAGE_EXTRA_BYTES").unwrap();

        let sha_d3 = Sha1::digest(v3_desc).to_vec();
        let sha_p3 = Sha1::digest(v3_pak).to_vec();
        let enc_d3 = encrypt_vzstd_chunk(v3_desc, &key, [1u8; 16]);
        let enc_p3 = encrypt_vzstd_chunk(v3_pak, &key, [2u8; 16]);
        let hex_d3 = chunk::hex(&sha_d3);
        let hex_p3 = chunk::hex(&sha_p3);
        let (hd3, hp3, ed3, ep3) = (hex_d3.clone(), hex_p3.clone(), enc_d3.clone(), enc_p3.clone());
        let srv_v3 = spawn_chunk_server(move |target| {
            if target.ends_with(&hd3) {
                http_200(&ed3)
            } else if target.ends_with(&hp3) {
                http_200(&ep3)
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        })
        .await;

        let v3_job = DepotJob {
            depot: 4200,
            key: key.to_vec(),
            old: None,
            manifest: Manifest {
                depot: 4200,
                gid: 3003,
                files: vec![
                    FileEntry {
                        name: "descriptor.mod".into(),
                        size: v3_desc.len() as u64,
                        sha: sha_d3.clone(),
                        chunks: vec![Chunk {
                            sha: sha_d3,
                            offset: 0,
                            size: v3_desc.len() as u32,
                            compressed: enc_d3.len() as u32,
                        }],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                    FileEntry {
                        name: "broken.pak".into(),
                        size: v3_pak.len() as u64,
                        sha: sha_p3.clone(),
                        chunks: vec![Chunk {
                            sha: sha_p3,
                            offset: 0,
                            size: v3_pak.len() as u32,
                            compressed: enc_p3.len() as u32,
                        }],
                        directory: false,
                        executable: false,
                        link: None,
                    },
                ],
                ..Default::default()
            },
        };
        let cdn_v3 = Arc::new(Cdn::new_http_for_test(vec![crate::cdn::Server::simple(srv_v3, true, 0.0)]));
        install(cdn_v3, &dir, vec![v3_job], Arc::new(Progress::default())).await.unwrap();
        assert_eq!(fs::read(dir.join("descriptor.mod")).unwrap(), v3_desc);
        assert_eq!(fs::read(dir.join("broken.pak")).unwrap(), v3_pak);
        assert!(!dir.join("descriptor.mod.sirpart").exists());
        assert!(!dir.join("broken.pak.sirpart").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
