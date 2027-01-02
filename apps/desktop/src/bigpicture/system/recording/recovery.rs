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

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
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

    // Cold previews may recognize an interrupted prior writer's journal.
    // A live save's terminal cleanup must not retire that earlier evidence
    // if the process-local admission id happens to collide after restart.
    fn retirement_allowed(&self, root: (u64, u64), owner: u64, job: u64,
        current: Writer) -> std::io::Result<bool>
    {
        if !self.binds(root, owner, job) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(self.writer == current)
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
    fn add_review(&mut self, note: &Note) -> Option<usize> {
        self.review += 1;
        let i = self.details.iter().position(|detail| detail.is_none_or(|d| d.job < note.job))?;
        let last = self.details.len() - 1;
        self.details.copy_within(i..last, i + 1);
        self.details[i] = Some(RecordingRecoveryDetail {
            job: note.job, duration_ms: note.duration_ms, bytes: note.stamp.len,
        });
        Some(i)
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

    pub(super) fn retire_note(root: &Path, owner: u64, job: u64) -> io::Result<bool> {
        use std::os::fd::{AsRawFd, FromRawFd};
        if owner == 0 || job == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if !existing_recording_directory(root)? {
            return Ok(false);
        }
        let original = publication_root(root).map_err(io::Error::other)?;
        let dir = match published_asset_dir(root, false) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let identity = fs::symlink_metadata(&dir)?;
        let descriptor = OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&dir)?;
        let descriptor_meta = descriptor.metadata()?;
        let euid = unsafe { libc::geteuid() };
        if !descriptor_meta.is_dir() || descriptor_meta.mode() & 0o077 != 0
            || descriptor_meta.uid() != euid
            || (descriptor_meta.dev(), descriptor_meta.ino()) != (identity.dev(), identity.ino())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let name = note_file(owner, job);
        if note_job(owner, &name) != Some(job) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let c_name = std::ffi::CString::new(name.as_str()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // Never follow symlinks or remove non-journal / foreign files.
        let fd = unsafe {
            libc::openat(
                descriptor.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::NotFound { Ok(false) } else { Err(err) };
        }
        // SAFETY: openat returned a unique live fd owned by this call.
        let file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != euid
            || meta.mode() & 0o077 != 0 || meta.len() == 0 || meta.len() > NOTE_MAX
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut bytes = Vec::new();
        file.take(NOTE_MAX + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > NOTE_MAX {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let note: Note = serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        if !note.retirement_allowed(original.device_inode, owner, job, writer())? {
            // A current publication can succeed despite a no-clobber failure
            // writing its advisory note. Do not remove a previous writer's
            // cold journal just because the root/owner/job name is the same.
            return Ok(false);
        }
        let still_same = publication_root(root).ok().as_ref() == Some(&original)
            && fs::symlink_metadata(&dir).is_ok_and(|m| {
                m.is_dir() && !m.file_type().is_symlink()
                    && m.uid() == euid && m.mode() & 0o077 == 0
                    && (m.dev(), m.ino()) == (identity.dev(), identity.ino())
            });
        if !still_same {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // SAFETY: descriptor is a verified O_DIRECTORY fd and c_name is a single ASCII journal name.
        if unsafe { libc::unlinkat(descriptor.as_raw_fd(), c_name.as_ptr(), 0) } < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::NotFound { Ok(false) } else { Err(err) };
        }
        descriptor.sync_all()?;
        Ok(true)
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

    type DirectoryStamp = (u64,u64,i64,i64,i64,i64);
    pub(super) type Names = Box<dyn Iterator<Item=io::Result<std::ffi::OsString>> + Send>;

    fn directory_stamp(m: &fs::Metadata) -> Option<DirectoryStamp> {
        (m.is_dir() && !m.file_type().is_symlink() && m.mode() & 0o077 == 0
            && m.uid() == unsafe { libc::geteuid() })
            .then_some((m.dev(),m.ino(),m.ctime(),m.ctime_nsec(),m.mtime(),m.mtime_nsec()))
    }

    /// A read-only, one-visit continuation. Neither media nor foreign notes
    /// are opened by enumeration. Keep the original directory handle/cursor.
    pub(crate) struct ColdScan {
        root: std::path::PathBuf,
        original: super::super::RecordingPublicationRoot,
        dir: std::path::PathBuf,
        identity: DirectoryStamp,
        descriptor: File,
        owner: u64,
        entries: Names,
        result: RecordingRecoveryPreview,
        // Retain the original evidence for visible rows only, not an
        // unbounded catalogue of notes or media. Indices mirror details.
        review_notes: [Option<Note>; 4],
    }

    impl ColdScan {
        fn open(root: &Path, owner: u64, current: &impl Fn() -> bool) -> io::Result<Option<Self>> {
            Self::open_with(root, owner, current, |fd| {
                use std::os::fd::AsRawFd;
                // Enumerate the exact verified directory, even if its pathname
                // races. Path/volume identity is still checked before each read.
                let entries = fs::read_dir(format!("/proc/self/fd/{}",fd.as_raw_fd()))?;
                Ok(Box::new(entries.map(|entry|entry.map(|entry|entry.file_name()))))
            })
        }

        pub(super) fn open_with(root: &Path, owner: u64, current: &impl Fn() -> bool,
            names: impl FnOnce(&File)->io::Result<Names>) -> io::Result<Option<Self>> {
            if owner == 0 || !current() { return Err(io::ErrorKind::Interrupted.into()); }
            if !existing_recording_directory(root)? { return Ok(None); }
            let original = publication_root(root).map_err(io::Error::other)?;
            let dir = match published_asset_dir(root, false) {
                Ok(dir) => dir,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            let identity = directory_stamp(&fs::symlink_metadata(&dir)?)
                .ok_or(io::ErrorKind::PermissionDenied)?;
            let descriptor = OpenOptions::new().read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&dir)?;
            if directory_stamp(&descriptor.metadata()?) != Some(identity) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let entries = names(&descriptor)?;
            let scan = Self { root:root.to_owned(), original, dir, identity, descriptor,
                owner, entries, result:RecordingRecoveryPreview { incomplete: true, ..Default::default() },
                review_notes: [const { None }; 4] };
            if !scan.still_here(current) { return Err(io::ErrorKind::Interrupted.into()); }
            Ok(Some(scan))
        }

        fn directory_still_here(&self, current: &impl Fn()->bool) -> bool {
            current() && publication_root(&self.root).ok().as_ref() == Some(&self.original)
                && fs::symlink_metadata(&self.dir).ok().as_ref().and_then(directory_stamp) == Some(self.identity)
        }

        fn stage_evidence(&self, note: &Note) -> FileEvidence {
            let work = self.root.join(&note.work);
            match fs::symlink_metadata(&work) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => FileEvidence::Missing,
                Ok(m) if m.is_dir() && !m.file_type().is_symlink()
                    && m.mode() & 0o077 == 0 && m.uid() == unsafe { libc::geteuid() }
                    => object_evidence(&work.join(&note.stage), note.stamp),
                _ => FileEvidence::Other,
            }
        }

        pub(in crate::bigpicture::system::recording) fn still_here(&self, current: &impl Fn()->bool) -> bool {
            // A staged object can be lost or replaced inside its worker
            // directory without changing the journal directory's identity.
            // Retire the whole snapshot before publishing mixed progress;
            // no same-name substitute inherits an old row.
            self.directory_still_here(current)
                && self.review_notes.iter().flatten().all(|note| {
                    // Directory identity does not witness in-place journal writes.
                    // Re-read only the four retained private records before exposing
                    // them: a torn/replaced journal is no longer the original review.
                    if read_note(&self.descriptor, &note_file(self.owner, note.job))
                        .as_ref() != Some(note) {
                        return false;
                    }
                    let target = self.root.join(&note.destination);
                    classify(self.stage_evidence(note), object_evidence(&target, note.stamp),
                        IndexEvidence::Missing) == Candidate::Review
                })
                && self.directory_still_here(current)
        }

        pub(super) fn step(&mut self, current: &impl Fn()->bool, more: &impl Fn()->bool)
            -> io::Result<RecordingRecoveryPreview> {
            let stop = || io::Error::from(io::ErrorKind::Interrupted);
            if !self.still_here(current) { return Err(stop()); }
            // EOF is terminal for this cursor. A completed retained check is
            // an identity witness, not a new scan; only a fresh Check opens a
            // new cursor. A zero-budget repeat must not turn EOF back into a
            // partial or re-consume any entry.
            if !self.result.incomplete { return Ok(self.result); }
            for _ in 0..SCAN_MAX {
                if !self.directory_still_here(current) { return Err(stop()); }
                if !more() { break; }
                let Some(name) = self.entries.next() else { self.result.incomplete = false; break; };
                let name = name?;
                let Some(name) = name.to_str() else { continue; };
                let Some(job) = note_job(self.owner, name) else { continue; }; // don't open a foreign receipt
                let Some(note) = read_note(&self.descriptor, name)
                    .filter(|note| note.binds(self.original.device_inode, self.owner, job)) else {
                    self.result.unavailable += 1;
                    continue;
                };
                if note.writer == writer() { continue; } // not a cold interruption
                if !self.directory_still_here(current) { return Err(stop()); }

                let target = self.root.join(&note.destination);
                let index_path = self.dir.join(format!("{}-{job}.json", self.owner));
                let index = match fs::symlink_metadata(&index_path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => IndexEvidence::Missing,
                    Ok(m) if m.is_file() && !m.file_type().is_symlink()
                        && read_published_asset_with(&self.root, self.owner, job, &|p| p == index_path.as_path() || p == target.as_path())
                            .is_some_and(|receipt| receipt.scope == note.scope
                                && receipt.duration_ms == note.duration_ms
                                && receipt.stamp.same_file(note.stamp) && receipt.stamp.len == note.stamp.len
                                && receipt.stamp.modified == note.stamp.modified) => IndexEvidence::Exact,
                    _ => IndexEvidence::Other,
                };
                if index == IndexEvidence::Exact { continue; }
                match classify(self.stage_evidence(&note), object_evidence(&target,note.stamp), index) {
                    Candidate::AlreadySaved => {}
                    Candidate::Review => {
                        if let Some(i) = self.result.add_review(&note) {
                            self.review_notes[i..].rotate_right(1);
                            self.review_notes[i] = Some(note);
                        }
                    }
                    Candidate::Unavailable => self.result.unavailable += 1,
                }
            }
            if !self.still_here(current) { return Err(stop()); }
            Ok(self.result)
        }
    }

    pub(super) fn preview_step(root: &Path, owner: u64, cursor: &mut Option<ColdScan>,
        current: impl Fn()->bool, more: impl Fn()->bool) -> io::Result<RecordingRecoveryPreview> {
        if owner == 0 || !current() { *cursor = None; return Err(io::ErrorKind::Interrupted.into()); }
        if cursor.as_ref().is_some_and(|scan| scan.root.as_path() != root || scan.owner != owner) {
            *cursor = None; return Err(io::ErrorKind::Interrupted.into());
        }
        if cursor.is_none() { *cursor = ColdScan::open(root,owner,&current)?; }
        let Some(scan) = cursor.as_mut() else {
            return if current() { Ok(RecordingRecoveryPreview::default()) } else { Err(io::ErrorKind::Interrupted.into()) };
        };
        let outcome = scan.step(&current, &more);
        // Keep an EOF cursor only as an identity witness while its result
        // is visibly retained. A fresh Check creates a separate cursor.
        if outcome.as_ref().is_err() { *cursor = None; }
        outcome
    }
}

#[cfg(target_os = "linux")]
pub(super) fn persist_note(root: &std::path::Path, stage: &std::path::Path, stamp: TrimSourceStamp,
    target: &std::path::Path, scope: &RecordingScope, job: u64, duration_ms: u64) -> std::io::Result<()> {
    local::persist_note(root, stage, stamp, target, scope, job, duration_ms)
}

#[cfg(target_os = "linux")]
pub(super) fn retire_note(root: &std::path::Path, owner: u64, job: u64) -> std::io::Result<bool> {
    local::retire_note(root, owner, job)
}

#[cfg(target_os = "linux")]
pub(super) use local::ColdScan;

#[cfg(target_os = "linux")]
pub(super) fn preview_step(root: &std::path::Path, owner: u64, cursor: &mut Option<ColdScan>,
    current: impl Fn()->bool, more: impl Fn()->bool) -> std::io::Result<RecordingRecoveryPreview> {
    local::preview_step(root,owner,cursor,current,more)
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn preview(root: &std::path::Path, owner: u64, current: impl Fn() -> bool)
    -> std::io::Result<RecordingRecoveryPreview> {
    preview_step(root, owner, &mut None, current, || true)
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
        for (job, slot) in [(3, 0), (9, 0), (2, 2), (8, 1), (7, 2), (11, 0)] {
            assert_eq!(summary.add_review(&Note { job, ..note() }), Some(slot));
        }
        assert_eq!(summary.review, 6);
        assert_eq!(summary.details.map(|entry| entry.map(|detail| detail.job)),
            [Some(11), Some(9), Some(8), Some(7)]);

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
            let scope = RecordingScope {
                account: 1,
                app_id: 17,
                session: 9,
                output: "synthetic".into(),
            };
            let permit = super::super::PublicationPermit::new();

            // 1. Committed & read-back clip retires its journal; deleting the
            // published clip later leaves preview=(0, 0) instead of a ghost.
            let work = root.join(".replay-Ab127");
            std::fs::create_dir(&work).unwrap();
            std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
            let stage = work.join("tail.mp4");
            std::fs::write(&stage, b"synthetic committed clip").unwrap();
            std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o600)).unwrap();
            let stamp = TrimSourceStamp::read(&stage).unwrap();
            let target = root.join("aurora_replay_17_10_0.mp4");
            let clip = super::super::publish_finished_clip(
                root, &stage, stamp, &target, 12_000, &scope, 5, &permit,
            ).unwrap();
            let (saved, duration, recovery) = super::super::checked_saved_result(clip, Some(&scope), 5);
            assert_eq!(saved, Ok(Some(target.clone())));
            assert_eq!(duration, Some(12_000));
            assert_eq!(recovery, None);
            let note_committed = root.join(".assets-v1").join("recovery-1-5.json");
            let manifest_committed = root.join(".assets-v1").join("1-5.json");
            assert!(!note_committed.exists(), "committed save must retire its recovery journal");
            assert!(target.exists() && manifest_committed.exists());
            std::fs::remove_file(&target).unwrap();
            std::fs::remove_file(&manifest_committed).unwrap();
            assert_eq!(preview(root, 1, || true).unwrap(), RecordingRecoveryPreview::default());

            // 2. Pre-link failure retires its newly written journal and leaves
            // existing media untouched with preview=(0, 0).
            let work2 = root.join(".replay-Cd348");
            std::fs::create_dir(&work2).unwrap();
            std::fs::set_permissions(&work2, std::fs::Permissions::from_mode(0o700)).unwrap();
            let stage2 = work2.join("tail.mp4");
            std::fs::write(&stage2, b"synthetic prelink candidate").unwrap();
            std::fs::set_permissions(&stage2, std::fs::Permissions::from_mode(0o600)).unwrap();
            let stamp2 = TrimSourceStamp::read(&stage2).unwrap();
            let occupied = root.join("aurora_replay_17_10_1.mp4");
            std::fs::write(&occupied, b"existing-media-untouched").unwrap();
            let err = super::super::publish_finished_clip(
                root, &stage2, stamp2, &occupied, 12_000, &scope, 6, &permit,
            ).unwrap_err();
            assert_eq!(err, "Could not publish clip without overwriting media");
            assert!(!root.join(".assets-v1").join("recovery-1-6.json").exists());
            assert_eq!(std::fs::read(&occupied).unwrap(), b"existing-media-untouched");
            assert_eq!(preview(root, 1, || true).unwrap(), RecordingRecoveryPreview::default());

            // 3. Linked-without-index crash retains the journal; a cold preview
            // reports review=1, unavailable=0 without mutating disk state.
            let work3 = root.join(".replay-Ef569");
            std::fs::create_dir(&work3).unwrap();
            std::fs::set_permissions(&work3, std::fs::Permissions::from_mode(0o700)).unwrap();
            let stage3 = work3.join("tail.mp4");
            std::fs::write(&stage3, b"synthetic unindexed crash clip").unwrap();
            std::fs::set_permissions(&stage3, std::fs::Permissions::from_mode(0o600)).unwrap();
            let stamp3 = TrimSourceStamp::read(&stage3).unwrap();
            let linked = root.join("aurora_replay_17_10_2.mp4");
            persist_note(root, &stage3, stamp3, &linked, &scope, 7, 12_000).unwrap();
            std::fs::hard_link(&stage3, &linked).unwrap();
            std::fs::remove_file(&stage3).unwrap();
            let crash_note_path = root.join(".assets-v1").join("recovery-1-7.json");
            let mut cold_note: Note = serde_json::from_slice(&std::fs::read(&crash_note_path).unwrap()).unwrap();
            cold_note.writer = Writer {
                pid: std::process::id().wrapping_add(1).max(1),
                started: SystemTime::UNIX_EPOCH,
            };
            std::fs::write(&crash_note_path, serde_json::to_vec(&cold_note).unwrap()).unwrap();
            std::fs::set_permissions(&crash_note_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let cold = preview(root, 1, || true).unwrap();
            assert_eq!((cold.review, cold.unavailable, cold.incomplete), (1, 0, false));
            assert_eq!(cold.details[0].map(|d| (d.duration_ms, d.bytes)), Some((12_000, stamp3.len)));
            assert!(crash_note_path.exists(), "preview must remain strictly read-only");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w53_cold_recovery_progress_crosses_non_note_entries_without_rebinding() {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;
        use std::io;
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let work = root.join(".replay-Ab127");
        fs::create_dir(&work).unwrap();
        fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
        let stage = work.join("tail.mp4");
        fs::write(&stage, b"synthetic cold tail only").unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o600)).unwrap();
        let stamp = TrimSourceStamp::read(&stage).unwrap();
        let scope = note().scope;
        let target = root.join("aurora_replay_17_10_0.mp4");
        persist_note(root,&stage,stamp,&target,&scope,7,12_000).unwrap();
        let assets = root.join(".assets-v1");
        let journal = assets.join("recovery-1-7.json");
        let mut cold: Note = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
        cold.writer = Writer { pid:std::process::id().wrapping_add(1).max(1), started:SystemTime::UNIX_EPOCH };
        fs::write(&journal,serde_json::to_vec(&cold).unwrap()).unwrap();
        fs::set_permissions(&journal,fs::Permissions::from_mode(0o600)).unwrap();

        // Deterministic read_dir order: the named ordinary manifests aren't
        // journal inputs. Inject only their names; the only real recovery
        // metadata is the actual synthetic journal above.
        let names = || (1..=2049).map(|n| Ok(OsString::from(format!("1-{n}.json"))))
            .chain([Ok(OsString::from("recovery-99-7.json")),Ok(OsString::from("recovery-1-7.json"))]);
        let make = || local::ColdScan::open_with(root,1,&||true,
            |_|Ok(Box::new(names()))).unwrap().unwrap();

        let mut first = Some(make());
        let partial = preview_step(root,1,&mut first,||true,||true).unwrap();
        assert_eq!((partial.incomplete,partial.review,partial.unavailable),(true,0,0));
        assert_eq!(partial.details,[None;4]);
        let next = preview_step(root,1,&mut first,||true,||true).unwrap();
        assert_eq!((next.incomplete,next.review,next.unavailable),(false,1,0));
        assert_eq!(next.details[0].map(|d|(d.duration_ms,d.bytes)),Some((12_000,stamp.len)));
        assert!(first.as_ref().unwrap().still_here(&||true)); // EOF identity for a visible snapshot
        // A repeated retained EOF check with no remaining work budget cannot
        // turn a complete, verified review back into an incomplete search.
        assert_eq!(preview_step(root,1,&mut first,||true,||false).unwrap(),next);
        assert_eq!(preview_step(root,1,&mut first,||true,||true).unwrap(),next);

        drop(first.take());
        assert!(journal.exists() && stage.exists() && !target.exists());

        let mut revoked = Some(make());
        assert!(preview_step(root,1,&mut revoked,||true,||false).unwrap().incomplete);
        assert_eq!(preview_step(root,1,&mut revoked,||false,||true).unwrap_err().kind(),io::ErrorKind::Interrupted);
        assert!(revoked.is_none());
        let mut wrong_owner = Some(make());
        assert_eq!(preview_step(root,2,&mut wrong_owner,||true,||true).unwrap_err().kind(),io::ErrorKind::Interrupted);
        assert!(wrong_owner.is_none());
        let other = tempfile::tempdir().unwrap();
        let mut wrong_root = Some(make());
        assert_eq!(preview_step(other.path(),1,&mut wrong_root,||true,||true).unwrap_err().kind(),io::ErrorKind::Interrupted);
        assert!(wrong_root.is_none());

        let mut replaced = Some(make());
        assert!(preview_step(root,1,&mut replaced,||true,||true).unwrap().incomplete);
        fs::rename(&assets,root.join(".old-assets-fixture")).unwrap();
        fs::create_dir(&assets).unwrap();
        fs::set_permissions(&assets,fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(preview_step(root,1,&mut replaced,||true,||true).unwrap_err().kind(),io::ErrorKind::Interrupted);
        assert!(replaced.is_none());
        assert!(root.join(".old-assets-fixture/recovery-1-7.json").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m42b_cold_recovery_keeps_mixed_progress_and_reclassifies_late_receipt() {
        use super::super::{RecordingAssetContainer, RecordingAssetReceipt};
        use std::cell::Cell;
        use std::ffi::OsString;
        use std::fs::{self, File, FileTimes, OpenOptions};
        use std::io::{self, Write};
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::path::Path;
        use std::time::Duration;

        fn private_file(path: &Path) -> File {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap()
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let assets = root.join(".assets-v1");
        let fixture_time = SystemTime::UNIX_EPOCH + Duration::from_secs(123_456);
        let scope = note().scope;
        let owner = scope.account;
        let journal = |job: u64| assets.join(format!("recovery-{owner}-{job}.json"));
        let staged = |job: u64, duration_ms, destination: &Path| {
            let work = root.join(format!(".replay-{job}"));
            fs::create_dir(&work).unwrap();
            fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
            let stage = work.join("tail.mp4");
            let file = private_file(&stage);
            file.set_len(88).unwrap();
            file.set_times(FileTimes::new().set_modified(fixture_time))
                .unwrap();
            let stamp = TrimSourceStamp::read(&stage).unwrap();
            persist_note(root, &stage, stamp, destination, &scope, job, duration_ms).unwrap();
            let path = journal(job);
            let mut cold: Note = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            cold.writer = note().writer;
            fs::write(&path, serde_json::to_vec(&cold).unwrap()).unwrap();
            (stage, stamp)
        };

        let completed = root.join("aurora_replay_17_10_11.mp4");
        let (completed_stage, _) = staged(11, 1_100, &completed);
        fs::hard_link(&completed_stage, &completed).unwrap();
        private_file(&journal(13))
            .write_all(br#"{"version":1,"writer":"#)
            .unwrap();
        let review_target = root.join("aurora_replay_17_10_17.mp4");
        let (review_stage, _) = staged(17, 1_700, &review_target);
        let shared_name = root.join("aurora_replay_17_10_19.mp4");
        let (old_stage, old_stamp) = staged(19, 1_900, &shared_name);
        let (new_stage, new_stamp) = staged(23, 2_300, &shared_name);
        fs::hard_link(&new_stage, &shared_name).unwrap();
        let shared_stamp = TrimSourceStamp::read(&shared_name).unwrap();
        assert_eq!((shared_stamp.len, shared_stamp.modified), (old_stamp.len, old_stamp.modified));
        assert!(!shared_stamp.same_file(old_stamp));
        assert!(shared_stamp.same_file(new_stamp));

        // Freeze the prior directory mtime well away from now so publishing
        // the late receipt invalidates the cursor even on coarse clocks.
        File::open(&assets)
            .unwrap()
            .set_times(FileTimes::new().set_modified(fixture_time))
            .unwrap();

        // Only iteration order is injected. All reads retain the production
        // directory witness, file metadata, JSON parsing and receipt checks.
        let open = || {
            Some(
                local::ColdScan::open_with(root, owner, &|| true, |_| {
                    Ok(Box::new([11_u64, 13, 17, 19, 23].into_iter().map(move |job| {
                        Ok(OsString::from(format!("recovery-{owner}-{job}.json")))
                    })))
                })
                .unwrap()
                .unwrap(),
            )
        };
        let witness = |scan: RecordingRecoveryPreview| {
            (
                scan.review,
                scan.unavailable,
                scan.incomplete,
                scan.details.map(|d| d.map(|r| (r.job, r.duration_ms, r.bytes))),
            )
        };
        let mut cursor = open();
        let budget = Cell::new(0);
        let partial = preview_step(root, owner, &mut cursor, || true, || {
            let used = budget.get();
            budget.set(used + 1);
            used < 2
        })
        .unwrap();
        assert_eq!(
            witness(partial),
            (1, 1, true, [Some((11, 1_100, 88)), None, None, None])
        );
        let resumed = preview_step(root, owner, &mut cursor, || true, || true).unwrap();
        assert_eq!(
            witness(resumed),
            (3, 2, false, [Some((23, 2_300, 88)), Some((17, 1_700, 88)), Some((11, 1_100, 88)), None])
        );

        let completed_stamp = TrimSourceStamp::read(&completed).unwrap();
        let receipt = RecordingAssetReceipt {
            scope,
            job_id: 11,
            path: completed.clone(),
            duration_ms: 1_100,
            container: RecordingAssetContainer::Mp4,
            // The cold reader verifies receipt shape and metadata only.
            sha256: "0".repeat(64),
            stamp: completed_stamp,
        };
        let receipt_path = assets.join(format!("{owner}-11.json"));
        serde_json::to_writer(private_file(&receipt_path), &receipt).unwrap();

        // Do not publish old accumulated reviews after an index finishes.
        assert_eq!(
            preview_step(root, owner, &mut cursor, || true, || true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(cursor.is_none());
        let refreshed = preview_step(root, owner, &mut open(), || true, || true).unwrap();
        assert_eq!(
            witness(refreshed),
            (2, 2, false, [Some((23, 2_300, 88)), Some((17, 1_700, 88)), None, None])
        );

        assert_eq!(TrimSourceStamp::read(&completed).unwrap(), completed_stamp);
        assert_eq!(TrimSourceStamp::read(&shared_name).unwrap(), shared_stamp);
        assert!(completed_stage.exists() && review_stage.exists() && old_stage.exists() && new_stage.exists());
        assert!(!review_target.exists());
        assert!([11, 13, 17, 19, 23].into_iter().all(|job| journal(job).exists()));
        assert!(receipt_path.exists());

        // Revisit with a partial snapshot containing job 17. Swap just
        // its staged object inside the same private work directory. None
        // of the journal names, root entries or the later job 23 change.
        let mut cursor = open();
        let budget = Cell::new(0);
        let first = preview_step(root, owner, &mut cursor, || true, || {
            let used = budget.get();
            budget.set(used + 1);
            used < 3
        })
        .unwrap();
        assert_eq!(
            witness(first),
            (1, 1, true, [Some((17, 1_700, 88)), None, None, None])
        );
        let original_stage = TrimSourceStamp::read(&review_stage).unwrap();
        let held = review_stage.with_file_name("held-fixture.mp4");
        fs::rename(&review_stage, &held).unwrap();
        let substitute = private_file(&review_stage);
        substitute.set_len(original_stage.len).unwrap();
        substitute.set_times(FileTimes::new().set_modified(fixture_time)).unwrap();
        drop(substitute);
        let replacement = TrimSourceStamp::read(&review_stage).unwrap();
        assert_eq!((replacement.len, replacement.modified), (original_stage.len, original_stage.modified));
        assert!(!replacement.same_file(original_stage));
        assert!(!cursor.as_ref().unwrap().still_here(&|| true),
            "retained partial review still points at an artifact that no longer exists at its original path");
        assert_eq!(
            preview_step(root, owner, &mut cursor, || true, || true).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(cursor.is_none());

        // Separate directory-iterator read failure, after an actual valid
        // row. A successor cannot turn that failed prior scan into success.
        let mut failed = local::ColdScan::open_with(root, owner, &|| true, |_| {
            Ok(Box::new([
                Ok(OsString::from(format!("recovery-{owner}-23.json"))),
                Err(io::ErrorKind::PermissionDenied.into()),
                Ok(OsString::from(format!("recovery-{owner}-17.json"))),
            ].into_iter()))
        })
        .unwrap();
        let budget = Cell::new(0);
        let before_failure = preview_step(root, owner, &mut failed, || true, || {
            let used = budget.get();
            budget.set(used + 1);
            used == 0
        })
        .unwrap();
        assert_eq!(
            witness(before_failure),
            (1, 0, true, [Some((23, 2_300, 88)), None, None, None])
        );
        assert_eq!(
            preview_step(root, owner, &mut failed, || true, || true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(failed.is_none());

        // Back revokes this visit; a new acquisition is a real rescan from
        // the original directory. The valid successor alone stays visible.
        let mut returning = open();
        assert!(preview_step(root, owner, &mut returning, || true, || false).unwrap().incomplete);
        assert_eq!(
            preview_step(root, owner, &mut returning, || false, || true).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert!(returning.is_none());
        let rescanned = preview_step(root, owner, &mut returning, || true, || true).unwrap();
        assert_eq!(
            witness(rescanned),
            (1, 3, false, [Some((23, 2_300, 88)), None, None, None])
        );
        assert_eq!(TrimSourceStamp::read(&shared_name).unwrap(), shared_stamp);
        assert_eq!(TrimSourceStamp::read(&review_stage).unwrap(), replacement);
        assert!(held.exists() && !review_target.exists());
    }

    #[test]
    fn m28o_recovery_note_and_classify_never_overwrite_existing_media_or_cross_wire_stages() {
        use Candidate::Unavailable;
        use FileEvidence::{Exact, Missing, Other, SameLink};

        let manual_mp4 = Note {
            duration_ms: 45_000,
            work: ".capture-export-Ab12".into(),
            stage: "remux.mp4".into(),
            destination: "aurora_clip_17_10_0.mp4".into(),
            ..note()
        };
        assert!(manual_mp4.binds((11, 22), 1, 5));

        let manual_mkv = Note {
            duration_ms: 45_000,
            work: ".capture-Cd34".into(),
            stage: "capture.mkv".into(),
            destination: "aurora_clip_17_10_0.mkv".into(),
            ..note()
        };
        assert!(manual_mkv.binds((11, 22), 1, 5));

        // Cross-wired stage/work/destination pairs must never bind.
        for bad in [
            Note { work: ".capture-Ab12".into(), ..manual_mp4 },
            Note { destination: "aurora_replay_17_10_0.mp4".into(), ..manual_mkv },
            Note { stage: "capture.mkv".into(), ..note() },
            Note { destination: "aurora_clip_17_10_0.mp4".into(), ..note() },
        ] {
            assert!(!bad.binds((11, 22), 1, 5));
        }

        // An occupied destination or conflicting manifest is never eligible for
        // restoration or treated as already saved, regardless of stage state.
        for stage in [Missing, Exact, SameLink, Other] {
            assert_eq!(classify(stage, Other, IndexEvidence::Missing), Unavailable);
            for target in [Missing, Exact, SameLink, Other] {
                assert_eq!(classify(stage, target, IndexEvidence::Other), Unavailable);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m28o_persist_note_is_noclobber_and_keeps_original_journal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let work = root.join(".replay-Ab127");
        std::fs::create_dir(&work).unwrap();
        std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o700)).unwrap();
        let stage = work.join("tail.mp4");
        std::fs::write(&stage, b"synthetic staged bytes").unwrap();
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o600)).unwrap();
        let stamp = TrimSourceStamp::read(&stage).unwrap();
        let target = root.join("aurora_replay_17_10_0.mp4");
        let scope = RecordingScope {
            account: 1,
            app_id: 17,
            session: 9,
            output: "synthetic".into(),
        };
        persist_note(root, &stage, stamp, &target, &scope, 5, 12_000).unwrap();
        let note_path = root.join(".assets-v1").join("recovery-1-5.json");
        let original = std::fs::read(&note_path).unwrap();
        // A second journal for the same owner/job must never clobber the first.
        let other_target = root.join("aurora_replay_17_10_1.mp4");
        assert!(persist_note(root, &stage, stamp, &other_target, &scope, 5, 9_000).is_err());
        assert_eq!(std::fs::read(&note_path).unwrap(), original);

        // Retiring validates owner/job, never deletes manifests or media, and refuses symlinks.
        let main_manifest = root.join(".assets-v1").join("1-5.json");
        std::fs::write(&main_manifest, b"{\"synthetic\":\"manifest\"}").unwrap();
        std::fs::set_permissions(&main_manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(retire_note(root, 0, 5).is_err());
        assert!(retire_note(root, 1, 0).is_err());
        assert_eq!(retire_note(root, 2, 5).unwrap(), false);
        assert!(note_path.exists());
        assert_eq!(retire_note(root, 1, 5).unwrap(), true);
        assert!(!note_path.exists());
        assert_eq!(retire_note(root, 1, 5).unwrap(), false);
        assert!(main_manifest.exists() && stage.exists());

        let symlink_note = root.join(".assets-v1").join("recovery-1-9.json");
        std::os::unix::fs::symlink(&stage, &symlink_note).unwrap();
        assert!(retire_note(root, 1, 9).is_err());
        assert!(std::fs::symlink_metadata(&symlink_note).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&stage).unwrap(), b"synthetic staged bytes");
    }

    #[test]
    fn m51a_cold_previous_writer_is_reviewable_but_not_live_cleanup() {
        let previous = note();
        let current = Writer { pid: previous.writer.pid, started: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1) };
        assert!(previous.binds((11,22),1,5), "cold journal retains valid structural evidence");
        assert_eq!(previous.retirement_allowed((11,22),1,5,current).unwrap(), false,
            "recycled same pid and owner/job cannot retire cold evidence");
        let other = Writer { pid: current.pid+1, ..current };
        assert_eq!(previous.retirement_allowed((11,22),1,5,other).unwrap(), false);
        assert_eq!(previous.retirement_allowed((11,22),1,5,previous.writer).unwrap(), true);
        assert_eq!(previous.retirement_allowed((11,22),1,6,previous.writer).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData);
        assert_eq!(classify(FileEvidence::Exact,FileEvidence::Missing,IndexEvidence::Missing), Candidate::Review);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m51a_new_writer_cleanup_leaves_conflicting_cold_note_and_stage_intact() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::set_permissions(root,std::fs::Permissions::from_mode(0o700)).unwrap();
        let work = root.join(".replay-Ab127");
        std::fs::create_dir(&work).unwrap();
        std::fs::set_permissions(&work,std::fs::Permissions::from_mode(0o700)).unwrap();
        let stage = work.join("tail.mp4");
        std::fs::write(&stage,b"synthetic interrupted fragment").unwrap();
        std::fs::set_permissions(&stage,std::fs::Permissions::from_mode(0o600)).unwrap();
        let stamp=TrimSourceStamp::read(&stage).unwrap();
        let target=root.join("aurora_replay_17_10_0.mp4");
        let owner=note().scope;
        persist_note(root,&stage,stamp,&target,&owner,5,12_000).unwrap();
        let journal=root.join(".assets-v1/recovery-1-5.json");
        let mut cold: Note=serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        // Simulate process restart / repeated wall-clock ID, including pid reuse.
        cold.writer.started=if cold.writer.started==SystemTime::UNIX_EPOCH {
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1)
        } else {SystemTime::UNIX_EPOCH};
        let bytes=serde_json::to_vec(&cold).unwrap();
        std::fs::write(&journal,&bytes).unwrap();
        assert!(persist_note(root,&stage,stamp,&target,&owner,5,12_000).is_err());
        assert!(!retire_note(root,owner.account,5).unwrap());
        assert_eq!(std::fs::read(&journal).unwrap(),bytes);
        assert_eq!(TrimSourceStamp::read(&stage).unwrap(),stamp);
        assert!(!target.exists());
        assert_eq!(preview(root,1,||true).unwrap().review,1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn m52b_retained_review_never_outlives_in_place_journal_change() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let owner = note().scope;
        let mut paths = Vec::new();
        // Short manual and full replay are distinct legitimate, verified stage witnesses.
        for (job, work, stage, name, duration) in [
            (5, ".capture-Manual", "capture.mkv", "aurora_clip_17_10_5.mkv", 1),
            (6, ".replay-Replay", "tail.mp4", "aurora_replay_17_10_6.mp4", 30_000),
        ] {
            let work = root.join(work);
            fs::create_dir(&work).unwrap();
            fs::set_permissions(&work, fs::Permissions::from_mode(0o700)).unwrap();
            let stage = work.join(stage);
            fs::write(&stage, b"synthetic stage metadata witness").unwrap();
            fs::set_permissions(&stage, fs::Permissions::from_mode(0o600)).unwrap();
            let stamp = TrimSourceStamp::read(&stage).unwrap();
            let target = root.join(name);
            persist_note(root, &stage, stamp, &target, &owner, job, duration).unwrap();
            let journal = root.join(format!(".assets-v1/recovery-{}-{job}.json", owner.account));
            let mut saved: Note = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
            saved.writer = note().writer;
            let bytes = serde_json::to_vec(&saved).unwrap();
            fs::write(&journal, &bytes).unwrap();
            let linked = job == 6;
            if linked { fs::hard_link(&stage, &target).unwrap(); }
            let retained_stamp = TrimSourceStamp::read(&stage).unwrap();
            paths.push((journal, bytes, stage, retained_stamp, target, linked));
        }
        let mut cursor = None;
        let p = preview_step(root, owner.account, &mut cursor, || true, || true).unwrap();
        assert_eq!((p.review, p.unavailable, p.incomplete), (2, 0, false));
        assert_eq!(p.details[0].unwrap().duration_ms, 30_000);
        assert_eq!(p.details[1].unwrap().duration_ms, 1);
        // Recheck unchanged originals: inert previews cannot retire good evidence.
        assert_eq!(preview_step(root, owner.account, &mut cursor, || true, || true).unwrap(), p);
        // A damaged journal tail written into the SAME existing file does not
        // change its directory identity, nor the previously verified stage.
        let mut file = fs::OpenOptions::new().append(true).open(&paths[0].0).unwrap();
        file.write_all(b"!torn-tail").unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_eq!(preview_step(root, owner.account, &mut cursor, || true, || true)
            .unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert!(cursor.is_none());
        let p = preview_step(root, owner.account, &mut cursor, || true, || true).unwrap();
        assert_eq!((p.review, p.unavailable), (1, 1));
        // Same-name valid JSON modified in-place is also not the old receipt.
        let mut superseded: Note = serde_json::from_slice(&paths[1].1).unwrap();
        superseded.duration_ms = 29_999;
        fs::write(&paths[1].0, serde_json::to_vec(&superseded).unwrap()).unwrap();
        assert_eq!(preview_step(root, owner.account, &mut cursor, || true, || true)
            .unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert!(cursor.is_none());
        let p = preview_step(root, owner.account, &mut cursor, || true, || true).unwrap();
        assert_eq!((p.review, p.unavailable), (1, 1));
        assert_eq!(p.details[0].unwrap().duration_ms, 29_999);
        assert_eq!(preview_step(root, owner.account, &mut cursor, || false, || true)
            .unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        assert!(cursor.is_none());
        assert!(super::super::owned_recording_assets(root, owner.account).is_empty(),
            "linked but unindexed synthetic fragment is never a media-library asset");
        for (_, _, stage, stamp, target, linked) in paths {
            assert_eq!(TrimSourceStamp::read(&stage).unwrap(), stamp);
            assert_eq!(target.exists(), linked);
            if linked { assert_eq!(fs::read(&target).unwrap(), fs::read(&stage).unwrap()); }
        }
    }
    #[test]
    fn m52h_same_directory_recycled_job_and_writer_cannot_retire_new_or_certify_unclosed() {
        let previous=note();
        let current=Note {
            writer:Writer {started:previous.writer.started+std::time::Duration::from_secs(1),..previous.writer},
            scope:RecordingScope {session:previous.scope.session+1,..previous.scope.clone()},
            stamp:TrimSourceStamp {len:previous.stamp.len+1,..previous.stamp},
            ..note()
        };
        let root=(11,22);
        assert!(previous.binds(root,1,5)&&current.binds(root,1,5));
        assert!(!current.retirement_allowed(root,1,5,previous.writer).unwrap(),
            "late earlier writer receipt must not retire the newer journal");
        assert!(!previous.retirement_allowed(root,1,5,current.writer).unwrap(),
            "new writer must not retire cold evidence with recycled id");
        assert!(current.retirement_allowed(root,1,5,current.writer).unwrap());
        assert!(current.retirement_allowed((11,23),1,5,current.writer).is_err());
        assert!(current.retirement_allowed(root,1,6,current.writer).is_err());
        assert!(!Note{duration_ms:30_001,..note()}.binds(root,1,5));
        assert!(!Note{stamp:TrimSourceStamp{len:0,..note().stamp},..note()}.binds(root,1,5));
        // An advisory note with a syntactically valid duration cannot make
        // absent/unsealed/replaced output available. Verified staged bytes
        // are review evidence only; the exact index is a separate proof.
        assert_eq!(classify(FileEvidence::Missing,FileEvidence::Missing,IndexEvidence::Missing),Candidate::Unavailable);
        assert_eq!(classify(FileEvidence::Other,FileEvidence::Missing,IndexEvidence::Missing),Candidate::Unavailable);
        assert_eq!(classify(FileEvidence::Exact,FileEvidence::Missing,IndexEvidence::Missing),Candidate::Review);
        assert_eq!(classify(FileEvidence::Exact,FileEvidence::Other,IndexEvidence::Missing),Candidate::Unavailable);
        assert_eq!(classify(FileEvidence::Exact,FileEvidence::Exact,IndexEvidence::Exact),Candidate::AlreadySaved);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn m54s_cold_empty_live_and_lost_fragment_do_not_inherit_a_review() {
        use std::ffi::OsString;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::set_permissions(root,fs::Permissions::from_mode(0o700)).unwrap();
        let owner = note().scope;
        let work = root.join(".replay-Active");
        fs::create_dir(&work).unwrap();
        fs::set_permissions(&work,fs::Permissions::from_mode(0o700)).unwrap();
        let stage = work.join("tail.mp4");
        fs::write(&stage,b"synthetic unfinished save fixture").unwrap();
        fs::set_permissions(&stage,fs::Permissions::from_mode(0o600)).unwrap();
        let stamp = TrimSourceStamp::read(&stage).unwrap();
        let target = root.join("aurora_replay_17_10_1.mp4");
        persist_note(root,&stage,stamp,&target,&owner,5,1_000).unwrap();
        let journal = root.join(".assets-v1/recovery-1-5.json");
        let bytes = fs::read(&journal).unwrap();
        let open = || local::ColdScan::open_with(root,1,&||true, |_| Ok(Box::new(
            [Ok(OsString::from("recovery-1-5.json"))].into_iter()
        ))).unwrap();
        let mut cursor = open();
        let partial = preview_step(root,1,&mut cursor,||true,||false).unwrap();
        assert!(partial.incomplete && partial.review == 0 && partial.unavailable == 0);
        let complete = preview_step(root,1,&mut cursor,||true,||true).unwrap();
        assert_eq!(complete,RecordingRecoveryPreview::default(), "current writer is not a cold interruption");
        assert_eq!(preview_step(root,1,&mut cursor,||true,||false).unwrap(),complete);
        assert_eq!(fs::read(&journal).unwrap(),bytes);
        drop(cursor);
        // Simulate only a prior process's journal, then loss of its staged
        // bytes. A fresh visit must say unavailable rather than empty/review.
        let mut cold: Note = serde_json::from_slice(&bytes).unwrap();
        cold.writer.started += std::time::Duration::from_secs(1);
        fs::write(&journal,serde_json::to_vec(&cold).unwrap()).unwrap();
        fs::remove_file(&stage).unwrap();
        let mut cursor = open();
        let lost = preview_step(root,1,&mut cursor,||true,||true).unwrap();
        assert_eq!((lost.review,lost.unavailable,lost.incomplete),(0,1,false));
        assert_eq!(lost.details,[None;4]);
        assert_eq!(preview_step(root,1,&mut cursor,||true,||false).unwrap(),lost);
        assert!(journal.exists() && !target.exists());
        assert!(super::super::owned_recording_assets(root,1).is_empty());
    }

}
