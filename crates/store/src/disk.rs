//! Steam's answers for game pages (store details, news, store info) saved on
//! disk. A game opened before shows at once, even after a restart or offline,
//! instead of waiting for Steam, so the app can keep only a few games in
//! memory. Off until the app calls [`init`].

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

static DIR: OnceLock<PathBuf> = OnceLock::new();
static NEXT_WRITE: AtomicUsize = AtomicUsize::new(0);
static WRITES_SINCE_TRIM: AtomicUsize = AtomicUsize::new(0);
static TRIM_RUNNING: AtomicBool = AtomicBool::new(false);

/// Folder size limit; trimmed back to 80% of it at start, oldest first.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Turn the cache on, in `dir`, and trim it in the background.
pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let trim_dir = dir.clone();
    std::thread::spawn(move || trim(&trim_dir));
    let _ = DIR.set(dir);
}

/// Total size of the saved answers (Settings → Storage).
pub fn size() -> u64 {
    let Some(dir) = DIR.get() else { return 0 };
    std::fs::read_dir(dir)
        .map(|r| r.flatten().filter_map(|e| e.metadata().ok()).fold(0u64, |acc, m| acc.saturating_add(m.len())))
        .unwrap_or(0)
}

/// Delete every saved answer.
pub fn clear() {
    if let Some(dir) = DIR.get() {
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::create_dir_all(dir);
    }
}

/// FNV-1a: a stable file name for a URL.
fn path_in(dir: &Path, key: &str) -> PathBuf {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    dir.join(format!("{hash:016x}.json"))
}

fn age(path: &Path) -> Option<Duration> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok())
}

fn read_fresh(path: &Path, max_age: Duration) -> Option<Vec<u8>> {
    age(path).filter(|a| *a <= max_age)?;
    std::fs::read(path).ok()
}

/// The saved answer for `key`, if it's younger than `max_age`.
pub(crate) fn read(key: &str, max_age: Duration) -> Option<Vec<u8>> {
    read_fresh(&path_in(DIR.get()?, key), max_age)
}

/// The saved answer for `key`, however old (when Steam can't be reached).
pub(crate) fn read_any(key: &str) -> Option<Vec<u8>> {
    std::fs::read(path_in(DIR.get()?, key)).ok()
}

fn write_snapshot(path: &Path, write_bytes: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    // Same-key requests can finish concurrently. Each writer must own its
    // staging file; neither may publish or continue writing into the other's.
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let sequence = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{pid}-{sequence}.part"));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            // A previous process may have left this file before exiting.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let filled = write_bytes(&mut file);
    drop(file);
    let published = filled.and_then(|()| std::fs::rename(&tmp, path));
    if published.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    published
}

pub(crate) fn write(key: &str, bytes: &[u8]) {
    let Some(dir) = DIR.get() else { return };
    let _ = std::fs::create_dir_all(dir);
    let path = path_in(dir, key);
    if write_snapshot(&path, |file| file.write_all(bytes)).is_ok()
        && WRITES_SINCE_TRIM.fetch_add(1, Ordering::Relaxed) >= 64
        && !TRIM_RUNNING.swap(true, Ordering::AcqRel)
    {
        WRITES_SINCE_TRIM.store(0, Ordering::Relaxed);
        let dir = dir.clone();
        std::thread::spawn(move || {
            trim(&dir);
            TRIM_RUNNING.store(false, Ordering::Release);
        });
    }
}

fn trim(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = read
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().fold(0u64, |acc, f| acc.saturating_add(f.1));
    if total <= MAX_BYTES {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= MAX_BYTES * 8 / 10 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let pid = std::process::id();
            let parent = std::env::temp_dir();
            loop {
                let sequence = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
                let path = parent.join(format!("aurora-store-cache-{pid}-{sequence}"));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("isolated cache test directory: {err}"),
                }
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn m48z_snapshot_matches_both_locale_axes_and_respects_freshness() -> io::Result<()> {
        let dir = TestDir::new();
        let us_en = path_in(&dir.0, "https://example.invalid/page?cc=us&l=english");
        let us_fr = path_in(&dir.0, "https://example.invalid/page?cc=us&l=french");
        let ca_en = path_in(&dir.0, "https://example.invalid/page?cc=ca&l=english");
        let ca_fr = path_in(&dir.0, "https://example.invalid/page?cc=ca&l=french");
        let en = br#"{"locale":"us-en"}"#;
        let fr = br#"{"locale":"us-fr"}"#;
        let ca = br#"{"locale":"ca-en"}"#;
        let ttl = Duration::from_secs(60);

        write_snapshot(&us_en, |file| file.write_all(en))?;
        write_snapshot(&us_fr, |file| file.write_all(fr))?;
        write_snapshot(&ca_en, |file| file.write_all(ca))?;
        File::options().write(true).open(&us_fr)?
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000))?;
        fs::write(ca_fr.with_extension("fixture.part"), br#"{"partial":"#)?;

        assert_eq!(read_fresh(&us_en, ttl).as_deref(), Some(en.as_slice()));
        assert_eq!(read_fresh(&ca_en, ttl).as_deref(), Some(ca.as_slice()));
        assert_eq!(read_fresh(&us_fr, ttl), None);
        assert_eq!(fs::read(&us_fr)?, fr); // Old bytes remain available to the exact-key fallback.
        assert_eq!(read_fresh(&ca_fr, ttl), None);
        assert!(!ca_fr.exists(), "unpublished bytes are not a cache entry");
        Ok(())
    }

    #[test]
    fn m48z_failed_overlapping_write_cannot_corrupt_completed_snapshot() -> io::Result<()> {
        let dir = TestDir::new();
        let path = path_in(&dir.0, "https://example.invalid/page?cc=ca&l=french");
        let earlier = br#"{"snapshot":"earlier"}"#;
        let fresh = br#"{"snapshot":"fresh"}"#;
        let ttl = Duration::from_secs(60);
        write_snapshot(&path, |file| file.write_all(earlier))?;
        let failed = write_snapshot(&path, |held| {
            held.write_all(br#"{"snapshot":"incomplete-"#)?;
            assert_eq!(read_fresh(&path, ttl).as_deref(), Some(earlier.as_slice()));
            // A second same-key request completes while the first has open
            // staging bytes. A late write and failure must be invisible.
            write_snapshot(&path, |file| file.write_all(fresh))?;
            held.write_all(b"not-published")?;
            Err(io::Error::other("fixture incomplete delivery"))
        });

        assert_eq!(failed.unwrap_err().to_string(), "fixture incomplete delivery");
        assert_eq!(read_fresh(&path, ttl).as_deref(), Some(fresh.as_slice()));
        assert_eq!(fs::read_dir(&dir.0)?.count(), 1, "failed staging file cleaned up");
        Ok(())
    }
}
