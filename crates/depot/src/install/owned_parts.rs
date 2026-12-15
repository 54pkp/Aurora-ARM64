//! ARM: stage writes privately for one pinned download. Never adopt previous
//! .sirpart files or infer permission to unlink something from a manifest.
use super::{Error, Progress, Result, resolve_inside};
use std::collections::hash_map::RandomState;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read};
#[cfg(test)]
use sha1::{Digest, Sha1};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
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

pub struct Parts {
    name: String,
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
            game: Box::new(game),
            stage: OnceLock::new(),
            entries: Mutex::new(Vec::new()),
            skipped: Mutex::new(Vec::new()),
            planned_files: Mutex::new(std::collections::VecDeque::new()),
        }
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
        let root = fd(&game).join(&self.name);
        // A collision is an error. Never open an old interrupted stage.
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let private = File::open(&root)?;
        same_dir(&private, &root)?;
        self.stage
            .set(Stage { game, private })
            .map_err(|_| changed())
    }

    fn current(&self) -> Result<&Stage> {
        let stage = self.stage.get().ok_or_else(changed)?;
        let live = (self.game)()?;
        same_dir(&stage.game, &fd(&live))?;
        same_dir(&stage.private, &fd(&live).join(&self.name))?;
        Ok(stage)
    }

    pub(super) fn allocate(&self, index: usize, rel: &str, entry: std::sync::Arc<super::FileEntry>) -> Result<()> {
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
        let file = File::create_new(stage.part(index))?;
        file.set_len(size)?;
        let last = stamp(file.metadata()?)?;
        if last.len != size {
            return Err(changed());
        }
        entries.push(Receipt {
            written: vec![false; entry.chunks.len()],
            entry,
            previous,
            last,
            published: false,
        });
        Ok(())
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
}
