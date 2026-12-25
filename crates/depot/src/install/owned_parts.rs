//! ARM: stage writes privately for one pinned download. Supports both ephemeral
//! non-resumable stages (`Parts::new`) and deterministic, lock-protected
//! resumable `.aurora-stage-<appid>-<manifest_hash>.sirpart/` stages with atomic
//! `stage.json` checkpointing and chunk-level SHA-1 verification (`Parts::resumable`).
use super::{Error, Progress, Result, resolve_inside};
use sha1::{Digest, Sha1};
use std::collections::hash_map::RandomState;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, atomic::Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    file: (u64, u64),
    len: u64,
    changed: (i64, i64),
    modified: (i64, i64),
}

fn changed() -> Error {
    Error::Format("download staging or destination changed".into())
}

fn stamp(m: fs::Metadata) -> Result<Stamp> {
    if !m.is_file() || m.nlink() != 1 {
        return Err(changed());
    }
    Ok(Stamp {
        file: (m.dev(), m.ino()),
        len: m.len(),
        changed: (m.ctime(), m.ctime_nsec()),
        modified: (m.mtime(), m.mtime_nsec()),
    })
}

fn inspect(path: &Path) -> Result<Option<Stamp>> {
    match fs::symlink_metadata(path) {
        Ok(m) => stamp(m).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn fd(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}/.", dir.as_raw_fd()))
}

fn same_dir(a: &File, b: &Path) -> Result<()> {
    let a = a.metadata()?;
    let b = fs::symlink_metadata(b)?;
    if a.is_dir() && b.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino()) {
        Ok(())
    } else {
        Err(changed())
    }
}

// Syncing a pinned directory can still succeed after it was moved away
// from the game's path. In that case the new files are not installed there.
fn flush_parent((path, dir): (PathBuf, File)) -> Result<()> {
    dir.sync_all()?;
    same_dir(&dir, &path.join("."))
}

// A competing creator must win even in the gap after the last stat.
// Never fall back to an overwriting rename if the filesystem lacks this flag.
fn publish_part(part: &Path, target: &Path, previous: Option<Stamp>) -> Result<()> {
    if previous.is_some() {
        fs::rename(part, target)?;
    } else {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, part, CWD, target, RenameFlags::NOREPLACE).map_err(io::Error::from)?;
    }
    Ok(())
}

struct Stage {
    game: File,
    private: File,
}

impl Stage {
    fn part(&self, index: usize) -> PathBuf {
        fd(&self.private).join(index.to_string())
    }
}

use crate::manifest::audit::{verify_contents, verify_layout as validate_layout};

struct Cancellable<'a>(&'a mut File, &'a Progress);

impl Read for Cancellable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.cancel.load(Ordering::Acquire) {
            return Err(io::Error::other("cancelled"));
        }
        self.0.read(buf)
    }
}

// A same-length installed file may have changed since the old manifest.
// Preserve cancellation and fail on I/O errors instead of treating them
// as authorization to replace an unreadable destination.
fn verified_existing(path: &Path, entry: &super::FileEntry, progress: &Progress, expected: Stamp) -> Result<Option<Stamp>> {
    let mut file = File::open(path)?;
    if stamp(file.metadata()?)? != expected { return Err(changed()); }
    let result = verify_contents(entry, Cancellable(&mut file, progress));
    if progress.cancel.load(Ordering::Acquire) { return Err(Error::Cancelled); }
    if inspect(path)? != Some(expected) { return Err(changed()); }
    match result {
        Ok(()) => Ok(Some(expected)),
        Err(Error::Format(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

struct Receipt {
    entry: std::sync::Arc<super::FileEntry>,
    written: Vec<bool>,
    previous: Option<Stamp>,
    last: Stamp,
    published: bool,
}

struct ResumableMeta {
    app_id: u32,
    manifest_hash: String,
    depots: Vec<(u32, u64)>,
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn format_depots_json(depots: &[(u32, u64)]) -> String {
    let mut out = String::from("[");
    for (i, (depot, gid)) in depots.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "[{depot},{gid}]");
    }
    out.push(']');
    out
}

fn journal_matches_meta(text: &str, meta: &ResumableMeta) -> bool {
    let prefix = format!(
        "{{\"version\":1,\"app_id\":{},\"manifest_hash\":\"{}\",\"depots\":{},\"files\":[",
        meta.app_id,
        json_escape(&meta.manifest_hash),
        format_depots_json(&meta.depots),
    );
    let trimmed = text.trim();
    trimmed.starts_with(&prefix) && trimmed.ends_with("]}")
}

fn remove_stage_contents(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.file_type().is_symlink() && meta.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn cleanup_stale_app_stages(game_dir: &Path, app_id: u32, active_name: &str) {
    let prefix = format!(".aurora-stage-{app_id}-");
    let Ok(entries) = fs::read_dir(game_dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if name_str == active_name || !name_str.starts_with(&prefix) || !name_str.ends_with(".sirpart") {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.file_type().is_symlink() && meta.is_dir() {
                remove_stage_contents(&path);
                let _ = fs::remove_dir(&path);
            }
        }
    }
}

pub struct Parts {
    name: String,
    resumable: Option<ResumableMeta>,
    // Recheck the selected volume, install directory and original app at
    // each phase. The caller retains the original directory lock throughout.
    game: Box<dyn Fn() -> Result<File> + Send + Sync>,
    stage: OnceLock<Stage>,
    entries: Mutex<Vec<Receipt>>,
    // Unchanged files may be replaced while the other depots download.
    skipped: Mutex<Vec<(String, Stamp)>>,
    planned_files: Mutex<std::collections::VecDeque<(String, Option<Stamp>)>>,
}

impl Parts {
    pub fn new(game: impl Fn() -> Result<File> + Send + Sync + 'static) -> Self {
        let nonce = RandomState::new().build_hasher().finish();
        Self {
            name: format!(".aurora-{nonce:016x}.sirpart"),
            resumable: None,
            game: Box::new(game),
            stage: OnceLock::new(),
            entries: Mutex::new(Vec::new()),
            skipped: Mutex::new(Vec::new()),
            planned_files: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    /// Construct a deterministic, lock-protected resumable stage directory
    /// `.aurora-stage-<appid>-<manifest_hash>.sirpart/` with atomic `stage.json`
    /// checkpointing and chunk-level SHA-1 verification on resume.
    pub fn resumable(
        app_id: u32,
        mut depots: Vec<(u32, u64)>,
        manifest_hash: String,
        game: impl Fn() -> Result<File> + Send + Sync + 'static,
    ) -> Self {
        depots.sort_unstable();
        let name = format!(".aurora-stage-{app_id}-{manifest_hash}.sirpart");
        Self {
            name,
            resumable: Some(ResumableMeta {
                app_id,
                manifest_hash,
                depots,
            }),
            game: Box::new(game),
            stage: OnceLock::new(),
            entries: Mutex::new(Vec::new()),
            skipped: Mutex::new(Vec::new()),
            planned_files: Mutex::new(std::collections::VecDeque::new()),
        }
    }

    pub fn stage_name(&self) -> &str {
        &self.name
    }

    // A file may be created or edited while the rest of the depots are
    // checked. Bind even a missing target before preflight or allocation.
    pub(super) fn intact(&self, path: &Path, entry: &super::FileEntry, progress: &Progress, previously_skipped: bool) -> Result<bool> {
        if progress.cancel.load(Ordering::Acquire) { return Err(Error::Cancelled); }
        let before = inspect(path)?;
        if let Some(prior) = before.filter(|m| m.len == entry.size) {
            if let Some(verified) = verified_existing(path, entry, progress, prior)? {
                self.skipped.lock().map_err(|_| changed())?.push((entry.name.clone(), verified));
                return Ok(true);
            }
            // This is not a repair request. A different depot may have
            // owned this path, or the player may have edited it. Neither
            // the size nor an old cached digest can resolve that decision.
            if previously_skipped {
                return Err(Error::Format("Local file differs from the unchanged manifest. Verify game files before retrying.".into()));
            }
        }
        self.planned_files.lock().map_err(|_| changed())?.push_back((entry.name.clone(), before));
        Ok(false)
    }

    // Run after resolving winning depots but before preflight can create
    // a game folder. Zero writes is valid when all real files were verified.
    pub(super) fn check_plan(&self, report: &super::Report, writes: usize) -> Result<()> {
        if report.files == 0 {
            return Err(Error::Format("No regular files in the selected download.".into()));
        }
        if report.skipped.checked_add(writes) != Some(report.files)
            || report.skipped != self.skipped.lock().map_err(|_| changed())?.len()
            || writes != self.planned_files.lock().map_err(|_| changed())?.len()
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn planned(&self, dir: &Path, index: usize) -> PathBuf {
        dir.join(&self.name).join(index.to_string())
    }

    pub(super) fn begin(&self, dir: &Path) -> Result<()> {
        let game = (self.game)()?;
        same_dir(&game, dir)?;
        let game_fd = fd(&game);
        let root = game_fd.join(&self.name);
        if let Some(meta) = &self.resumable {
            // Manifest GID changed: clean up older deterministic stages for this app.
            cleanup_stale_app_stages(&game_fd, meta.app_id, &self.name);
            match fs::DirBuilder::new().mode(0o700).create(&root) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let m = fs::symlink_metadata(&root)?;
                    if m.file_type().is_symlink() || !m.is_dir() {
                        return Err(changed());
                    }
                }
                Err(e) => return Err(e.into()),
            }
            let private = File::open(&root)?;
            same_dir(&private, &root)?;
            rustix::fs::flock(&private, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                .map_err(|e| Error::Io(io::Error::from(e)))?;
            let journal_path = fd(&private).join("stage.json");
            match fs::symlink_metadata(&journal_path) {
                Ok(m) if !m.file_type().is_symlink() && m.is_file() => {
                    let ok = fs::read_to_string(&journal_path)
                        .map(|text| journal_matches_meta(&text, meta))
                        .unwrap_or(false);
                    if !ok {
                        remove_stage_contents(&fd(&private));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => {
                    remove_stage_contents(&fd(&private));
                }
            }
            self.stage
                .set(Stage { game, private })
                .map_err(|_| changed())
        } else {
            // A collision is an error. Never open an old interrupted stage.
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            let private = File::open(&root)?;
            same_dir(&private, &root)?;
            self.stage
                .set(Stage { game, private })
                .map_err(|_| changed())
        }
    }

    fn current(&self) -> Result<&Stage> {
        let stage = self.stage.get().ok_or_else(changed)?;
        let live = (self.game)()?;
        same_dir(&stage.game, &fd(&live))?;
        same_dir(&stage.private, &fd(&live).join(&self.name))?;
        Ok(stage)
    }

    pub(super) fn allocate(&self, index: usize, rel: &str, entry: std::sync::Arc<super::FileEntry>) -> Result<Vec<bool>> {
        validate_layout(&entry)?;
        if rel != entry.name { return Err(changed()); }
        let size = entry.size;
        let stage = self.stage.get().ok_or_else(changed)?;
        let mut entries = self.entries.lock().map_err(|_| changed())?;
        if entries.len() != index {
            return Err(changed());
        }
        let dst = resolve_inside(&fd(&stage.game), rel)?;
        let (name, previous) = {
            let mut planned = self.planned_files.lock().map_err(|_| changed())?;
            let item = planned.pop_front().ok_or_else(changed)?;
            if planned.is_empty() { planned.shrink_to_fit(); }
            item
        };
        if name != rel || inspect(&dst)? != previous { return Err(changed()); }
        let part_path = stage.part(index);
        let mut written = vec![false; entry.chunks.len()];
        let last = if self.resumable.is_some() {
            let existing = inspect(&part_path)?;
            if let Some(expected) = existing.filter(|m| m.len <= size) {
                let file = OpenOptions::new().read(true).write(true).open(&part_path)?;
                if stamp(file.metadata()?)? != expected {
                    return Err(changed());
                }
                let mut buf = Vec::new();
                for (ci, c) in entry.chunks.iter().enumerate() {
                    // Verify complete chunks against the *original* physical length.
                    // A torn tail must not gain credit from the zeroes added below.
                    if c.offset.checked_add(u64::from(c.size)).is_none_or(|end| end > expected.len) {
                        continue;
                    }
                    let len = c.size as usize;
                    buf.resize(len, 0);
                    if file.read_exact_at(&mut buf, c.offset).is_ok()
                        && Sha1::digest(&buf).as_slice() == c.sha.as_slice()
                    {
                        written[ci] = true;
                    }
                }
                if stamp(file.metadata()?)? != expected || inspect(&part_path)? != Some(expected) {
                    return Err(changed());
                }
                if expected.len == size {
                    expected
                } else {
                    file.set_len(size)?;
                    let extended = stamp(file.metadata()?)?;
                    if extended.file != expected.file || extended.len != size
                        || inspect(&part_path)? != Some(extended)
                    {
                        return Err(changed());
                    }
                    extended
                }
            } else {
                if existing.is_some() {
                    let _ = fs::remove_file(&part_path);
                }
                let file = File::create_new(&part_path)?;
                file.set_len(size)?;
                let st = stamp(file.metadata()?)?;
                if st.len != size {
                    return Err(changed());
                }
                st
            }
        } else {
            let file = File::create_new(&part_path)?;
            file.set_len(size)?;
            let st = stamp(file.metadata()?)?;
            if st.len != size {
                return Err(changed());
            }
            st
        };
        entries.push(Receipt {
            written: written.clone(),
            entry,
            previous,
            last,
            published: false,
        });
        Ok(written)
    }

    /// Atomically persist `stage.json` recording depot GIDs and verified
    /// per-file chunk bitmaps so transient failures/pauses resume cleanly.
    pub fn flush_journal(&self) {
        let Some(meta) = &self.resumable else { return };
        let Ok(stage) = self.current() else { return };
        let Ok(entries) = self.entries.lock() else { return };

        let mut json = String::new();
        use std::fmt::Write as _;
        let _ = write!(
            json,
            "{{\"version\":1,\"app_id\":{},\"manifest_hash\":\"{}\",\"depots\":{},\"files\":[",
            meta.app_id,
            json_escape(&meta.manifest_hash),
            format_depots_json(&meta.depots),
        );
        for (idx, item) in entries.iter().enumerate() {
            if idx > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "{{\"index\":{idx},\"rel\":\"{}\",\"size\":{},\"verified_chunks\":[",
                json_escape(&item.entry.name),
                item.entry.size,
            );
            let mut first = true;
            for (ci, &ok) in item.written.iter().enumerate() {
                if ok {
                    if !first {
                        json.push(',');
                    }
                    first = false;
                    let _ = write!(json, "{ci}");
                }
            }
            json.push_str("]}");
        }
        json.push_str("]}");
        drop(entries);

        let dir = fd(&stage.private);
        let tmp = dir.join("stage.json.tmp");
        let dst = dir.join("stage.json");
        let _ = fs::remove_file(&tmp);
        if let Ok(mut f) = File::create_new(&tmp) {
            if f.write_all(json.as_bytes()).is_ok()
                && f.sync_all().is_ok()
                && fs::rename(&tmp, &dst).is_ok()
            {
                let _ = stage.private.sync_all();
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub(super) fn open(&self, index: usize) -> Result<File> {
        let path = self.stage.get().ok_or_else(changed)?.part(index);
        let file = OpenOptions::new().write(true).open(&path)?;
        let m = stamp(file.metadata()?)?;
        if !inspect(&path)?.is_some_and(|n| n.file == m.file && n.len == m.len) {
            return Err(changed());
        }
        self.check(index, &file, None)?;
        Ok(file)
    }

    pub(super) fn check(&self, index: usize, file: &File, written: Option<(u64, usize)>) -> Result<()> {
        let mut entries = self.entries.lock().map_err(|_| changed())?;
        let item = entries.get_mut(index).ok_or_else(changed)?;
        let now = stamp(file.metadata()?)?;
        // Parallel chunks may advance timestamps between any two writes.
        if item.published || now.file != item.last.file || now.len != item.last.len {
            return Err(changed());
        }
        if let Some((offset, len)) = written {
            let pos = item.entry.chunks.binary_search_by_key(&offset, |c| c.offset).map_err(|_| changed())?;
            if item.written[pos] || item.entry.chunks[pos].size as usize != len { return Err(changed()); }
            item.written[pos] = true;
            item.last = now;
        }
        Ok(())
    }

    fn validate(stage: &Stage, index: usize, item: &Receipt) -> Result<(PathBuf, PathBuf)> {
        let part = stage.part(index);
        let dst = resolve_inside(&fd(&stage.game), &item.entry.name)?;
        if item.published || inspect(&part)? != Some(item.last) || inspect(&dst)? != item.previous {
            return Err(changed());
        }
        Ok((part, dst))
    }

    pub(super) fn commit(&self, progress: &Progress, count: usize) -> Result<()> {
        let cancelled = || {
            if progress.cancel.load(Ordering::Acquire) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        cancelled()?;
        let stage = self.current()?;
        let mut entries = self.entries.lock().map_err(|_| changed())?;
        if entries.len() != count || !self.planned_files.lock().map_err(|_| changed())?.is_empty() {
            return Err(changed());
        }
        // Verify every staged file before the first rename. Length alone
        // cannot distinguish unwritten sparse extents from real zero bytes.
        for (i, item) in entries.iter().enumerate() {
            cancelled()?;
            let part = stage.part(i);
            if item.published || item.written.contains(&false) || inspect(&part)? != Some(item.last) {
                return Err(changed());
            }
            let mut file = File::open(&part)?;
            if stamp(file.metadata()?)? != item.last { return Err(changed()); }
            let verified = verify_contents(&item.entry, Cancellable(&mut file, progress));
            cancelled()?;
            verified?;
            if stamp(file.metadata()?)? != item.last { return Err(changed()); }
            file.sync_all()?;
        }
        // A skipped file is not a staged part. Recheck its identity and
        // change times under the game pin, without a second content pass.
        let root = fd(&stage.game);
        for (name, expected) in self.skipped.lock().map_err(|_| changed())?.iter() {
            cancelled()?;
            if inspect(&resolve_inside(&root, name)?)? != Some(*expected) {
                return Err(changed());
            }
        }
        // Hashing a large batch can take minutes. Check all destinations
        // after that work, not just as each file reaches its own rename.
        for (i, item) in entries.iter().enumerate() {
            cancelled()?;
            Self::validate(stage, i, item)?;
        }
        self.current()?;
        cancelled()?;
        // One commit boundary, one atomic replacement per file. Once begun,
        // don't claim cancellation and leave a partially committed update.
        // Sync the exact directory descriptors used for rename. Keep only
        // one parent pinned at a time, even for large directory trees.
        let mut parent: Option<(PathBuf, File)> = None;
        let publication = entries.iter_mut().enumerate().try_for_each(|(i, item)| -> Result<()> {
            let (part, dst) = Self::validate(stage, i, item)?;
            let dir = dst.parent().ok_or_else(changed)?;
            if parent.as_ref().is_none_or(|(path, _)| path != dir) {
                if let Some(old) = parent.take() {
                    flush_parent(old)?;
                }
                parent = Some((dir.to_owned(), File::open(dir)?));
            }
            let (_, pin) = parent.as_ref().ok_or_else(changed)?;
            same_dir(pin, &dir.join("."))?;
            let target = fd(pin).join(dst.file_name().ok_or_else(changed)?);
            if inspect(&target)? != item.previous { return Err(changed()); }
            publish_part(&part, &target, item.previous)?;
            item.published = true;
            Ok(())
        });
        // Flush earlier renames even when a later replacement failed.
        let destination = parent.map(flush_parent).transpose();
        let source = stage.private.sync_all();
        publication?;
        destination?;
        source?;
        self.current()?;
        Ok(())
    }

    // Only called once pending blocking writes have drained. Do not sweep a
    // directory, including a stage left over after power loss. On uncertainty
    // leave the affected item untouched.
    pub fn cleanup(&self) {
        let Ok(stage) = self.current() else { return };
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        for (i, item) in entries.drain(..).enumerate() {
            if item.published {
                continue;
            }
            let path = stage.part(i);
            if matches!(inspect(&path),Ok(Some(m)) if m==item.last) {
                let _ = fs::remove_file(path);
            }
        }
        if self.resumable.is_some() {
            let dir = fd(&stage.private);
            let _ = fs::remove_file(dir.join("stage.json"));
            let _ = fs::remove_file(dir.join("stage.json.tmp"));
        }
        let root = fd(&stage.game).join(&self.name);
        if same_dir(&stage.private, &root).is_ok() {
            let _ = fs::remove_dir(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, atomic::AtomicBool};

    // Synthetic roots are exclusively created. Never walk a directory or
    // clean by extension, even in the tests.
    fn example(name: &str, run: impl FnOnce(&Path)) {
        let nonce = RandomState::new().build_hasher().finish();
        let dir = std::env::temp_dir().join(format!("aurora-cancel-test-{name}-{nonce:x}"));
        fs::create_dir(&dir).unwrap();
        run(&dir);
        fs::remove_dir(&dir).unwrap();
    }

    fn fixture(dir: &Path, live: Arc<AtomicBool>) -> Parts {
        let root = dir.to_owned();
        let p = Parts::new(move || {
            if !live.load(Ordering::Acquire) {
                return Err(changed());
            }
            Ok(File::open(&root)?)
        });
        p.begin(dir).unwrap();
        p
    }

    fn entry(rel: &str, bytes: &[u8]) -> super::super::FileEntry {
        super::super::FileEntry {
            name: rel.into(), size: bytes.len() as u64, sha: Sha1::digest(bytes).to_vec(),
            chunks: bytes.chunks(3).enumerate().map(|(i, data)| crate::manifest::Chunk {
                offset: i as u64 * 3, size: data.len() as u32, compressed: 1, sha: Sha1::digest(data).to_vec(),
            }).collect(),
            directory: false, executable: false, link: None,
        }
    }

    fn allocate_test_part(p: &Parts, i: usize, file: &super::super::FileEntry) {
        let root = fd(&p.stage.get().unwrap().game);
        assert!(!p.intact(&root.join(&file.name), file, &Progress::default(), false).unwrap());
        p.allocate(i, &file.name, Arc::new(file.clone())).unwrap();
    }

    fn write_part(p: &Parts, i: usize, rel: &str) {
        allocate_test_part(p, i, &entry(rel, b"new"));
        let mut f = p.open(i).unwrap();
        p.check(i, &f, None).unwrap();
        f.write_all(b"new").unwrap();
        p.check(i, &f, Some((0, 3))).unwrap();
    }

    #[test]
    fn same_size_is_not_a_verified_install() {
        example("existing", |dir| {
            let path = dir.join("slot");
            let mut file = File::create_new(&path).unwrap();
            file.write_all(b"abcdef").unwrap();
            drop(file);
            let progress = Progress::default();
            let p = fixture(dir, Arc::new(AtomicBool::new(true)));
            let valid = entry("slot", b"abcdef");
            assert!(p.intact(&path, &valid, &progress, true).unwrap());
            let different = entry("slot", b"abcdeg");
            assert!(!p.intact(&path, &different, &progress, false).unwrap());
            assert!(p.intact(&path, &different, &progress, true).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"abcdef");
            let mut bad = valid.clone();
            bad.chunks[1].sha[0] ^= 1;
            assert!(!p.intact(&path, &bad, &progress, false).unwrap());
            progress.cancel.store(true, Ordering::Release);
            assert!(matches!(p.intact(&path, &valid, &progress, true), Err(Error::Cancelled)));
            fs::remove_file(&path).unwrap();
            p.cleanup();
        });
    }

    #[test]
    fn skipped_file_replaced_during_download_blocks_first_rename() {
        example("skipped", |dir| {
            let p = fixture(dir, Arc::new(AtomicBool::new(true)));
            let file = dir.join("kept");
            let replacement = dir.join("replacement");
            fs::write(&file, b"original").unwrap();
            let progress = Progress::default();
            assert!(p.intact(&file, &entry("kept", b"original"), &progress, true).unwrap());
            write_part(&p, 0, "next");
            fs::write(&replacement, b"modified").unwrap();
            fs::rename(&replacement, &file).unwrap();
            assert!(p.commit(&progress, 1).is_err());
            assert!(!dir.join("next").exists());
            assert_eq!(fs::read(&file).unwrap(), b"modified");
            p.cleanup();
            fs::remove_file(file).unwrap();
        });
    }

    #[test]
    fn real_plan_distinguishes_no_files_from_no_new_writes() {
        example("plan", |dir| {
            let p = Parts::new(|| panic!("preflight must not open a game here"));
            let mut report = super::super::Report::default();
            assert!(p.check_plan(&report, 0).is_err());
            let dst = dir.join("empty");
            fs::write(&dst, b"").unwrap();
            let progress = Progress::default();
            assert!(p.intact(&dst, &entry("empty", b""), &progress, false).unwrap());
            report.files = 1;
            report.skipped = 1;
            assert!(p.check_plan(&report, 0).is_ok());
            let next = dir.join("next");
            assert!(!p.intact(&next, &entry("next", b"new"), &progress, false).unwrap());
            assert!(p.check_plan(&report, 0).is_err());
            report.files = 2;
            assert!(p.check_plan(&report, 1).is_ok());
            fs::remove_file(dst).unwrap();
        });
    }

    #[test]
    fn fresh_publication_never_replaces_a_late_creator() {
        example("late-create", |dir| {
            let target = dir.join("target");
            let part = dir.join("part");
            fs::write(&part, b"new").unwrap();
            let absent = inspect(&target).unwrap();
            assert!(absent.is_none());
            fs::write(&target, b"other").unwrap();
            assert!(publish_part(&part, &target, absent).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"other");
            assert_eq!(fs::read(&part).unwrap(), b"new");
            fs::remove_file(&target).unwrap();
            publish_part(&part, &target, absent).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
            fs::remove_file(target).unwrap();
        });
    }

    #[test]
    fn a_destination_created_after_planning_is_not_an_update_target() {
        example("appeared", |dir| {
            let p = fixture(dir, Arc::new(AtomicBool::new(true)));
            let path = dir.join("first");
            let plan = entry("first", b"new");
            assert!(!p.intact(&path, &plan, &Progress::default(), false).unwrap());
            let mut file = File::create_new(&path).unwrap();
            file.write_all(b"usr").unwrap();
            assert!(p.allocate(0, "first", Arc::new(plan)).is_err());
            p.cleanup();
            assert_eq!(fs::read(&path).unwrap(), b"usr");
            fs::remove_file(path).unwrap();
        });
    }

    #[test]
    fn rejects_gaps_overlap_duplicate_offsets_and_invalid_digests() {
        let valid = entry("data", b"abcdef");
        assert!(validate_layout(&valid).is_ok());
        assert!(validate_layout(&entry("empty", b"")).is_ok());
        let mut invalid = valid.clone();
        invalid.chunks[0].sha[0] ^= 1;
        assert!(verify_contents(&invalid, &b"abcdef"[..]).is_err());
        invalid = valid.clone();
        invalid.sha[0] ^= 1;
        assert!(verify_contents(&invalid, &b"abcdef"[..]).is_err());
        for issue in 0..9 {
            let mut bad = valid.clone();
            match issue {
                0 => bad.chunks.clear(),
                1 => bad.chunks.truncate(1),
                2 => bad.chunks[1].offset = 0,
                3 => bad.chunks[1].offset = 2,
                4 => bad.chunks[1].offset = 4,
                5 => bad.chunks[1].size = 0,
                6 => bad.chunks[1].size = u32::MAX,
                7 => bad.chunks[1].sha.clear(),
                _ => bad.sha.clear(),
            }
            assert!(validate_layout(&bad).is_err(), "issue {issue}");
        }
    }

    #[test]
    fn incomplete_or_wrong_second_file_stops_before_first_rename() {
        for incomplete in [true, false] {
            example("partial", |dir| {
                let p = fixture(dir, Arc::new(AtomicBool::new(true)));
                write_part(&p, 0, "first");
                // A preallocated zero tail even matches the expected digest.
                // It must not count as a successful write.
                allocate_test_part(&p, 1, &entry("second", b"abc\0\0\0"));
                let mut file = p.open(1).unwrap();
                file.write_all(b"abc").unwrap();
                p.check(1, &file, Some((0, 3))).unwrap();
                assert!(p.check(1, &file, Some((0, 3))).is_err());
                assert!(p.check(1, &file, Some((3, 2))).is_err());
                if !incomplete {
                    file.write_all(b"xyz").unwrap();
                    p.check(1, &file, Some((3, 3))).unwrap();
                }
                drop(file);
                assert!(p.commit(&Progress::default(), 2).is_err());
                assert!(!dir.join("first").exists());
                assert!(!dir.join("second").exists());
                p.cleanup();
            });
        }
    }

    #[test]
    fn zero_chunks_require_each_position_even_when_every_digest_matches() {
        use std::os::unix::fs::FileExt;
        example("zero-middle", |dir| {
            let p = fixture(dir, Arc::new(AtomicBool::new(true)));
            let dst = dir.join("data");
            fs::write(&dst, b"old").unwrap();
            allocate_test_part(&p, 0, &entry("data", &[0; 9]));
            let f = p.open(0).unwrap();
            // Equal hashes at different offsets are distinct obligations.
            for offset in [6, 0] {
                f.write_all_at(&[0; 3], offset).unwrap();
                p.check(0, &f, Some((offset, 3))).unwrap();
            }
            assert!(p.check(0, &f, Some((0, 3))).is_err());
            assert_eq!(fs::read(p.planned(dir, 0)).unwrap(), [0; 9]);
            assert!(p.commit(&Progress::default(), 1).is_err());
            assert_eq!(fs::read(&dst).unwrap(), b"old");
            f.write_all_at(&[0; 3], 3).unwrap();
            p.check(0, &f, Some((3, 3))).unwrap();
            drop(f);
            p.commit(&Progress::default(), 1).unwrap();
            p.cleanup();
            assert_eq!(fs::read(&dst).unwrap(), [0; 9]);
            fs::remove_file(dst).unwrap();
        });
    }

    #[test]
    fn cancelled_or_interrupted_run_never_adopts_shared_files_or_older_parts() {
        example("retry", |dir| {
            let live = Arc::new(AtomicBool::new(true));
            let dst = dir.join("data");
            let shared = dir.join("data.sirpart");
            fs::write(&dst, b"old").unwrap();
            fs::write(&shared, b"unrelated").unwrap();
            let first = fixture(dir, live.clone());
            write_part(&first, 0, "data");
            let stranded = first.planned(dir, 0);
            let old_stage = stranded.parent().unwrap().to_owned();
            drop(first); // like loss of process-local receipts
            let next = fixture(dir, live.clone());
            write_part(&next, 0, "data");
            allocate_test_part(&next, 1, &entry("empty", b""));
            let progress = Progress::default();
            progress.cancel.store(true, Ordering::Release);
            assert!(matches!(next.commit(&progress, 2), Err(Error::Cancelled)));
            next.cleanup();
            next.cleanup();
            assert_eq!(fs::read(&dst).unwrap(), b"old");
            assert!(!dir.join("empty").exists());
            assert_eq!(fs::read(&shared).unwrap(), b"unrelated");
            assert_eq!(fs::read(&stranded).unwrap(), b"new");
            let third = fixture(dir, live);
            write_part(&third, 0, "data");
            third.commit(&Progress::default(), 1).unwrap();
            third.cleanup();
            assert_eq!(fs::read(&dst).unwrap(), b"new");
            assert_eq!(fs::read(&stranded).unwrap(), b"new");
            for file in [dst, shared, stranded] {
                fs::remove_file(file).unwrap();
            }
            fs::remove_dir(old_stage).unwrap();
        });
    }

    #[test]
    fn lost_media_and_changed_destination_fail_before_publication() {
        example("media", |dir| {
            let live = Arc::new(AtomicBool::new(true));
            let p = fixture(dir, live.clone());
            write_part(&p, 0, "first");
            write_part(&p, 1, "second");
            live.store(false, Ordering::Release);
            assert!(p.commit(&Progress::default(), 2).is_err());
            p.cleanup();
            assert!(p.planned(dir, 0).exists());
            live.store(true, Ordering::Release);
            fs::write(dir.join("second"), b"external").unwrap();
            assert!(p.commit(&Progress::default(), 2).is_err());
            p.cleanup();
            assert!(!dir.join("first").exists());
            assert_eq!(fs::read(dir.join("second")).unwrap(), b"external");
            fs::remove_file(dir.join("second")).unwrap();
        });
    }

    #[test]
    fn changed_staging_file_is_neither_published_nor_cleaned_by_name() {
        example("swap", |dir| {
            let p = fixture(dir, Arc::new(AtomicBool::new(true)));
            write_part(&p, 0, "first");
            let replacement = p.planned(dir, 0);
            fs::remove_file(&replacement).unwrap();
            fs::write(&replacement, b"other owner").unwrap();
            assert!(p.commit(&Progress::default(), 1).is_err());
            p.cleanup();
            assert_eq!(fs::read(&replacement).unwrap(), b"other owner");
            assert!(!dir.join("first").exists());
            fs::remove_file(&replacement).unwrap();
            fs::remove_dir(replacement.parent().unwrap()).unwrap();
        });
    }

    #[test]
    fn steampipe_zero_file_resumes_and_commits_then_verifies_as_intact() {
        use crate::manifest::audit::{EMPTY_SHA1, ZERO_SHA1};
        example("resumable-empty", |dir| {
            let open = || {
                let root = dir.to_owned();
                Parts::resumable(777, vec![(100, 1)], "1111222233334444".into(),
                    move || Ok(File::open(&root)?))
            };
            let mut zero = entry("empty", b"");
            zero.sha = ZERO_SHA1.to_vec();
            let plan = Arc::new(zero.clone());
            let dest = dir.join("empty");
            let progress = Progress::default();

            let first = open();
            first.begin(dir).unwrap();
            assert!(!first.intact(&dest, &plan, &progress, false).unwrap());
            assert!(first.allocate(0, "empty", plan.clone()).unwrap().is_empty());
            let part = first.planned(dir, 0);
            let before = inspect(&part).unwrap().unwrap();
            assert_eq!(before.len, 0);
            first.flush_journal();
            drop(first);

            let resumed = open();
            resumed.begin(dir).unwrap();
            assert!(!resumed.intact(&dest, &plan, &progress, false).unwrap());
            assert!(resumed.allocate(0, "empty", plan.clone()).unwrap().is_empty());
            let after = inspect(&part).unwrap().unwrap();
            assert_eq!((after.file, after.len), (before.file, 0));
            resumed.commit(&progress, 1).unwrap();
            resumed.cleanup();
            assert!(!part.exists());
            assert_eq!(fs::metadata(&dest).unwrap().len(), 0);
            assert_eq!(fs::read(&dest).unwrap(), b"");

            let verify = open();
            assert!(verify.intact(&dest, &zero, &progress, true).unwrap());
            let canonical = super::super::FileEntry { sha: EMPTY_SHA1.to_vec(), ..zero.clone() };
            assert!(open().intact(&dest, &canonical, &progress, true).unwrap());
            let wrong = super::super::FileEntry { sha: vec![0x11; 20], ..zero.clone() };
            assert!(open().intact(&dest, &wrong, &progress, true).is_err());
            fs::write(&dest, b"x").unwrap();
            assert!(!open().intact(&dest, &zero, &progress, false).unwrap());
            assert_eq!(fs::read(&dest).unwrap(), b"x");
            fs::remove_file(dest).unwrap();
        });
    }

    #[test]
    fn short_resumable_stage_reuses_only_intact_chunks_before_extending() {
        example("resumable-short", |dir| {
            let open = || {
                let root = dir.to_owned();
                Parts::resumable(777, vec![(100, 1)], "1111222233334444".into(),
                    move || Ok(File::open(&root)?))
            };
            let data = b"aaabbb\0\0\0";
            let plan = Arc::new(entry("pak.bin", data));
            let dest = dir.join("pak.bin");
            let progress = Progress::default();
            let first = open();
            first.begin(dir).unwrap();
            assert!(!first.intact(&dest, &plan, &progress, false).unwrap());
            assert_eq!(first.allocate(0, "pak.bin", plan.clone()).unwrap(), [false; 3]);
            let part = first.planned(dir, 0);
            fs::write(&part, b"aaaBAD\0").unwrap(); // one valid, one corrupt, one torn zero chunk
            let before = inspect(&part).unwrap().unwrap();
            first.flush_journal();
            drop(first);

            let resumed = open();
            resumed.begin(dir).unwrap();
            assert!(!resumed.intact(&dest, &plan, &progress, false).unwrap());
            assert_eq!(resumed.allocate(0, "pak.bin", plan).unwrap(), [true, false, false]);
            let after = inspect(&part).unwrap().unwrap();
            assert_eq!((after.file, after.len), (before.file, 9)); // extended, not replaced
            assert_eq!(fs::read(&part).unwrap(), b"aaaBAD\0\0\0");
            assert!(resumed.commit(&progress, 1).is_err());
            assert!(!dest.exists());

            let staged = resumed.open(0).unwrap();
            for (offset, bytes) in [(3, b"bbb"), (6, b"\0\0\0")] {
                staged.write_all_at(bytes, offset).unwrap();
                resumed.check(0, &staged, Some((offset, bytes.len()))).unwrap();
            }
            drop(staged);
            resumed.commit(&progress, 1).unwrap();
            resumed.cleanup();
            assert!(!part.exists());
            assert_eq!(fs::read(&dest).unwrap(), data);
            fs::remove_file(dest).unwrap();
        });
    }

    #[test]
    fn resumable_stage_adopts_verified_chunks_persists_journal_and_cleans_stale_gids() {
        example("resumable-adopt", |dir| {
            let root = dir.to_owned();
            let mk = |depots: Vec<(u32, u64)>, hash: &str| {
                let r = root.clone();
                Parts::resumable(777, depots, hash.into(), move || Ok(File::open(&r)?))
            };
            let file_entry = entry("pak.bin", b"aaabbbccc");
            let first = mk(vec![(100, 1)], "1111222233334444");
            assert_eq!(first.stage_name(), ".aurora-stage-777-1111222233334444.sirpart");
            first.begin(dir).unwrap();
            assert!(!first.intact(&dir.join("pak.bin"), &file_entry, &Progress::default(), false).unwrap());
            let initial_written = first.allocate(0, "pak.bin", Arc::new(file_entry.clone())).unwrap();
            assert_eq!(initial_written, vec![false, false, false]);
            // Write only the first two chunks (6 bytes), then simulate transient 403/network failure.
            let f = first.open(0).unwrap();
            f.write_all_at(b"aaa", 0).unwrap();
            first.check(0, &f, Some((0, 3))).unwrap();
            f.write_all_at(b"bbb", 3).unwrap();
            first.check(0, &f, Some((3, 3))).unwrap();
            drop(f);
            first.flush_journal();
            let stage_dir = dir.join(first.stage_name());
            let journal_text = fs::read_to_string(stage_dir.join("stage.json")).unwrap();
            assert!(journal_text.contains("\"app_id\":777"), "{journal_text}");
            assert!(journal_text.contains("\"verified_chunks\":[0,1]"), "{journal_text}");
            // Drop without cleanup (preserving .sirpart stage on transient error).
            drop(first);
            assert!(stage_dir.exists());

            // Resume with identical manifest_hash: chunks 0 and 1 are SHA-1 verified & skipped!
            let resumed = mk(vec![(100, 1)], "1111222233334444");
            resumed.begin(dir).unwrap();
            assert!(!resumed.intact(&dir.join("pak.bin"), &file_entry, &Progress::default(), false).unwrap());
            let reused = resumed.allocate(0, "pak.bin", Arc::new(file_entry.clone())).unwrap();
            assert_eq!(reused, vec![true, true, false]);
            // Write only chunk 2 and commit.
            let f2 = resumed.open(0).unwrap();
            f2.write_all_at(b"ccc", 6).unwrap();
            resumed.check(0, &f2, Some((6, 3))).unwrap();
            drop(f2);
            resumed.commit(&Progress::default(), 1).unwrap();
            resumed.cleanup();
            assert!(!stage_dir.exists());
            assert_eq!(fs::read(dir.join("pak.bin")).unwrap(), b"aaabbbccc");

            // Simulate a leftover stage from an older manifest GID; a new manifest GID cleans it up.
            let old_stage = mk(vec![(100, 1)], "aaaa0000bbbb1111");
            old_stage.begin(dir).unwrap();
            old_stage.flush_journal();
            let old_path = dir.join(old_stage.stage_name());
            assert!(old_path.exists());
            drop(old_stage);

            let new_stage = mk(vec![(100, 2)], "cccc2222dddd3333");
            new_stage.begin(dir).unwrap();
            assert!(!old_path.exists(), "manifest GID change must clean stale stage");
            new_stage.cleanup();
            fs::remove_file(dir.join("pak.bin")).unwrap();
        });
    }

    #[test]
    fn journal_matches_meta_rejects_app_id_prefix_collision_and_truncation() {
        let meta = ResumableMeta {
            app_id: 77,
            manifest_hash: "1111222233334444".into(),
            depots: vec![(100, 1)],
        };
        let exact = "{\"version\":1,\"app_id\":77,\"manifest_hash\":\"1111222233334444\",\"depots\":[[100,1]],\"files\":[]}";
        let prefix_collision = "{\"version\":1,\"app_id\":777,\"manifest_hash\":\"1111222233334444\",\"depots\":[[100,1]],\"files\":[]}";
        let truncated = "{\"version\":1,\"app_id\":77,\"manifest_hash\":\"1111222233334444\",\"depots\":[[100,1]],\"files\":[{\"index\":0";
        let wrong_gid = "{\"version\":1,\"app_id\":77,\"manifest_hash\":\"1111222233334444\",\"depots\":[[100,2]],\"files\":[]}";
        assert!(journal_matches_meta(exact, &meta));
        assert!(!journal_matches_meta(prefix_collision, &meta));
        assert!(!journal_matches_meta(truncated, &meta));
        assert!(!journal_matches_meta(wrong_gid, &meta));
    }
}
