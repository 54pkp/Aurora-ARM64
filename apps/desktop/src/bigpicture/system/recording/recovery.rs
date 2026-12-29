//! Evidence only for an interrupted, explicitly authorized recording save.
//! This is never an asset index or a stale publication/recording grant. A
//! cold preview reads only bounded private JSON and file metadata. It does
//! not open media, repair an index, overwrite, move or delete any data.
use super::{RecordingScope, TrimSourceStamp};
use serde::{Deserialize, Serialize};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Writer {
    pid: u32,
    started: SystemTime,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    version: u8,
    writer: Writer,
    root_id: (u64, u64),
    scope: RecordingScope,
    job: u64,
    duration_ms: u64,
    work: String,
    stage: String,
    destination: String,
    stamp: TrimSourceStamp,
}

impl Note {
    fn binds(&self, root: (u64,u64), owner: u64, job: u64) -> bool {
        let (stage_prefix, output_prefix, extension) = match self.stage.as_str() {
            "tail.mp4" => (".replay-", "aurora_replay", ".mp4"),
            "remux.mp4" => (".capture-export-", "aurora_clip", ".mp4"),
            "capture.mkv" => (".capture-", "aurora_clip", ".mkv"),
            _ => return false,
        };
        let legal_work = self.work.strip_prefix(stage_prefix).is_some_and(|suffix|
            (1..=64).contains(&suffix.len()) && suffix.bytes().all(|b|b.is_ascii_alphanumeric()));
        let prefix = format!("{output_prefix}_{}_", self.scope.app_id);
        let legal_name = self.destination.strip_prefix(&prefix)
            .and_then(|suffix| suffix.strip_suffix(extension))
            .and_then(|ids| ids.split_once('_')).is_some_and(|(time, seq)| {
                let parsed = time.parse::<u64>().ok().zip(seq.parse::<u64>().ok());
                parsed.is_some_and(|(t,s)| t != 0 && time == t.to_string() && seq == s.to_string())
            });
        self.version == 1 && self.writer.pid != 0 && self.root_id == root
            && self.scope.valid() && self.scope.account == owner && self.job == job
            && job != 0 && self.duration_ms != 0 && self.stamp.len > 0
            && (self.stage != "tail.mp4" || self.duration_ms <= 30_000)
            && legal_work && legal_name
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordingRecoveryDetail {
    job: u64, // ordering only; not rendered
    pub duration_ms: u64,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RecordingRecoveryPreview {
    pub review: usize,
    pub unavailable: usize,
    pub incomplete: bool,
    pub details: [Option<RecordingRecoveryDetail>; 4],
}

impl RecordingRecoveryPreview {
    fn add_review(&mut self, note: &Note) {
        self.review += 1;
        if let Some(i) = self.details.iter().position(|detail| detail.is_none_or(|d| d.job < note.job)) {
            let last = self.details.len() - 1;
            self.details.copy_within(i..last, i + 1);
            self.details[i] = Some(RecordingRecoveryDetail {
                job: note.job, duration_ms: note.duration_ms, bytes: note.stamp.len,
            });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileEvidence { Missing, Exact, SameLink, Other }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexEvidence { Missing, Exact, Other }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Candidate { AlreadySaved, Review, Unavailable }

fn classify(stage: FileEvidence, target: FileEvidence, index: IndexEvidence) -> Candidate {
    use FileEvidence::{Exact, Missing, SameLink};
    match (index, stage, target) {
        (IndexEvidence::Exact, _, _) => Candidate::AlreadySaved,
        (IndexEvidence::Missing, Exact, Missing)
        | (IndexEvidence::Missing, Exact | Missing | SameLink, Exact | SameLink) => Candidate::Review,
        _ => Candidate::Unavailable,
    }
}

#[cfg(target_os = "linux")]
mod local {
    use super::*;
    use crate::bigpicture::system::recording::{
        existing_recording_directory, publication_root, published_asset_dir, read_published_asset_with,
    };
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;
    use std::sync::OnceLock;

    const NOTE_MAX: u64 = 4096;
    const SCAN_MAX: usize = 2048;
    static WRITER: OnceLock<Writer> = OnceLock::new();

    fn writer() -> Writer {
        *WRITER.get_or_init(|| Writer { pid: std::process::id(), started: SystemTime::now() })
    }

    fn note_file(owner: u64, job: u64) -> String { format!("recovery-{owner}-{job}.json") }

    fn note_job(owner: u64, name: &str) -> Option<u64> {
        let prefix = format!("recovery-{owner}-");
        let job = name.strip_prefix(&prefix)?.strip_suffix(".json")?.parse().ok()?;
        (job > 0 && name == note_file(owner, job)).then_some(job)
    }

    // Run only inside the existing one-shot authorized save publication, after
    // decoded output and fsync. The additional journal is small and no-clobber.
    // If this advisory journal cannot be written, the legacy save may still
    // succeed; never claim an interruption review without the durable note.
    pub(super) fn persist_note(root: &Path, stage: &Path, stamp: TrimSourceStamp, target: &Path,
        scope: &RecordingScope, job: u64, duration_ms: u64) -> io::Result<()> {
        let deny = || io::Error::from(io::ErrorKind::InvalidData);
        let root_id = publication_root(root).map_err(io::Error::other)?.device_inode;
        let relative = stage.strip_prefix(root).map_err(|_| deny())?;
        let mut parts = relative.iter();
        let work = parts.next().and_then(|s| s.to_str()).ok_or_else(deny)?;
        let stage_name = parts.next().and_then(|s| s.to_str()).ok_or_else(deny)?;
        if parts.next().is_some() || target.parent() != Some(root) { return Err(deny()); }
        let destination = target.file_name().and_then(|s| s.to_str()).ok_or_else(deny)?;
        let note = Note {
            version: 1, writer: writer(), root_id, scope: scope.clone(), job, duration_ms,
            work: work.into(), stage: stage_name.into(), destination: destination.into(), stamp,
        };
        if !note.binds(root_id, scope.account, job)
            || object_evidence(stage, stamp) != FileEvidence::Exact
        { return Err(deny()); }

        let dir = published_asset_dir(root, true)?;
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        let payload = serde_json::to_vec(&note).map_err(io::Error::other)?;
        if payload.len() as u64 > NOTE_MAX { return Err(deny()); }
        temp.write_all(&payload)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(dir.join(note_file(scope.account, job))).map_err(|e| e.error)?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    fn read_note(dir: &File, name: &str) -> Option<Note> {
        use std::os::fd::{AsRawFd, FromRawFd};
        let name = std::ffi::CString::new(name).ok()?;
        // Single ASCII journal component under the already verified 0700 dir.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 { return None; }
        // SAFETY: openat returned a unique live fd owned by this worker.
        let f = unsafe { File::from_raw_fd(fd) };
        let meta = f.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o077 != 0 || meta.len() == 0 || meta.len() > NOTE_MAX
        { return None; }
        let mut bytes = Vec::new();
        f.take(NOTE_MAX + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= NOTE_MAX).then(|| serde_json::from_slice(&bytes).ok()).flatten()
    }

    fn object_evidence(path: &Path, stamp: TrimSourceStamp) -> FileEvidence {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return FileEvidence::Missing,
            Err(_) => return FileEvidence::Other,
        };
        if !metadata.is_file() || metadata.file_type().is_symlink()
            || metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0
            || metadata.len() != stamp.len || metadata.modified().ok() != Some(stamp.modified)
            || (metadata.dev(), metadata.ino()) != (stamp.unix.0, stamp.unix.1)
        { return FileEvidence::Other; }
        if (metadata.ctime(), metadata.ctime_nsec()) == (stamp.unix.2, stamp.unix.3) {
            FileEvidence::Exact
        } else {
            // Linking alters ctime. This is only eligible for re-verification;
            // a same-size file is never certified for actual restoration.
            FileEvidence::SameLink
        }
    }

    pub(super) fn preview(root: &Path, owner: u64, current: impl Fn() -> bool) -> io::Result<RecordingRecoveryPreview> {
        let stop = || io::Error::from(io::ErrorKind::Interrupted);
        if owner == 0 || !current() { return Err(stop()); }
        if !existing_recording_directory(root)? { return Ok(RecordingRecoveryPreview::default()); }
        let original = publication_root(root).map_err(io::Error::other)?;
        let dir = match published_asset_dir(root, false) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RecordingRecoveryPreview::default()),
            Err(e) => return Err(e),
        };
        let identity = fs::symlink_metadata(&dir)?;
        let descriptor = OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&dir)?;
        let descriptor_meta = descriptor.metadata()?;
        if !descriptor_meta.is_dir() || descriptor_meta.mode() & 0o077 != 0
            || descriptor_meta.uid() != unsafe { libc::geteuid() }
            || (descriptor_meta.dev(), descriptor_meta.ino()) != (identity.dev(), identity.ino())
        { return Err(io::ErrorKind::PermissionDenied.into()); }

        let mut result = RecordingRecoveryPreview::default();
        let still_here = || current() && publication_root(root).ok().as_ref() == Some(&original)
            && fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()
                && (m.dev(),m.ino()) == (identity.dev(),identity.ino()));
        for (n, entry) in fs::read_dir(&dir)?.enumerate() {
            if !still_here() { return Err(stop()); }
            if n >= SCAN_MAX { result.incomplete = true; break; }
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue; };
            let Some(job) = note_job(owner, name) else { continue; }; // don't open a foreign receipt
            let Some(note) = read_note(&descriptor, name)
                .filter(|note| note.binds(original.device_inode, owner, job)) else {
                result.unavailable += 1;
                continue;
            };
            if note.writer == writer() { continue; } // not a cold interruption
            if !still_here() { return Err(stop()); }

            let target = root.join(&note.destination);
            let index_path = dir.join(format!("{owner}-{job}.json"));
            let index = match fs::symlink_metadata(&index_path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => IndexEvidence::Missing,
                Ok(m) if m.is_file() && !m.file_type().is_symlink()
                    && read_published_asset_with(root, owner, job, &|p| p == index_path.as_path() || p == target.as_path())
                        .is_some_and(|receipt| receipt.scope == note.scope
                            && receipt.duration_ms == note.duration_ms
                            && receipt.stamp.same_file(note.stamp) && receipt.stamp.len == note.stamp.len
                            && receipt.stamp.modified == note.stamp.modified) => IndexEvidence::Exact,
                _ => IndexEvidence::Other,
            };
            if index == IndexEvidence::Exact { continue; }
            let work = root.join(&note.work);
            let stage = match fs::symlink_metadata(&work) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => FileEvidence::Missing,
                Ok(m) if m.is_dir() && !m.file_type().is_symlink()
                    && m.mode() & 0o077 == 0 && m.uid() == unsafe { libc::geteuid() }
                    => object_evidence(&work.join(&note.stage), note.stamp),
                _ => FileEvidence::Other,
            };
            match classify(stage, object_evidence(&target,note.stamp), index) {
                Candidate::AlreadySaved => {}
                Candidate::Review => result.add_review(&note),
                Candidate::Unavailable => result.unavailable += 1,
            }
        }
        if !still_here() { return Err(stop()); }
        Ok(result)
    }
}

#[cfg(target_os = "linux")]
pub(super) fn persist_note(root: &std::path::Path, stage: &std::path::Path, stamp: TrimSourceStamp,
    target: &std::path::Path, scope: &RecordingScope, job: u64, duration_ms: u64) -> std::io::Result<()> {
    local::persist_note(root, stage, stamp, target, scope, job, duration_ms)
}

#[cfg(target_os = "linux")]
pub(super) fn preview(root: &std::path::Path, owner: u64, current: impl Fn() -> bool)
    -> std::io::Result<RecordingRecoveryPreview> {
    local::preview(root, owner, current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Note {
        Note {
            version: 1, writer: Writer { pid: 11, started: SystemTime::UNIX_EPOCH },
            root_id: (11,22), scope: RecordingScope {
                account: 1, app_id: 17, session: 9, output: "synthetic".into(),
            },
            job: 5, duration_ms: 311, work: ".replay-Ab127".into(), stage: "tail.mp4".into(),
            destination: "aurora_replay_17_10_0.mp4".into(),
            stamp: TrimSourceStamp {
                len: 88, modified: SystemTime::UNIX_EPOCH,
                #[cfg(unix)] unix: (11,33,44,0),
            },
        }
    }

    #[test]
    fn w52_rec_recovery_note_binds_original_root_owner_job_and_worker_path() {
        let good = note();
        assert!(good.binds((11,22),1,5));
        for (root,owner,job) in [((11,23),1,5),((11,22),2,5),((11,22),1,6)] {
            assert!(!good.binds(root,owner,job));
        }
        for bad in ["aurora_replay_18_10_0.mp4", "aurora_replay_17_10_0.mp4/other", "../a.mp4"] {
            let invalid = Note { destination: bad.into(), ..note() };
            assert!(!invalid.binds((11,22),1,5));
        }
        for bad in [".replay-../other", ".capture-X", ".replay-", ".replay-a\\x"] {
            let invalid = Note { work: bad.into(), ..note() };
            assert!(!invalid.binds((11,22),1,5));
        }
        assert!(!Note { duration_ms: 30_001, ..note() }.binds((11,22),1,5));
        assert!(!Note { version: 2, ..note() }.binds((11,22),1,5));
    }

    #[test]
    fn w52_rec_recovery_cold_cases_distinguish_unlinked_verified_indexed_and_replaced() {
        use Candidate::{AlreadySaved, Review, Unavailable};
        use FileEvidence::{Exact, Missing, Other, SameLink};
        assert_eq!(classify(Missing,Missing,IndexEvidence::Missing),Unavailable); // no verified file
        assert_eq!(classify(Exact,Missing,IndexEvidence::Missing),Review); // fsync before link
        assert_eq!(classify(SameLink,SameLink,IndexEvidence::Missing),Review); // linked before cleanup
        assert_eq!(classify(Missing,SameLink,IndexEvidence::Missing),Review); // linked before index
        assert_eq!(classify(Missing,SameLink,IndexEvidence::Exact),AlreadySaved);
        assert_eq!(classify(Other,SameLink,IndexEvidence::Missing),Unavailable); // replaced stage
        assert_eq!(classify(Exact,Other,IndexEvidence::Missing),Unavailable); // occupied destination
        assert_eq!(classify(Missing,SameLink,IndexEvidence::Other),Unavailable); // bad manifest
        assert_eq!(classify(SameLink,Missing,IndexEvidence::Missing),Unavailable); // modified stage
        let mut summary = RecordingRecoveryPreview::default();
        for job in [3,9,2,8,7,11] {
            summary.add_review(&Note { job, ..note() });
        }
        assert_eq!(summary.review, 6);
        assert_eq!(summary.details.map(|entry| entry.map(|detail| detail.job)),
            [Some(11), Some(9), Some(8), Some(7)]);
    }
}
