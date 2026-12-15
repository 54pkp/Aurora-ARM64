//! ARM: stage writes privately for one pinned download. Never adopt previous
//! .sirpart files or infer permission to unlink something from a manifest.
use super::{Error, Progress, Result, resolve_inside};
use std::collections::hash_map::RandomState;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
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

struct Stage {
    game: File,
    private: File,
}

impl Stage {
    fn part(&self, index: usize) -> PathBuf {
        fd(&self.private).join(index.to_string())
    }
}

struct Receipt {
    rel: String,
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
}

impl Parts {
    pub fn new(game: impl Fn() -> Result<File> + Send + Sync + 'static) -> Self {
        let nonce = RandomState::new().build_hasher().finish();
        Self {
            name: format!(".aurora-{nonce:016x}.sirpart"),
            game: Box::new(game),
            stage: OnceLock::new(),
            entries: Mutex::new(Vec::new()),
        }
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

    pub(super) fn allocate(&self, index: usize, rel: &str, size: u64) -> Result<()> {
        let stage = self.stage.get().ok_or_else(changed)?;
        let mut entries = self.entries.lock().map_err(|_| changed())?;
        if entries.len() != index {
            return Err(changed());
        }
        let dst = resolve_inside(&fd(&stage.game), rel)?;
        let previous = inspect(&dst)?;
        let file = File::create_new(stage.part(index))?;
        file.set_len(size)?;
        let last = stamp(file.metadata()?)?;
        if last.len != size {
            return Err(changed());
        }
        entries.push(Receipt {
            rel: rel.to_owned(),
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
        self.check(index, &file, false)?;
        Ok(file)
    }

    pub(super) fn check(&self, index: usize, file: &File, written: bool) -> Result<()> {
        let mut entries = self.entries.lock().map_err(|_| changed())?;
        let item = entries.get_mut(index).ok_or_else(changed)?;
        let now = stamp(file.metadata()?)?;
        // Parallel chunks may advance timestamps between any two writes.
        if item.published || now.file != item.last.file || now.len != item.last.len {
            return Err(changed());
        }
        if written {
            item.last = now;
        }
        Ok(())
    }

    fn validate(stage: &Stage, index: usize, item: &Receipt) -> Result<(PathBuf, PathBuf)> {
        let part = stage.part(index);
        let dst = resolve_inside(&fd(&stage.game), &item.rel)?;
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
        if entries.len() != count {
            return Err(changed());
        }
        // No final file changes while cancellation is still possible.
        for (i, item) in entries.iter().enumerate() {
            cancelled()?;
            let (part, _) = Self::validate(stage, i, item)?;
            OpenOptions::new().write(true).open(part)?.sync_data()?;
        }
        self.current()?;
        cancelled()?;
        // One commit boundary, one atomic replacement per file. Once begun,
        // don't claim cancellation and leave a partially committed update.
        for (i, item) in entries.iter_mut().enumerate() {
            let (part, dst) = Self::validate(stage, i, item)?;
            fs::rename(part, dst)?;
            item.published = true;
        }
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

    fn write_part(p: &Parts, i: usize, rel: &str) {
        p.allocate(i, rel, 3).unwrap();
        let mut f = p.open(i).unwrap();
        p.check(i, &f, false).unwrap();
        f.write_all(b"new").unwrap();
        p.check(i, &f, true).unwrap();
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
            next.allocate(1, "empty", 0).unwrap();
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
