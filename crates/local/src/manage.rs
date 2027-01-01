//! Managing installed games: installed depots / DLC, file verification, uninstall.
//!
//! Verification uses the depot manifests Steam keeps in `<steam>/depotcache`
//! (`<depot>_<manifest>.manifest`). Each lists every file with its size and
//! SHA-1, so we can check an install without any network access.

use model::{AppId, InstallState, InstalledGame};
use prost::Message;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A depot listed under `InstalledDepots` in an app manifest.
#[derive(Debug, Clone)]
pub struct InstalledDepot {
    pub depot: u32,
    pub manifest: u64,
    pub size: u64,
    /// Set when the depot belongs to a DLC.
    pub dlc_app: Option<AppId>,
}

fn manifest_file(game: &InstalledGame) -> PathBuf {
    game.library.join("steamapps").join(format!("appmanifest_{}.acf", game.app_id))
}

pub fn installed_depots(game: &InstalledGame) -> Vec<InstalledDepot> {
    let Ok(text) = fs::read_to_string(manifest_file(game)) else { return Vec::new() };
    let Ok(doc) = vdf::parse(&text) else { return Vec::new() };
    let Some(depots) = doc.path(&["AppState", "InstalledDepots"]) else { return Vec::new() };
    depots
        .iter()
        .filter_map(|(id, v)| {
            let o = v.as_obj()?;
            Some(InstalledDepot {
                depot: id.parse().ok()?,
                manifest: o.u64("manifest")?,
                size: o.u64("size").unwrap_or(0),
                dlc_app: o.u64("dlcappid").map(|v| v as AppId),
            })
        })
        .collect()
}

/// DLC app ids that have content installed for this game.
pub fn installed_dlc(game: &InstalledGame) -> Vec<AppId> {
    let mut v: Vec<AppId> = installed_depots(game).into_iter().filter_map(|d| d.dlc_app).collect();
    v.sort();
    v.dedup();
    v
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha1: Vec<u8>,
}

// SteamPipe uses a 20-byte all-zero sentinel for a zero-length regular file.
// Some legacy/synthetic manifests instead encode SHA-1 of the empty stream.
const ZERO_SHA1: [u8; 20] = [0; 20];
const EMPTY_SHA1: [u8; 20] = [
    0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55,
    0xbf, 0xef, 0x95, 0x60, 0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09,
];

fn valid_file_digest(size: u64, expected: &[u8]) -> bool {
    if expected.len() != 20 {
        return false;
    }
    if size == 0 {
        expected == ZERO_SHA1.as_slice() || expected == EMPTY_SHA1.as_slice()
    } else {
        expected != ZERO_SHA1.as_slice()
    }
}

/// Called only after the regular-file length check and successful exact EOF
/// from verify_stream. The sentinel never substitutes for the actual digest.
fn file_digest_matches(size: u64, expected: &[u8], actual: &[u8; 20]) -> bool {
    valid_file_digest(size, expected)
        && if size == 0 {
            actual == &EMPTY_SHA1
        } else {
            actual.as_slice() == expected
        }
}

const PAYLOAD_MAGIC: u32 = 0x71F6_17D0;
const METADATA_MAGIC: u32 = 0x1F48_12BE;
const SIGNATURE_MAGIC: u32 = 0x1B81_B817;
const END_MAGIC: u32 = 0x32C4_15AB;

/// Parse a depot manifest. Returns `None` if filenames are encrypted
/// (Steam stores those decrypted, so this is rare).
pub fn read_manifest(data: &[u8]) -> Result<Option<Vec<FileEntry>>, String> {
    read_manifest_for(data, None)
}

fn read_manifest_for(data: &[u8], expected: Option<(u32, u64)>) -> Result<Option<Vec<FileEntry>>, String> {
    let mut identity = None;
    let mut pos = 0;
    let mut payload = None;
    let mut encrypted = false;
    let u32_at = |p: usize| data.get(p..p + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    while let Some(magic) = u32_at(pos) {
        pos += 4;
        if magic == END_MAGIC {
            break;
        }
        let len = u32_at(pos).ok_or("truncated manifest")? as usize;
        pos += 4;
        let body = data.get(pos..pos + len).ok_or("truncated manifest section")?;
        pos += len;
        match magic {
            PAYLOAD_MAGIC => {
                if payload.is_some() {
                    return Err("Depot manifest contains more than one file list".into());
                }
                payload = Some(proto::ContentManifestPayload::decode(body).map_err(|e| e.to_string())?);
            }
            METADATA_MAGIC => {
                let meta = proto::ContentManifestMetadata::decode(body).map_err(|e| e.to_string())?;
                if identity.replace((meta.depot_id(), meta.gid_manifest())).is_some() {
                    return Err("Depot manifest identity mismatch".into());
                }
                encrypted = meta.filenames_encrypted();
            }
            SIGNATURE_MAGIC => {}
            other => return Err(format!("unknown manifest section {other:#x}")),
        }
    }
    if let Some((depot, gid)) = expected {
        if depot == 0 || gid == 0 || identity != expected {
            return Err("Depot manifest identity mismatch".into());
        }
    }
    if encrypted {
        return Ok(None);
    }
    let payload = payload.ok_or("manifest has no file list")?;
    const DIRECTORY: u32 = 64;
    const SYMLINK: u32 = 0x200;
    let mut files = Vec::new();
    for mapping in payload.mappings {
        // Preserve the existing directory/link-target handling. The sentinel
        // is defined only for an explicitly zero-length regular file.
        if mapping.flags() & DIRECTORY != 0 || !mapping.linktarget().is_empty() {
            continue;
        }
        let size = mapping.size();
        if size == 0
            && (mapping.size != Some(0) || !mapping.chunks.is_empty() || mapping.flags() & SYMLINK != 0)
        {
            return Err("Invalid zero-length regular file in depot manifest".into());
        }
        if !valid_file_digest(size, mapping.sha_content()) {
            return Err("Invalid file digest in depot manifest".into());
        }
        files.push(FileEntry {
            path: mapping.filename().replace('\\', "/"),
            size,
            sha1: mapping.sha_content().to_vec(),
        });
    }
    Ok(Some(files))
}

/// Shared progress for a running storage operation.
#[derive(Debug, Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub cancel: AtomicBool,
    /// Only the original Move worker and its scoped Stop command change this.
    move_phase: std::sync::atomic::AtomicU8,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let total = self.total_bytes.load(Ordering::Relaxed).max(1);
        self.done_bytes.load(Ordering::Relaxed) as f32 / total as f32
    }
}

/// A Move's phase is authoritative; byte counts alone do not prove completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MovePhase {
    Preparing,
    Copying,
    Publishing,
    CopiedSourceRetained,
    Committing,
    StopRequested,
    Cancelled,
    CancelledSourceRetained,
    Completed,
    Failed,
}

impl MovePhase {
    fn read(value: u8) -> Self {
        match value {
            x if x == Self::Preparing as u8 => Self::Preparing,
            x if x == Self::Copying as u8 => Self::Copying,
            x if x == Self::Publishing as u8 => Self::Publishing,
            x if x == Self::CopiedSourceRetained as u8 => Self::CopiedSourceRetained,
            x if x == Self::Committing as u8 => Self::Committing,
            x if x == Self::StopRequested as u8 => Self::StopRequested,
            x if x == Self::Cancelled as u8 => Self::Cancelled,
            x if x == Self::CancelledSourceRetained as u8 => Self::CancelledSourceRetained,
            x if x == Self::Completed as u8 => Self::Completed,
            _ => Self::Failed,
        }
    }

    pub fn can_cancel(self) -> bool {
        matches!(self, Self::Preparing | Self::Copying | Self::CopiedSourceRetained)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Cancelled | Self::CancelledSourceRetained | Self::Completed | Self::Failed)
    }

    pub fn from_result(result: &Result<MoveReport, String>) -> Self {
        match result {
            Ok(_) => Self::Completed,
            Err(error) if error == MOVE_CANCELLED_UNPUBLISHED => Self::Cancelled,
            Err(error) if error == MOVE_COPY_CANCELLED => Self::CancelledSourceRetained,
            Err(_) => Self::Failed,
        }
    }
}

impl Progress {
    pub fn move_phase(&self) -> MovePhase {
        MovePhase::read(self.move_phase.load(Ordering::Acquire))
    }

    /// Call only on the original Progress after the actor verifies the job ticket.
    /// Competes atomically with publication, commit, and terminal state.
    pub fn request_move_cancel(&self) -> bool {
        let accepted = self.move_phase.fetch_update(Ordering::AcqRel, Ordering::Acquire, |phase| {
            MovePhase::read(phase).can_cancel().then_some(MovePhase::StopRequested as u8)
        }).is_ok();
        if accepted {
            // Existing copy loops observe this bit. The CAS above, not this bit,
            // arbitrates the race with publication and committing.
            self.cancel.store(true, Ordering::Relaxed);
        }
        accepted
    }

    fn move_cancelled(&self) -> bool {
        self.move_phase() == MovePhase::StopRequested || self.cancel.load(Ordering::Relaxed)
    }

    fn enter_move_phase(&self, phase: MovePhase) -> bool {
        !self.cancel.load(Ordering::Relaxed)
            && self.move_phase.fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                let current = MovePhase::read(value);
                (!current.is_terminal() && current != MovePhase::StopRequested).then_some(phase as u8)
            }).is_ok()
    }

    #[must_use]
    fn finish_move(&self, result: Result<MoveReport, String>) -> Result<MoveReport, String> {
        self.move_phase.store(MovePhase::from_result(&result) as u8, Ordering::Release);
        result
    }
}

#[cfg(test)]
mod move_stop_phase_tests {
    use super::*;

    #[test]
    fn only_the_current_prepublication_or_verified_copy_can_accept_a_stop() {
        let p = Progress::default();
        assert!(p.enter_move_phase(MovePhase::Copying));
        p.done_bytes.store(100, Ordering::Relaxed);
        p.total_bytes.store(100, Ordering::Relaxed);
        assert!(!p.move_phase().is_terminal());
        assert!(p.request_move_cancel());
        assert!(!p.request_move_cancel());
        assert!(!p.enter_move_phase(MovePhase::Publishing));
        assert!(p.move_cancelled());
        let _ = p.finish_move(Err(MOVE_CANCELLED_UNPUBLISHED.into()));
        assert_eq!(p.move_phase(), MovePhase::Cancelled);
        assert!(!p.request_move_cancel());
    }

    #[test]
    fn publish_and_irreversible_commit_refuse_stop_without_latching_it() {
        let p = Progress::default();
        assert!(p.enter_move_phase(MovePhase::Publishing));
        assert!(!p.request_move_cancel());
        assert!(p.enter_move_phase(MovePhase::CopiedSourceRetained));
        assert!(p.enter_move_phase(MovePhase::Committing));
        assert!(!p.request_move_cancel());
        assert!(!p.move_cancelled());
    }

    #[test]
    fn retained_source_and_source_anomaly_have_distinct_terminal_states() {
        let p = Progress::default();
        assert!(p.enter_move_phase(MovePhase::CopiedSourceRetained));
        assert!(p.request_move_cancel());
        assert!(!p.enter_move_phase(MovePhase::Committing));
        let _ = p.finish_move(Err(MOVE_COPY_CANCELLED.into()));
        assert_eq!(p.move_phase(), MovePhase::CancelledSourceRetained);
        let failed = Progress::default();
        assert!(failed.request_move_cancel());
        let _ = failed.finish_move(Err(MOVE_CHANGED.into()));
        assert_eq!(failed.move_phase(), MovePhase::Failed);
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyReport {
    pub files: usize,
    pub ok: usize,
    pub missing: Vec<String>,
    pub corrupt: Vec<String>,
    /// Depots whose manifest isn't on disk (needs the downloader to fetch it).
    pub unchecked_depots: Vec<u32>,
    pub cancelled: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) source: Option<(crate::odin_storage::LibraryId, PathBuf, Option<u64>)>,
}

/// A read-only, user-reviewable description. Even an explicitly confirmed
/// plan is NOT a broad download or a credential for writing existing files.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedRepairPlan<V> {
    owner: u64, app: AppId, library: PathBuf, dir: PathBuf,
    updated: Option<u64>, volume: V, witness: Option<[(u64,u64,i64,i64); 2]>,
    entries: Vec<(String, RepairFileState)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairFileState { Missing, DamagedKeepOriginal, Protected }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl<V: PartialEq> ScopedRepairPlan<V> {
    fn from_audit(owner: u64, game: &InstalledGame, volume: V, report: &VerifyReport) -> Option<Self> {
        if owner == 0 || game.app_id == 0 || !game.library.is_absolute() || !matches!(game.state, InstallState::Installed | InstallState::UpdateRequired)
            || game.library.components().any(|part|matches!(part,Component::ParentDir))
            || game.install_dir.parent() != Some(game.library.join("steamapps/common").as_path())
            || !game.install_dir.file_name()?.to_str().is_some_and(crate::is_valid_folder_name) { return None; }
        let paths = crate::odin_verify::repair_files(report)?;
        if paths.is_empty() { return None; }
        let missing = report.missing.iter().map(|v| v.replace('\\', "/")).collect::<HashSet<_>>();
        let entries = paths.into_iter().map(|path| {
            let state = if crate::storage_ops::protected_repair_path(&path) { RepairFileState::Protected }
                else if missing.contains(&path) { RepairFileState::Missing }
                else { RepairFileState::DamagedKeepOriginal };
            (path, state)
        }).collect();
        Some(Self { owner, app: game.app_id, library: game.library.clone(), dir: game.install_dir.clone(),
            updated: game.last_updated, volume, witness: None, entries })
    }

    pub fn files(&self) -> &[(String, RepairFileState)] { &self.entries }
    pub fn matches_copy(&self, owner: u64, game: &InstalledGame, volume: &V) -> bool {
        self.owner == owner && self.app == game.app_id && self.library == game.library
            && self.dir == game.install_dir && self.updated == game.last_updated && &self.volume == volume
    }
    /// Cancel is the default. A fresh second audit must agree on every name,
    /// classification, selected volume, account and installed build marker.
    pub fn explicitly_confirmed(&self, yes: bool, fresh: &Self) -> bool { yes && self == fresh }
}

impl VerifyReport {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub fn applies_to(&self, game: &InstalledGame) -> bool {
        self.source.as_ref().is_some_and(|(id, dir, updated)| {
            dir == &game.install_dir && *updated == game.last_updated
                && crate::odin_storage::scanned_library(&game.library).as_ref() == Ok(id)
        })
    }

    pub fn healthy(&self) -> bool {
        !self.cancelled
            && self.files > 0
            && self.ok == self.files
            && self.unchecked_depots.is_empty()
            && self.missing.is_empty()
            && self.corrupt.is_empty()
    }
}

fn verify_stream(
    mut reader: impl Read,
    mut bytes: u64,
    buf: &mut [u8],
    progress: &Progress,
    mut digest: impl FnMut(&[u8]),
) -> bool {
    // A zero-sized read buffer cannot establish EOF.
    if buf.is_empty() {
        return false;
    }
    while !progress.cancel.load(Ordering::Relaxed) {
        let n = match reader.read(buf) {
            Ok(0) => return bytes == 0 && !progress.cancel.load(Ordering::Relaxed),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };
        let Some(remaining) = bytes.checked_sub(n as u64) else {
            return false;
        };
        bytes = remaining;
        digest(&buf[..n]);
        progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    false
}
#[test]
fn incomplete_stream_never_counts_as_verified() {
    struct Fault;
    impl Read for Fault {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::Other.into())
        }
    }
    let p = Progress::default();
    let mut buf = [0; 2];
    let stream = &b"abc"[..];
    assert!(verify_stream(stream, 3, &mut buf, &p, |_| {}));
    assert!(verify_stream(&b""[..], 0, &mut buf, &p, |_| {}));
    assert!(!verify_stream(&b"x"[..], 0, &mut buf, &p, |_| {}));
    assert!(!verify_stream(Fault, 0, &mut buf, &p, |_| {}));
    assert!(!verify_stream(&b"x"[..], 0, &mut [], &p, |_| {}));
    assert!(!verify_stream(stream, 2, &mut buf, &p, |_| {}));
    assert!(!verify_stream(stream, 4, &mut buf, &p, |_| {}));
    assert!(!verify_stream(stream.chain(Fault), 3, &mut buf, &p, |_| {}));
    assert!(!verify_stream(stream, 3, &mut buf, &p, |_| p
        .cancel
        .store(true, Ordering::Relaxed)));
}

#[test]
fn w112_zero_byte_digest_requires_exact_empty_content() {
    let empty_sha: [u8; 20] = Sha1::digest(b"").into();
    let nonempty_sha: [u8; 20] = Sha1::digest(b"x").into();
    assert_eq!(empty_sha, EMPTY_SHA1);
    for expected in [ZERO_SHA1, EMPTY_SHA1] {
        assert!(file_digest_matches(0, &expected, &empty_sha));
        assert!(!file_digest_matches(0, &expected, &nonempty_sha));
        assert!(!file_digest_matches(0, &expected, &ZERO_SHA1));
        let mut buf = [0; 1];
        let mut h = Sha1::new();
        assert!(verify_stream(&b""[..], 0, &mut buf, &Progress::default(), |part| h.update(part)));
        assert!(file_digest_matches(0, &expected, &h.finalize().into()));
        assert!(!verify_stream(&b"x"[..], 0, &mut buf, &Progress::default(), |_| {}));
    }
    for bad in [&[][..], &[0; 19], &[0; 21], &[0x11; 20]] {
        assert!(!file_digest_matches(0, bad, &empty_sha));
    }
    assert!(!file_digest_matches(1, &ZERO_SHA1, &nonempty_sha));
    assert!(!file_digest_matches(1, &ZERO_SHA1, &ZERO_SHA1));
    assert!(!file_digest_matches(1, &EMPTY_SHA1, &nonempty_sha));
    assert!(file_digest_matches(1, &nonempty_sha, &nonempty_sha));
    assert!(!file_digest_matches(1, &nonempty_sha, &empty_sha));
    let cancelled = Progress::default();
    cancelled.cancel.store(true, Ordering::Relaxed);
    assert!(!verify_stream(&b""[..], 0, &mut [0; 1], &cancelled, |_| {}));
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn verify_selected(
    steam_root: &Path, game: &InstalledGame, progress: &Progress,
    selection: Result<crate::odin_storage::LibraryId, crate::odin_storage::StorageError>,
) -> VerifyReport {
    let Ok(id) = selection else { return VerifyReport::default() };
    let probe = || {
        let folder = game.install_dir.file_name()?.to_str()?;
        let lib = crate::odin_storage::recheck(&game.library, Some(&id)).ok()?;
        lib.check_game(folder, crate::odin_storage::GameTarget::Existing).ok()??;
        let (_, _, actual, _, _, bytes) = parse_and_validate_acf(&manifest_file(game), Some(game.app_id)).ok()?;
        (actual == folder && game.install_dir == game.library.join("steamapps/common").join(folder)).then_some(bytes)
    };
    let Some(before) = probe() else { return VerifyReport::default() };
    let mut result = verify(steam_root, game, progress);
    if !result.cancelled && probe().as_ref() != Some(&before) {
        return VerifyReport::default();
    }
    result.source = Some((id, game.install_dir.clone(), game.last_updated));
    result
}

/// Pins the selected directory and ACF while a read-only operation is in flight.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn repair_witness(game: &InstalledGame, selection: &crate::odin_storage::LibraryId)
    -> Result<(std::fs::File, std::fs::File, [(u64,u64,i64,i64); 2]), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let changed = || "The selected installation changed. Recheck storage.".to_string();
    let folder = game.install_dir.file_name().and_then(|v| v.to_str()).ok_or_else(changed)?;
    let pin = crate::odin_storage::recheck(&game.library, Some(selection)).map_err(|_| changed())?;
    if game.install_dir.parent() != Some(game.library.join("steamapps/common").as_path()) { return Err(changed()); }
    let dir = pin.check_game(folder, crate::odin_storage::GameTarget::Existing).map_err(|_| changed())?.ok_or_else(changed)?;
    let path = format!("/proc/self/fd/{}/appmanifest_{}.acf", pin.steamapps().as_raw_fd(), game.app_id);
    let file = fs::OpenOptions::new().read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(&path).map_err(|_| changed())?;
    let stat = |m: fs::Metadata| (m.dev(),m.ino(),m.ctime(),m.ctime_nsec());
    let m = file.metadata().map_err(|_| changed())?;
    if !m.is_file() || m.len() > 4*1024*1024 { return Err(changed()); }
    let stamp = [stat(dir.metadata().map_err(|_| changed())?),stat(m)];
    let mut text=String::new();
    (&file).take(4*1024*1024+1).read_to_string(&mut text).map_err(|_| changed())?;
    if text.len() > 4*1024*1024 { return Err(changed()); }
    let doc=vdf::parse(&text).map_err(|_| changed())?;
    let st=selected_app_state(&doc,game.app_id,folder).ok_or_else(changed)?;
    fn unique<'a>(obj:&'a vdf::Obj, key:&str)->Option<&'a vdf::Value> {
        let mut hits=obj.iter().filter(|(k,_)| k.eq_ignore_ascii_case(key));
        let (_,v)=hits.next()?; hits.next().is_none().then_some(v)
    }
    let updated=if st.get("LastUpdated").is_some() {
        Some(unique(st,"LastUpdated").and_then(|v|v.as_str()).and_then(|v|v.trim().parse::<u64>().ok()).filter(|v|*v>0).ok_or_else(changed)?)
    } else {None};
    if updated != game.last_updated {return Err(changed());}
    let deps=unique(st,"InstalledDepots").and_then(|v|v.as_obj()).ok_or_else(changed)?;
    let mut seen=HashSet::new();
    for (key, val) in deps.iter() {
        let id=key.parse::<u32>().map_err(|_|changed())?;
        if id==0 || !seen.insert(id) || val.as_obj().and_then(|v|unique(v,"manifest"))
            .and_then(|v|v.as_str()).and_then(|v|v.trim().parse::<u64>().ok()).is_none_or(|v|v==0) {return Err(changed());}
    }
    if seen.is_empty() || stat(fs::symlink_metadata(path).map_err(|_| changed())?)!=stamp[1] {return Err(changed());}
    Ok((dir,file,stamp))
}

/// Re-audit rather than borrowing app-only UI counts or selecting a new volume.
/// No transfer or writer is reachable from this entry point.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn audit_scoped_repair(owner:u64, root:&Path, game:&InstalledGame, volume:&crate::odin_storage::LibraryId,
    progress:&Progress) -> Result<ScopedRepairPlan<crate::odin_storage::LibraryId>, String> {
    let original=repair_witness(game,volume)?;
    let report=verify_selected(root,game,progress,Ok(volume.clone()));
    if !report.applies_to(game) || repair_witness(game,volume)?.2!=original.2 {
        return Err("The selected installation changed. Recheck storage.".into());
    }
    let mut plan=ScopedRepairPlan::from_audit(owner,game,volume.clone(),&report)
        .ok_or_else(|| "No complete repair file list is available.".to_string())?;
    plan.witness=Some(original.2);
    Ok(plan)
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum RetireStep { StageManifest, CheckGame, StageGame, CheckBoth, ReturnGame, ReturnManifest }

/// Retire exactly two names; rollback never replaces an existing path.
#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn retire_steps(mut op:impl FnMut(RetireStep)->Result<(),String>,recovery:&Path)->Result<(),String>{
    use RetireStep::*;
    op(StageManifest)?;
    let mut moved=false;
    let result=(||{op(CheckGame)?;op(StageGame)?;moved=true;op(CheckBoth)})();
    if let Err(e)=result{
        let a=!moved || op(ReturnGame).is_ok();
        let b=op(ReturnManifest).is_ok();
        if !a||!b{return Err(format!("{e} Recovery: {}",recovery.display()));}
        return Err(e);
    }
    Ok(())
}

/// A missing or unparsable sibling ACF cannot prove that the folder is exclusive.
#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn retirement_claims(apps:&Path,app:AppId,folder:&str)->Result<(),String>{
    use std::os::unix::fs::OpenOptionsExt;
    let unsafe_copy=||"Cannot verify exclusive ownership of the selected installation.".to_string();
    let own=format!("appmanifest_{app}.acf");
    for entry in fs::read_dir(apps).map_err(|_|unsafe_copy())? {
        let entry=entry.map_err(|_|unsafe_copy())?;let name=entry.file_name();
        let name=name.to_str().ok_or_else(unsafe_copy)?;let lower=name.to_ascii_lowercase();
        let Some(id)=lower.strip_prefix("appmanifest_").and_then(|s|s.strip_suffix(".acf"))else{continue};
        if name==own{continue;}
        let id=id.parse::<AppId>().ok().filter(|id|*id!=0&&*id!=app).ok_or_else(unsafe_copy)?;
        let file=fs::OpenOptions::new().read(true)
            .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
            .open(entry.path()).map_err(|_|unsafe_copy())?;
        if !file.metadata().is_ok_and(|m|m.is_file()&&m.len()<=4*1024*1024){return Err(unsafe_copy());}
        let mut text=String::new();
        file.take(4*1024*1024+1).read_to_string(&mut text).map_err(|_|unsafe_copy())?;
        if text.len()>4*1024*1024{return Err(unsafe_copy());}
        let doc=vdf::parse(&text).map_err(|_|unsafe_copy())?;
        let other=doc.obj("AppState").and_then(|app|app.str("installdir")).ok_or_else(unsafe_copy)?;
        if selected_app_state(&doc,id,other).is_none() || other.eq_ignore_ascii_case(folder){return Err(unsafe_copy());}
    }
    Ok(())
}

/// The reviewed inode and mount are capabilities for precisely one visible copy.
/// Keep the original handles open through confirmation (inode numbers cannot be reused).
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub struct ReviewedRetirement {
    volume: crate::odin_storage::LibraryId, game: InstalledGame, stamps: [(u64,u64,i64,i64);2],
    _handles: (fs::File,fs::File),
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn review_retirement(game:&InstalledGame, volume:&crate::odin_storage::LibraryId)->Result<ReviewedRetirement,String>{
    if !matches!(game.state,InstallState::Installed|InstallState::UpdateRequired) || game.app_id==0 {
        return Err("The selected installation changed. Recheck storage.".into());
    }
    ensure_not_soundtrack(game,false,"uninstall")?;
    let (dir,acf,stamps)=repair_witness(game,volume)?;
    Ok(ReviewedRetirement{volume:volume.clone(),game:game.clone(),stamps,_handles:(dir,acf)})
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl ReviewedRetirement {
    /// No recursion, unlink, replacement or VDF write. Move both selected names
    /// into a new same-volume recovery folder, keeping even unrecognized saves.
    pub fn retain_and_unregister(self)->Result<PathBuf,String>{
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{DirBuilderExt,MetadataExt,OpenOptionsExt};
        let game=&self.game;
        let changed=|| "The selected installation changed. Recheck storage.".to_string();
        let pin=crate::odin_storage::recheck(&game.library,Some(&self.volume)).map_err(|_|changed())?;
        let apps=pin.steamapps();
        let common=pin.common().ok_or_else(changed)?;
        let fdpath=|f:&fs::File|PathBuf::from(format!("/proc/self/fd/{}",f.as_raw_fd()));
        let folder=game.install_dir.file_name().and_then(|v|v.to_str()).ok_or_else(changed)?;
        let manifest=format!("appmanifest_{}.acf",game.app_id);
        retirement_claims(&fdpath(apps),game.app_id,folder)?;
        let check=||->Result<(),String>{
            if repair_witness(game,&self.volume)?.2!=self.stamps {return Err(changed());}
            Ok(())
        };
        check()?;
        let nonce=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|changed())?.as_nanos();
        let saved=format!(".aurora-retained-{}-{}-{nonce}",game.app_id,std::process::id());
        let retained=self.volume.root().join("steamapps").join(&saved);
        let via_fd=fdpath(apps).join(&saved);
        // create_dir is exclusive. Never reuse or clean an existing name.
        fs::DirBuilder::new().mode(0o700).create(&via_fd).map_err(|e|e.to_string())?;
        let backup=fs::OpenOptions::new().read(true)
            .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::DIRECTORY).bits() as i32)
            .open(&via_fd).map_err(|e|e.to_string())?;
        let mv=|from:&fs::File,a:&str,to:&fs::File,b:&str|->std::io::Result<()> {
            // All directories are pinned; never replace a name on success or rollback.
            rustix::fs::renameat_with(from, a, to, b, rustix::fs::RenameFlags::NOREPLACE)
                .map_err(std::io::Error::from)
        };
        let correct=|dir:&fs::File,name:&str,i:usize|fs::symlink_metadata(fdpath(dir).join(name))
            .is_ok_and(|m|(m.dev(),m.ino())==(self.stamps[i].0,self.stamps[i].1));
        check()?;
        use RetireStep::*;
        retire_steps(|step|match step {
            StageManifest=>mv(apps,&manifest,&backup,"manifest.acf").map_err(|e|e.to_string()),
            CheckGame=>{
                if !correct(&backup,"manifest.acf",1)||!correct(common,folder,0){return Err(changed());}
                retirement_claims(&fdpath(apps),game.app_id,folder)
            }
            StageGame=>mv(common,folder,&backup,"game").map_err(|e|e.to_string()),
            CheckBoth=>{
                if !correct(&backup,"game",0)||!correct(&backup,"manifest.acf",1){return Err(changed());}
                let m=fs::symlink_metadata(&via_fd).map_err(|_|changed())?;
                let bm=backup.metadata().map_err(|_|changed())?;
                if (m.dev(),m.ino())!=(bm.dev(),bm.ino()){return Err(changed());}
                let left=crate::odin_storage::uninstall_residue_selected(&self.volume,game.app_id,&game.install_dir)
                    .map_err(|_|changed())?;
                if left.manifest||left.install_dir{Err(changed())}else{Ok(())}
            }
            ReturnGame=>mv(&backup,"game",common,folder).map_err(|e|e.to_string()),
            ReturnManifest=>mv(&backup,"manifest.acf",apps,&manifest).map_err(|e|e.to_string()),
        },&retained)?;
        Ok(retained)
    }
}

// InstalledDepots can include retained DLC as well as this install's
// depots. Its order cannot prove which differing payload won an overlap.
fn verification_targets(files: &mut Vec<FileEntry>) -> bool {
    if files.iter().any(|f| !valid_file_digest(f.size, &f.sha1)) {
        return false;
    }
    let key = |f: &FileEntry| f.path.replace('\\', "/").to_lowercase();
    files.sort_by_cached_key(key);
    let mut ambiguous = false;
    files.dedup_by(|a, b| {
        if key(a) != key(b) {
            return false;
        }
        // After the digest validation above, a same-size zero-byte overlap
        // can differ only in the two accepted encodings of the empty stream.
        ambiguous |= a.path != b.path || a.size != b.size || (a.size != 0 && a.sha1 != b.sha1);
        true
    });
    !ambiguous
}

#[test]
fn verification_targets_require_unambiguous_overlaps() {
    let entry = |path: &str, size, hash| FileEntry { path: path.into(), size, sha1: vec![hash; 20] };
    let first = entry("game/blob", 3, 1);
    let mut identical = vec![first.clone(), entry("game/extra", 1, 2), first.clone()];
    assert!(verification_targets(&mut identical));
    assert_eq!(identical.len(), 2);
    for conflict in [entry("game/blob", 3, 2), entry("game/blob", 4, 1), entry("GAME\\Blob", 3, 1)] {
        assert!(!verification_targets(&mut vec![first.clone(), conflict]));
    }
}

#[test]
fn w112_only_equivalent_zero_byte_overlaps_are_deduplicated() {
    let entry = |path: &str, size, sha1: [u8; 20]| FileEntry {
        path: path.into(), size, sha1: sha1.to_vec(),
    };
    let zero = entry("game/empty", 0, ZERO_SHA1);
    let legacy = entry("game/empty", 0, EMPTY_SHA1);
    for mut equivalent in [vec![zero.clone(), legacy.clone()], vec![legacy, zero.clone()]] {
        assert!(verification_targets(&mut equivalent));
        assert_eq!(equivalent.len(), 1);
    }
    for bad in [
        entry("game/empty", 0, [0x11; 20]),
        entry("game/empty", 1, [0x11; 20]),
        entry("GAME/Empty", 0, EMPTY_SHA1),
        entry("game/empty", 1, ZERO_SHA1),
    ] {
        assert!(!verification_targets(&mut vec![zero.clone(), bad]));
    }
    assert!(!verification_targets(&mut vec![FileEntry {
        path: "game/empty".into(), size: 0, sha1: vec![0; 19],
    }]));
}

/// Hash every file of every installed depot and compare with the manifests.
pub fn verify(steam_root: &Path, game: &InstalledGame, progress: &Progress) -> VerifyReport {
    let mut report = VerifyReport::default();
    if progress.cancel.load(Ordering::Acquire) {
        report.cancelled = true;
        return report;
    }
    if ensure_safe_input_path(&game.library, "source library").is_err()
        || ensure_safe_input_path(&game.install_dir, "install folder").is_err()
        || crate::is_soundtrack(game)
    {
        return report;
    }
    let manifest = manifest_file(game);
    match parse_and_validate_acf_detailed(&manifest, Some(game.app_id)) {
        Ok((_, _, acf_dir, _, _, _, is_music)) => {
            let folder_name = game.install_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let dir_matches = if cfg!(windows) {
                acf_dir.eq_ignore_ascii_case(folder_name)
            } else {
                acf_dir == folder_name
            };
            if is_music || !dir_matches {
                return report;
            }
        }
        Err(_) => {
            if fs::symlink_metadata(&manifest).is_ok() {
                return report;
            }
        }
    }

    let mut work: Vec<FileEntry> = Vec::new();
    for d in installed_depots(game) {
        if progress.cancel.load(Ordering::Acquire) {
            report.cancelled = true;
            return report;
        }
        let path = steam_root.join("depotcache").join(format!("{}_{}.manifest", d.depot, d.manifest));
        match fs::read(&path).map_err(|e| e.to_string()).and_then(|b| read_manifest_for(&b, Some((d.depot, d.manifest)))) {
            Ok(Some(files)) => work.extend(files),
            Ok(None) | Err(_) => report.unchecked_depots.push(d.depot),
        }
    }
    if !verification_targets(&mut work) {
        return report;
    }
    let Some(total) = work.iter().try_fold(0u64, |n, f| n.checked_add(f.size)) else { return report };
    progress.total_bytes.store(total, Ordering::Relaxed);
    report.files = work.len();

    let canon_install = ensure_real_dir(&game.install_dir, "install_dir").ok();
    let mut buf = vec![0u8; 256 * 1024];
    for f in work {
        if progress.cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let Ok(rel) = validate_rel_path(&f.path) else {
            report.corrupt.push(f.path);
            progress.done_bytes.fetch_add(f.size, Ordering::Relaxed);
            continue;
        };
        let Some(ref canon_root) = canon_install else {
            break;
        };
        let Ok(full) = resolve_inside_no_symlinks(&game.install_dir, canon_root, &rel) else {
            break;
        };
        let metadata = fs::symlink_metadata(&full);
        if matches!(&metadata, Err(e) if e.kind() != std::io::ErrorKind::NotFound) {
            break;
        }
        let Ok(meta_pre) = metadata else {
            report.missing.push(f.path);
            progress.done_bytes.fetch_add(f.size, Ordering::Relaxed);
            continue;
        };
        if crate::is_symlink_or_reparse(&meta_pre) || !meta_pre.is_file() {
            report.corrupt.push(f.path);
            progress.done_bytes.fetch_add(f.size, Ordering::Relaxed);
            continue;
        }
        let Ok(mut file) = fs::File::open(&full) else {
            break;
        };
        let Ok(fmeta) = file.metadata() else {
            break;
        };
        if !fmeta.is_file() || fmeta.len() != f.size {
            report.corrupt.push(f.path);
            progress.done_bytes.fetch_add(f.size, Ordering::Relaxed);
            continue;
        }
        let mut hasher = Sha1::new();
        if !valid_file_digest(f.size, &f.sha1) || !verify_stream(&mut file, f.size, &mut buf, progress, |part| hasher.update(part)) {
            // Leave this file uncounted. odin_verify::classify reports Incomplete,
            // not corruption or success, if the manifest or read is incomplete.
            report.cancelled = progress.cancel.load(Ordering::Relaxed);
            break;
        }
        let actual_sha: [u8; 20] = hasher.finalize().into();
        if file_digest_matches(f.size, &f.sha1, &actual_sha) {
            report.ok += 1;
        } else {
            report.corrupt.push(f.path);
        }
    }
    report
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, PartialEq, Eq)]
struct UninstallCopy {
    owner: u64,
    login: u64,
    app: AppId,
    library: PathBuf,
    dir: PathBuf,
    updated: Option<u64>,
}
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl UninstallCopy {
    fn at(owner: u64, login: u64, game: &InstalledGame) -> Self {
        Self { owner, login, app: game.app_id, library: game.library.clone(),
            dir: game.install_dir.clone(), updated: game.last_updated }
    }
    fn permits<V: Eq>(&self, current: &Self, original: &V, observed: Option<&V>, stopped: bool) -> bool {
        !stopped && self.owner != 0 && self.app != 0 && self == current && observed == Some(original)
    }
}

/// The result of the authorized removal, separate from empty-stage cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UninstallCompletion {
    Committed,
    CommittedWithCleanupWarning,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn complete_reviewed_uninstall(
    transaction: Result<(), String>,
    mut cleanup_stage: impl FnMut() -> Result<(), String>,
) -> Result<UninstallCompletion, String> {
    // No success until the game tree and its exact manifest were removed.
    transaction?;
    // Preserve the original bounded retry; each call rechecks the pinned stage.
    if cleanup_stage().is_ok() || cleanup_stage().is_ok() {
        Ok(UninstallCompletion::Committed)
    } else {
        Ok(UninstallCompletion::CommittedWithCleanupWarning)
    }
}

#[cfg(test)]
#[test]
fn w34_uninstall_commit_and_stage_cleanup_have_distinct_receipts() {
    let failed = "fixture manifest removal refused".to_owned();
    assert_eq!(
        complete_reviewed_uninstall(Err(failed.clone()), || panic!("cleanup before commit")),
        Err(failed),
    );

    for (first_success, second_success, expected_attempts, expected) in [
        (true, false, 1, UninstallCompletion::Committed),
        (false, true, 2, UninstallCompletion::Committed),
        (false, false, 2, UninstallCompletion::CommittedWithCleanupWarning),
    ] {
        let mut attempts = 0;
        let result = complete_reviewed_uninstall(Ok(()), || {
            attempts += 1;
            if (attempts == 1 && first_success) || (attempts == 2 && second_success) {
                Ok(())
            } else {
                Err("fixture staging cleanup refused".into())
            }
        });
        assert_eq!(result, Ok(expected));
        assert_eq!(attempts, expected_attempts);
    }
}

// The destructive pass never inherits authorization from the enumeration pass.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn reviewed_inventory_then_apply<P>(
    guard: impl Fn() -> Result<(),String>, inventory: impl FnOnce() -> Result<P,String>,
    apply: impl FnOnce(P) -> Result<(),String>,
) -> Result<(),String> {
    guard()?;
    let plan = inventory()?;
    guard()?;
    apply(plan)
}

/// Shared by all clones of the one original review. Retirement must remain
/// observable after worker admission, without changing an already committed
/// physical result into a cancellation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
struct UninstallReviewState(std::sync::atomic::AtomicU8);

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl UninstallReviewState {
    const OPEN: u8 = 0;
    const RUNNING: u8 = 1;
    const RETIRED: u8 = 2;
    const COMMITTED: u8 = 3;

    fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(Self::OPEN))
    }

    fn is_open(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::OPEN
    }

    fn begin(&self) -> bool {
        self.0.compare_exchange(Self::OPEN, Self::RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn is_running(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::RUNNING
    }

    fn revoke(&self) {
        let _ = self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
            matches!(state, Self::OPEN | Self::RUNNING).then_some(Self::RETIRED)
        });
    }

    /// The only caller has already removed the original tree and manifest.
    /// A retirement racing the end of that syscall cannot undo its result.
    fn mark_committed(&self) {
        self.0.store(Self::COMMITTED, Ordering::Release);
    }

    fn is_committed(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::COMMITTED
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub use reviewed_uninstall::{UninstallReview, uninstall_reviewed};

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod reviewed_uninstall {
    use super::*;
    use crate::odin_storage::{CheckedLibrary, GameTarget, LibraryId};
    use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, ResolveFlags, mkdirat, openat2, renameat_with, unlinkat};
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileExt, MetadataExt};
    use std::sync::Arc;

    const CHANGED: &str = "The selected installation changed. Recheck storage.";
    fn err<E: std::fmt::Display>(e: E) -> String { e.to_string() }
    fn changed() -> String { CHANGED.into() }
    fn fdpath(f: &File) -> PathBuf { PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd())) }
    fn child(parent: &File, name: &OsStr, flags: OFlags) -> Result<File, String> {
        if !matches!((Path::new(name).components().next(), Path::new(name).components().count()),
            (Some(Component::Normal(n)), 1) if n == name) { return Err(changed()); }
        Ok(openat2(parent, name, flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(), ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV)
            .map_err(err)?.into())
    }
    fn identity(m: &fs::Metadata) -> (u64, u64) { (m.dev(), m.ino()) }
    fn at(parent: &File, name: &OsStr, expected: &File) -> Result<(), String> {
        let live = child(parent, name, OFlags::PATH)?;
        if identity(&expected.metadata().map_err(err)?) == identity(&live.metadata().map_err(err)?) {
            Ok(())
        } else { Err(changed()) }
    }
    fn move_new(from: &File, src: &OsStr, to: &File, dst: &OsStr) -> Result<(), String> {
        renameat_with(from, src, to, dst, RenameFlags::NOREPLACE).map_err(err)
    }
    fn absent(parent: &File, name: &OsStr) -> bool {
        fs::symlink_metadata(fdpath(parent).join(name)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }
    fn manifest(file: &File, app: AppId, folder: &str) -> Result<[u8; 32], String> {
        let m = file.metadata().map_err(err)?;
        if !m.is_file() || !(1..=4*1024*1024).contains(&m.len()) { return Err(changed()); }
        let mut bytes = vec![0; m.len() as usize];
        file.read_exact_at(&mut bytes, 0).map_err(err)?;
        let doc = vdf::parse(std::str::from_utf8(&bytes).map_err(err)?).map_err(err)?;
        let state = selected_app_state(&doc, app, folder).ok_or_else(changed)?;
        if manifest_has_music_config(state) || !matches!(InstallState::from_flags(
            state.u64("StateFlags").ok_or_else(changed)?), InstallState::Installed | InstallState::UpdateRequired) {
            return Err(changed());
        }
        if file.metadata().map_err(err)?.len() != m.len() { return Err(changed()); }
        Ok(Sha256::digest(&bytes).into())
    }

    struct Anchors {
        copy: UninstallCopy, volume: LibraryId, pin: CheckedLibrary, dir: File, acf: File,
        digest: [u8; 32], folder: String, name: String, state: UninstallReviewState,
    }
    /// Clones share one grant and its revocation. Not serializable.
    #[derive(Clone)]
    pub struct UninstallReview(Arc<Anchors>);
    impl UninstallReview {
        pub fn capture(owner: u64, login: u64, game: &InstalledGame, volume: &LibraryId) -> Result<Self, String> {
            if owner == 0 || game.app_id == 0 || game.library != volume.root()
                || !matches!(game.state, InstallState::Installed | InstallState::UpdateRequired) {
                return Err(changed());
            }
            ensure_not_soundtrack(game, false, "uninstall")?;
            ensure_safe_input_path(&game.library, "source library")?;
            ensure_safe_input_path(&game.install_dir, "install folder")?;
            crate::validate_common_child(&game.library.join("steamapps/common"), &game.install_dir)?;
            let folder = game.install_dir.file_name().and_then(OsStr::to_str).ok_or_else(changed)?;
            let pin = volume.uninstall_pin(None).map_err(err)?;
            let dir = pin.check_game(folder, GameTarget::Existing).map_err(err)?.ok_or_else(changed)?;
            let name = format!("appmanifest_{}.acf", game.app_id);
            let acf = child(pin.steamapps(), name.as_ref(), OFlags::RDONLY | OFlags::NONBLOCK)?;
            let digest = manifest(&acf, game.app_id, folder)?;
            let review = Self(Arc::new(Anchors { copy: UninstallCopy::at(owner,login,game),
                volume: volume.clone(), pin, dir, acf, digest, folder: folder.to_owned(), name,
                state: UninstallReviewState::new() }));
            review.0.live_names()?;
            Ok(review)
        }
        pub fn revoke(&self) { self.0.state.revoke(); }
        pub fn matches(&self, owner: u64, login: u64, game: &InstalledGame) -> bool {
            let a = &self.0;
            if !a.state.is_open() { return false; }
            let known = crate::odin_storage::scanned_library(&game.library);
            a.copy.permits(&UninstallCopy::at(owner,login,game), &a.volume, known.as_ref().ok(),
                !a.state.is_open())
                && matches!(game.state, InstallState::Installed | InstallState::UpdateRequired)
                && a.live_names().is_ok()
        }
    }
    impl Anchors {
        fn mounted(&self) -> Result<(), String> {
            self.volume.uninstall_pin(Some(&self.pin)).map(|_| ()).map_err(err)
        }
        fn common(&self) -> Result<&File, String> { self.pin.common().ok_or_else(changed) }
        fn acf_ok(&self) -> Result<(), String> {
            if manifest(&self.acf,self.copy.app,&self.folder)? == self.digest { Ok(()) } else { Err(changed()) }
        }
        fn live_names(&self) -> Result<(), String> {
            self.mounted()?;
            at(self.common()?, self.folder.as_ref(), &self.dir)?;
            at(self.pin.steamapps(), self.name.as_ref(), &self.acf)?;
            self.acf_ok()
        }
    }

    // Enumerate only from the opened game. Pin one directory per recursion level;
    // do not keep a descriptor per installed asset. Recheck each planned entry
    // before isolating it, never sweep unenumerated newcomers at the end.
    struct Entry {
        name: OsString, id: (u64,u64), size: u64, dir: bool, children: Vec<Entry>,
    }
    fn inventory(parent: &File, depth: usize, total: &mut u64, count: &mut usize, check: &impl Fn() -> Result<(),String>)
        -> Result<Vec<Entry>,String> {
        if depth > 128 { return Err(changed()); }
        check()?;
        let mut list = Vec::new();
        for item in fs::read_dir(fdpath(parent)).map_err(err)? {
            let name = item.map_err(err)?.file_name();
            *count = count.checked_add(1).filter(|n| *n <= 2_000_000).ok_or_else(changed)?;
            let file = child(parent, &name, OFlags::PATH)?;
            let m = file.metadata().map_err(err)?;
            if !(m.is_dir() || m.is_file() || m.file_type().is_symlink()) { return Err(changed()); }
            let size = if m.is_file() {m.len()} else {0};
            *total = total.checked_add(size).ok_or_else(changed)?;
            let children = if m.is_dir() { inventory(&file,depth+1,total,count,check)? } else { Vec::new() };
            list.push(Entry{name,id:identity(&m),size,dir:m.is_dir(),children});
        }
        Ok(list)
    }
    fn purge(parent: &File, plan: &[Entry], stage: &File, progress: &Progress,
        guard: &impl Fn() -> Result<(),String>, recovery_guard: &impl Fn() -> Result<(),String>,
        authorized: &impl Fn() -> Result<(),String>) -> Result<(),String> {
        let item = OsStr::new("entry");
        for e in plan {
            guard()?;
            let file = child(parent,&e.name,OFlags::PATH)?;
            let meta = file.metadata().map_err(err)?;
            if identity(&meta) != e.id || meta.is_dir()!=e.dir || (meta.is_file() && meta.len()!=e.size) { return Err(changed()); }
            if e.dir { purge(&file,&e.children,stage,progress,guard,recovery_guard,authorized)?; }
            guard()?;
            authorized()?;
            move_new(parent,&e.name,stage,item)?;
            let finish = (|| {
                guard()?;
                at(stage,item,&file)?;
                authorized()?;
                unlinkat(stage,item,if e.dir {AtFlags::REMOVEDIR} else {AtFlags::empty()}).map_err(err)
            })();
            if let Err(e1) = finish {
                // A replacement or inaccessible volume is retained, not unlinked,
                // and rollback may never overwrite a new name in the parent.
                if recovery_guard().is_ok() && at(stage,item,&file).is_ok() {
                    move_new(stage,item,parent,&e.name)?;
                }
                return Err(e1);
            }
            progress.done_bytes.fetch_add(e.size, Ordering::Relaxed);
        }
        Ok(())
    }

    pub fn uninstall_reviewed(game: &InstalledGame, progress: &Progress, review: &UninstallReview) -> Result<UninstallCompletion,String> {
        let a = &review.0;
        if progress.cancel.load(Ordering::Acquire) || !review.matches(a.copy.owner,a.copy.login,game)
            || !a.state.begin() {
            return Err(changed());
        }
        // This grant was consumed even when preflight fails. Check it again
        // after non-mutating validation, immediately before each mutation.
        let authorized = || {
            if progress.cancel.load(Ordering::Acquire) || !a.state.is_running() {
                return Err("Operation cancelled.".to_owned());
            }
            Ok(())
        };
        let active = || { authorized()?; a.mounted() };
        active()?;
        a.live_names()?;
        let apps = a.pin.steamapps();
        let common = a.common()?;
        retirement_claims(&fdpath(apps),game.app_id,&a.folder)?;
        let tmp = format!(".aurora-uninstall-{}-{}",game.app_id,next_temp_tag());
        let tmp = OsStr::new(&tmp);
        active()?;
        authorized()?;
        mkdirat(apps,tmp,Mode::from_bits_truncate(0o700)).map_err(err)?;
        let stage = child(apps,tmp,OFlags::RDONLY | OFlags::DIRECTORY)?;
        let acf = OsStr::new("manifest.acf");
        let tree = OsStr::new("game");
        let original_acf = OsStr::new(&a.name);
        let original_tree = OsStr::new(&a.folder);
        let recovery = || { a.mounted()?; at(apps,tmp,&stage) };
        let guard = || {
            active()?; at(apps,tmp,&stage)?;
            at(&stage,acf,&a.acf)?; at(&stage,tree,&a.dir)?;
            if !absent(apps,original_acf) || !absent(common,original_tree) {return Err(changed());}
            Ok(())
        };
        let mut moved_acf = false;
        let mut moved_tree = false;
        let mut removed_tree = false;
        let outcome = (|| {
            active()?; at(apps,tmp,&stage)?; a.live_names()?;
            authorized()?;
            move_new(apps,original_acf,&stage,acf)?;
            moved_acf = true;
            active()?; at(apps,tmp,&stage)?; at(&stage,acf,&a.acf)?; a.acf_ok()?;
            at(common,original_tree,&a.dir)?;
            retirement_claims(&fdpath(apps),game.app_id,&a.folder)?;
            authorized()?;
            move_new(common,original_tree,&stage,tree)?;
            moved_tree = true;
            super::reviewed_inventory_then_apply(&guard, || {
                let mut total = 0; let mut count = 0;
                let plan = inventory(&a.dir,0,&mut total,&mut count,&active)?;
                progress.total_bytes.store(total.max(1),Ordering::Release);
                Ok(plan)
            }, |plan| {
                a.acf_ok()?;
                retirement_claims(&fdpath(apps),game.app_id,&a.folder)?;
                purge(&a.dir,&plan,&stage,progress,&guard,&recovery,&authorized)
            })?;
            guard()?;
            // REMOVEDIR must fail on any unenumerated addition.
            authorized()?;
            unlinkat(&stage,tree,AtFlags::REMOVEDIR).map_err(err)?;
            moved_tree = false; removed_tree = true;
            active()?; recovery()?; at(&stage,acf,&a.acf)?; a.acf_ok()?;
            if !absent(apps,original_acf) || !absent(common,original_tree) {return Err(changed());}
            authorized()?;
            unlinkat(&stage,acf,AtFlags::empty()).map_err(err)?;
            moved_acf = false;
            a.state.mark_committed();
            Ok(())
        })();
        // Post-commit cleanup is not a rollback. Only the already-created,
        // pinned empty stage can be removed, with the same guard on each try.
        let completion = super::complete_reviewed_uninstall(outcome, || {
            debug_assert!(a.state.is_committed());
            recovery()?;
            unlinkat(apps,tmp,AtFlags::REMOVEDIR).map_err(err)
        });
        if let Err(reason) = completion {
            // An unmounted/replaced library is never an acceptable rollback
            // destination. Leave recovery bytes on the ORIGINAL medium.
            let r = (|| {
                recovery()?;
                if moved_tree {
                    at(&stage,tree,&a.dir)?;
                    move_new(&stage,tree,common,original_tree)?;
                }
                if moved_acf {
                    if removed_tree { return Err(changed()); }
                    recovery()?; at(&stage,acf,&a.acf)?;
                    move_new(&stage,acf,apps,original_acf)?;
                }
                recovery()?;
                unlinkat(apps,tmp,AtFlags::REMOVEDIR).map_err(err)
            })();
            return if r.is_err() { Err(format!("{reason} Recovery: {}",game.library.join("steamapps").join(tmp).display())) }
                else { Err(reason) };
        }
        completion
    }
}

#[cfg(test)]
#[test]
fn w33_m409_admitted_original_review_remains_revocable_at_apply_gate() {
    use std::cell::Cell;
    use std::sync::Arc;

    let original = Arc::new(UninstallReviewState::new());
    let worker = original.clone();
    let apply_calls = Cell::new(0);
    assert!(worker.is_open());
    assert!(worker.begin());
    assert!(worker.is_running());
    let result = reviewed_inventory_then_apply(
        || worker.is_running().then_some(()).ok_or_else(|| "retired".to_owned()),
        || {
            // The UI retires the same review during read-only staging, after
            // admission but before its production apply guard.
            original.revoke();
            Ok("in-memory entry")
        },
        |_| {
            apply_calls.set(apply_calls.get() + 1);
            Ok(())
        },
    );
    assert_eq!(result, Err("retired".to_owned()));
    assert_eq!(apply_calls.get(), 0);
    assert!(!worker.begin());

    let next_review = UninstallReviewState::new();
    assert!(next_review.begin());
    assert!(next_review.is_running());
}

#[cfg(test)]
#[test]
fn w33_m409_completed_original_review_is_not_relabelled_as_retired() {
    use std::sync::Arc;

    for retire_while_final_operation_is_in_flight in [false, true] {
        let original = Arc::new(UninstallReviewState::new());
        let worker = original.clone();
        assert!(worker.begin());
        assert!(worker.is_running());
        if retire_while_final_operation_is_in_flight {
            original.revoke();
            assert!(!worker.is_running());
        }
        // Model a successful final operation which had already passed its
        // live guard. This is an outcome receipt, not another authorization.
        worker.mark_committed();
        original.revoke();
        assert!(worker.is_committed());
        assert!(!worker.is_running());
        assert!(!worker.begin());
    }

    let queued = UninstallReviewState::new();
    queued.revoke();
    assert!(!queued.begin());
    assert!(!queued.is_committed());
}

#[cfg(test)]
#[test]
fn w33_reviewed_uninstall_keeps_the_original_volume_at_every_boundary() {
    // No filesystem, fixture directories or workers; the swap changes only a
    // memory token. The same AppID, name and path deliberately remain unchanged.
    let key = UninstallCopy { owner: 7,login: 10,app: 91, library:"library".into(),
        dir:"library/steamapps/common/fixture".into(),updated:Some(11) };
    let a = 10u64; let b = 20u64;
    for swap in 0..=3 { // confirm / before worker / after enumeration / no swap
        let mut operations = Vec::new();
        for phase in 0..3 {
            let observed = if phase >= swap {&b} else {&a};
            if !key.permits(&key,&a,Some(observed),false) {break;}
            if phase == 2 { operations.push(*observed); }
        }
        assert_eq!(operations,if swap==3 {vec![a]} else {vec![]});
    }
    use std::cell::{Cell,RefCell};
    for (before, during, cancel) in [(a,a,false),(b,b,false),(a,b,false),(a,a,true)] {
        let volume = Cell::new(before);
        let stop = Cell::new(false);
        let writes = RefCell::new(Vec::new());
        let result = reviewed_inventory_then_apply(
            || key.permits(&key,&a,Some(&volume.get()),stop.get()).then_some(()).ok_or("changed".to_owned()),
            || { volume.set(during); stop.set(cancel); Ok("synthetic entry") },
            |entry| { writes.borrow_mut().push((volume.get(),entry)); Ok(()) });
        assert_eq!(result.is_ok(), before==a && during==a && !cancel);
        assert!(writes.borrow().iter().all(|(v,_)| *v==a));
        assert_eq!(writes.borrow().len(),usize::from(result.is_ok()));
    }
    assert!(!key.permits(&key, &a, None, false));
    assert!(!key.permits(&key, &a, Some(&a), true));
    for wrong in [UninstallCopy{owner:9,..key.clone()}, UninstallCopy{login:11,..key.clone()},
        UninstallCopy{dir:"other".into(),..key.clone()}] {
        assert!(!key.permits(&wrong,&a,Some(&a),false));
    }
}

// All ARM uninstall fixtures share one discovery cache. Hold its lock until
// review, admission and the postcondition checks have finished.
#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
struct UninstallFixtureDiscovery {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
impl Drop for UninstallFixtureDiscovery {
    fn drop(&mut self) { crate::odin_storage::remember_libraries(&[]); }
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
fn discover_uninstall_fixture(
    fixture: &Path, library: &Path, other: Option<&Path>,
) -> UninstallFixtureDiscovery {
    static DISCOVERY_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let lock = DISCOVERY_FIXTURE.lock().expect("exclusive review fixture");
    let parent = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(fixture.canonicalize().unwrap().as_path(), fixture);
    assert_eq!(fixture.parent(), Some(parent.as_path()));
    let name = fixture.file_name().and_then(|n| n.to_str()).expect("named private fixture");
    assert!(["aurora-manage-backup-rt-", "aurora-local-uninstall-",
             "aurora-l10-uninstall-", "aurora-uninstall-replay-"].iter().any(|p| name.starts_with(*p)));
    let roots: Vec<_> = std::iter::once(library).chain(other).map(|root| {
        assert_eq!(root.parent(), Some(fixture));
        assert_eq!(root.canonicalize().unwrap().as_path(), root);
        root.to_path_buf()
    }).collect();
    crate::odin_storage::remember_libraries(&roots);
    UninstallFixtureDiscovery { _lock: lock }
}

// Use the *real* reviewed ARM transaction in the existing isolated disk
// fixtures. The legacy non-ARM uninstall path remains covered on its platform.
#[cfg(test)]
pub(crate) fn uninstall_fixture_copy(
    fixture: &Path,
    game: &InstalledGame,
    other_copy: Option<&InstalledGame>,
) -> Result<(), String> {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        let _ = (fixture, other_copy);
        uninstall(game)
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        use crate::odin_storage::scanned_library;
        let _scope = discover_uninstall_fixture(fixture, &game.library, other_copy.map(|g| g.library.as_path()));
        let check_fixture_copy = |copy: &InstalledGame| {
            assert_eq!(copy.library.parent(), Some(fixture));
            assert_eq!(copy.library.canonicalize().unwrap(), copy.library);
            let common = copy.library.join("steamapps/common");
            assert_eq!(copy.install_dir.parent(), Some(common.as_path()));
            assert_eq!(copy.install_dir.canonicalize().unwrap(), copy.install_dir);
            assert!(manifest_file(copy).is_file());
        };
        check_fixture_copy(game);
        let original_manifest = fs::read(manifest_file(game)).unwrap();

        // The fail-closed ARM entry point must not authorize this old caller,
        // even on a valid isolated fixture.
        assert!(uninstall(game).is_err());
        assert!(game.install_dir.is_dir());
        assert_eq!(fs::read(manifest_file(game)).unwrap(), original_manifest);

        if let Some(other) = other_copy {
            check_fixture_copy(other);
            assert_eq!(other.app_id, game.app_id);
            assert_ne!(other.library, game.library);
        }
        let volume = scanned_library(&game.library).map_err(|e| e.to_string())?;
        let (rows, complete) = crate::scan_rows(&game.library, false);
        assert!(complete, "review must come from a complete fixture read");
        let mut candidates = rows.iter().filter(|row| row.app_id == game.app_id);
        let selected = candidates.next().expect("selected fixture app is visible");
        assert!(candidates.next().is_none());
        const OWNER: u64 = 7;
        const LOGIN: u64 = 11;
        assert!(UninstallCopy::at(OWNER, LOGIN, selected) == UninstallCopy::at(OWNER, LOGIN, game));
        let review = UninstallReview::capture(OWNER, LOGIN, selected, &volume)?;
        assert!(review.matches(OWNER, LOGIN, selected));
        assert!(!review.matches(OWNER + 1, LOGIN, selected));
        assert!(!review.matches(OWNER, LOGIN + 1, selected));

        if let Some(other) = other_copy {
            let different_library = scanned_library(&other.library).map_err(|e| e.to_string())?;
            assert_ne!(different_library, volume);
            assert!(UninstallReview::capture(OWNER, LOGIN, selected, &different_library).is_err());
            assert!(!review.matches(OWNER, LOGIN, other));
            // A stale cross-copy invocation must neither delete that copy nor
            // consume the original grant; both copies are private fixtures.
            let other_manifest = fs::read(manifest_file(other)).unwrap();
            assert!(uninstall_reviewed(other, &Progress::default(), &review).is_err());
            assert!(other.install_dir.is_dir());
            assert_eq!(fs::read(manifest_file(other)).unwrap(), other_manifest);
            assert!(review.matches(OWNER, LOGIN, selected));
        }

        // Real reviewed worker, not a simulated success. Caller keeps its
        // original assertions about restored and neighbouring files.
        assert_eq!(
            uninstall_reviewed(selected, &Progress::default(), &review)?,
            UninstallCompletion::Committed,
        );
        Ok(())
    }
}

/// Delete a game's files and its app manifest. Refuses anything that isn't
/// a folder inside `<library>/steamapps/common`.
pub fn uninstall(game: &InstalledGame) -> Result<(), String> {
    uninstall_with(game, &Progress::default())
}

/// Uninstall file by file, counting deleted bytes in `progress` (run it
/// off the UI thread: a big game takes a while).
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn uninstall_with(_game: &InstalledGame, _progress: &Progress) -> Result<(), String> {
    Err("The selected installation changed. Recheck storage.".into())
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub fn uninstall_with(game: &InstalledGame, progress: &Progress) -> Result<(), String> {
    if game.state == InstallState::Downloading {
        return Err("Wait for the download to finish before modifying this game.".into());
    }
    ensure_not_soundtrack(game, false, "uninstall")?;
    ensure_safe_input_path(&game.library, "source library")?;
    ensure_safe_input_path(&game.install_dir, "install folder")?;

    let steamapps = game.library.join("steamapps");
    let common = steamapps.join("common");
    let dir = &game.install_dir;
    crate::validate_common_child(&common, dir)?;

    let folder_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid install folder name".to_string())?;

    if progress.cancel.load(Ordering::Relaxed) {
        return Err("Operation cancelled.".into());
    }

    let manifest = manifest_file(game);
    validate_uninstall_manifest(&manifest, game, folder_name)?;
    check_other_manifest_claims(&steamapps, game.app_id, folder_name, false)?;

    // Stage the manifest aside atomically before deleting any game files so
    // any cancellation or filesystem error restores the original manifest.
    let mut manifest_guard = ManifestRollback::default();
    manifest_guard.stage(&manifest, "uninstall-acf", game.app_id)?;
    if let Some((_, saved)) = manifest_guard.staged.last() {
        // Check the manifest actually taken, not only the filename sampled
        // before the rename. A competing replacement is not consent.
        validate_uninstall_manifest(saved, game, folder_name)?;
    } else {
        return if fs::symlink_metadata(dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            Ok(()) // both the manifest and the game were already gone
        } else {
            Err(UNINSTALL_IDENTITY.into())
        };
    }

    match fs::symlink_metadata(&common) {
        Ok(cm) => {
            if crate::is_symlink_or_reparse(&cm) || !cm.is_dir() {
                return Err(format!("refusing to delete {}: {} is not a real directory", dir.display(), common.display()));
            }
            match fs::symlink_metadata(dir) {
                Ok(dm) if crate::is_symlink_or_reparse(&dm) => {
                    // Never walk or recurse into a symlink/junction target: unlink only the link itself.
                    crate::unlink_symlink_or_junction(dir, &dm)
                        .map_err(|e| format!("could not unlink {}: {e}", dir.display()))?;
                }
                Ok(dm) if dm.is_dir() => {
                    let canon_common = common
                        .canonicalize()
                        .map_err(|e| format!("could not resolve {}: {e}", common.display()))?;
                    let canon_dir = dir
                        .canonicalize()
                        .map_err(|e| format!("could not resolve {}: {e}", dir.display()))?;
                    if canon_dir == canon_common || canon_dir.parent() != Some(canon_common.as_path()) {
                        return Err(format!(
                            "refusing to delete {}: canonical path escapes {}",
                            dir.display(),
                            common.display()
                        ));
                    }

                    // List the files first, so the total is known before deleting.
                    let mut files = Vec::new();
                    let mut stack = vec![dir.clone()];
                    while let Some(d) = stack.pop() {
                        if progress.cancel.load(Ordering::Relaxed) {
                            return Err("Operation cancelled.".into());
                        }
                        let Ok(dm) = fs::symlink_metadata(&d) else { continue };
                        if crate::is_symlink_or_reparse(&dm) || !dm.is_dir() {
                            continue;
                        }
                        let Ok(entries) = fs::read_dir(&d) else { continue };
                        for e in entries.flatten() {
                            let p = e.path();
                            let Ok(em) = fs::symlink_metadata(&p) else { continue };
                            if crate::is_symlink_or_reparse(&em) {
                                files.push((p, 0, true));
                            } else if em.is_dir() {
                                stack.push(p);
                            } else {
                                files.push((p, em.len(), false));
                            }
                        }
                    }
                    progress.total_bytes.store(files.iter().map(|f| f.1).sum::<u64>().max(1), Ordering::Relaxed);
                    for (path, size, is_link) in files {
                        if progress.cancel.load(Ordering::Relaxed) {
                            return Err("Operation cancelled.".into());
                        }
                        if is_link {
                            if let Ok(m) = fs::symlink_metadata(&path)
                                && crate::is_symlink_or_reparse(&m)
                            {
                                let _ = crate::unlink_symlink_or_junction(&path, &m);
                            }
                        } else if fs::remove_file(&path).is_err() {
                            // Read-only files: clear the flag (only if not a symlink) and try again.
                            if let Ok(m) = fs::symlink_metadata(&path)
                                && !crate::is_symlink_or_reparse(&m)
                            {
                                let mut perms = m.permissions();
                                #[allow(clippy::permissions_set_readonly_false)]
                                perms.set_readonly(false);
                                let _ = fs::set_permissions(&path, perms);
                                let _ = fs::remove_file(&path);
                            }
                        }
                        progress.done_bytes.fetch_add(size, Ordering::Relaxed);
                    }
                    remove_tree_safe(dir).map_err(|e| format!("could not delete {}: {e}", dir.display()))?;
                }
                Ok(_) => {
                    return Err(format!("refusing to delete {}: not a directory", dir.display()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("could not inspect {}: {e}", dir.display())),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("could not inspect {}: {e}", common.display())),
    }

    manifest_guard.commit()?;
    Ok(())
}

/// Metadata written to `aurora-backup.json` inside an Aurora game backup folder.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    pub version: u32,
    pub app_id: AppId,
    pub name: String,
    pub install_dir: String,
    pub build_id: u64,
    pub created_at: u64,
    pub total_bytes: u64,
    pub appmanifest: String,
    pub appmanifest_sha256: String,
    #[serde(default)]
    pub dirs: Vec<String>,
    pub files: Vec<BackupFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appworkshop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appworkshop_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workshop_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workshop_files: Vec<BackupFile>,
}

/// Single file entry recorded in [`BackupManifest`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub executable: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Summary returned by [`inspect_backup`] without copying or walking all game files for Aurora backups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    pub app_id: AppId,
    pub name: String,
    pub install_dir: String,
    pub build_id: u64,
    pub total_bytes: u64,
    // Bind the bytes used for inspection, including non-display fields.
    metadata_digest: [u8; 32],
    pub is_aurora: bool,
    pub file_count: usize,
}

#[derive(Debug, Clone)]
pub struct MoveReport {
    pub app_id: AppId,
    pub from_library: PathBuf,
    pub to_library: PathBuf,
    pub new_install_dir: PathBuf,
    pub bytes_moved: u64,
    pub files_moved: usize,
    pub workshop_moved: bool,
    pub used_rename: bool,
}

#[derive(Debug, Clone)]
pub struct BackupReport {
    pub app_id: AppId,
    pub backup_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub bytes_copied: u64,
    pub files_copied: usize,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub app_id: AppId,
    pub name: String,
    pub library: PathBuf,
    pub install_dir: PathBuf,
    pub bytes_restored: u64,
    pub files_restored: usize,
    pub verified_aurora: bool,
}

/// Free disk space in bytes on the volume containing `path` (walking up missing components).
pub fn available_space(path: &Path) -> Option<u64> {
    let mut cur = path;
    loop {
        if cur.exists() {
            return fs4::available_space(cur).ok();
        }
        cur = cur.parent()?;
    }
}

fn next_temp_tag() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{seq}", std::process::id())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ensure_safe_input_path(path: &Path, what: &str) -> Result<(), String> {
    if !crate::has_only_normal_components(path) {
        return Err(format!("refusing {what}: unsafe path components in {}", path.display()));
    }
    Ok(())
}

fn ensure_real_dir(path: &Path, what: &str) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("could not inspect {what} {}: {e}", path.display()))?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(format!("refusing {what} {}: not a real directory", path.display()));
    }
    path.canonicalize().map_err(|e| format!("could not resolve {what} {}: {e}", path.display()))
}

fn ensure_real_file(path: &Path, what: &str) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("could not inspect {what} {}: {e}", path.display()))?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!("refusing {what} {}: not a regular file", path.display()));
    }
    path.canonicalize().map_err(|e| format!("could not resolve {what} {}: {e}", path.display()))
}

fn ensure_not_exists_or_symlink(path: &Path, what: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) if crate::is_symlink_or_reparse(&m) => Err(format!("refusing {what} {}: path is a symlink", path.display())),
        Ok(_) => Err(format!("{what} already exists at {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not inspect {what} {}: {e}", path.display())),
    }
}

fn ensure_real_subdir(parent: &Path, canon_parent: &Path, name: &str, what: &str) -> Result<(PathBuf, PathBuf), String> {
    if !crate::is_valid_folder_name(name) {
        return Err(format!("unsafe folder name {name:?} for {what}"));
    }
    let child = parent.join(name);
    match fs::symlink_metadata(&child) {
        Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(format!("refusing {what} {}: not a real directory", child.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&child).map_err(|e| format!("could not create {what} {}: {e}", child.display()))?;
        }
        Err(e) => return Err(format!("could not inspect {what} {}: {e}", child.display())),
    }
    let canon_child = ensure_real_dir(&child, what)?;
    if canon_child == *canon_parent || canon_child.parent() != Some(canon_parent) {
        return Err(format!("refusing {what} {}: canonical path escapes {}", child.display(), parent.display()));
    }
    Ok((child, canon_child))
}

fn validate_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err(format!("unsafe relative path {rel:?}"));
    }
    let norm = rel.replace('\\', "/");
    let mut out = PathBuf::new();
    for seg in norm.split('/') {
        if !crate::is_valid_folder_name(seg) {
            return Err(format!("unsafe relative path segment {seg:?} in {rel:?}"));
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() || !out.components().all(|c| matches!(c, Component::Normal(s) if !s.is_empty())) {
        return Err(format!("unsafe relative path {rel:?}"));
    }
    Ok(out)
}

fn resolve_inside_no_symlinks(root: &Path, canon_root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    let mut comps = rel.components().peekable();
    while let Some(c) = comps.next() {
        let Component::Normal(seg) = c else {
            return Err(format!("unsafe path component in {}", rel.display()));
        };
        cur.push(seg);
        let is_last = comps.peek().is_none();
        match fs::symlink_metadata(&cur) {
            Ok(m) => {
                if crate::is_symlink_or_reparse(&m) {
                    return Err(format!("refusing symlink at {}", cur.display()));
                }
                if !is_last && !m.is_dir() {
                    return Err(format!("non-directory ancestor at {}", cur.display()));
                }
                let canon = cur.canonicalize().map_err(|e| format!("could not resolve {}: {e}", cur.display()))?;
                if !canon.starts_with(canon_root) || canon == *canon_root {
                    return Err(format!("path escapes root: {}", cur.display()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for rest in comps {
                    let Component::Normal(s) = rest else {
                        return Err(format!("unsafe path component in {}", rel.display()));
                    };
                    cur.push(s);
                }
                break;
            }
            Err(e) => return Err(format!("could not inspect {}: {e}", cur.display())),
        }
    }
    Ok(cur)
}

fn create_dirs_inside(root: &Path, canon_root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        let Component::Normal(seg) = c else {
            return Err(format!("unsafe path component in {}", rel.display()));
        };
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_dir() => {
                return Err(format!("refusing non-directory or symlink at {}", cur.display()));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|e| format!("could not create directory {}: {e}", cur.display()))?;
            }
            Err(e) => return Err(format!("could not inspect {}: {e}", cur.display())),
        }
        let canon = cur.canonicalize().map_err(|e| format!("could not resolve {}: {e}", cur.display()))?;
        if !canon.starts_with(canon_root) || canon == *canon_root {
            return Err(format!("directory escapes target root: {}", cur.display()));
        }
    }
    Ok(cur)
}

#[derive(Debug, Clone)]
struct WalkedTree {
    dirs: Vec<PathBuf>,
    files: Vec<(PathBuf, u64, bool)>,
    total_bytes: u64,
}

fn walk_dir_no_symlinks(root: &Path) -> Result<WalkedTree, String> {
    let canon_root = ensure_real_dir(root, "directory")?;
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut stack: Vec<(PathBuf, PathBuf)> = vec![(root.to_path_buf(), PathBuf::new())];

    while let Some((abs_dir, rel_dir)) = stack.pop() {
        let canon_dir = ensure_real_dir(&abs_dir, "subdirectory")?;
        if canon_dir != canon_root && !canon_dir.starts_with(&canon_root) {
            return Err(format!("directory escapes root: {}", abs_dir.display()));
        }
        let entries = fs::read_dir(&abs_dir).map_err(|e| format!("could not read {}: {e}", abs_dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("could not read entry in {}: {e}", abs_dir.display()))?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                return Err(format!("non-UTF8 file name in {}", abs_dir.display()));
            };
            if !crate::is_valid_folder_name(name_str) {
                return Err(format!("unsafe file or folder name {name_str:?} in {}", abs_dir.display()));
            }
            let abs_path = entry.path();
            let rel_path = if rel_dir.as_os_str().is_empty() { PathBuf::from(name_str) } else { rel_dir.join(name_str) };
            let meta = fs::symlink_metadata(&abs_path).map_err(|e| format!("could not inspect {}: {e}", abs_path.display()))?;
            if crate::is_symlink_or_reparse(&meta) {
                return Err(format!("refusing symlink at {}", abs_path.display()));
            }
            let canon_entry = abs_path.canonicalize().map_err(|e| format!("could not resolve {}: {e}", abs_path.display()))?;
            if canon_entry == canon_root || !canon_entry.starts_with(&canon_root) {
                return Err(format!("entry escapes root: {}", abs_path.display()));
            }
            if meta.is_dir() {
                dirs.push(rel_path.clone());
                stack.push((abs_path, rel_path));
            } else if meta.is_file() {
                let len = meta.len();
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                total_bytes = total_bytes.checked_add(len).ok_or("directory size overflow")?;
                files.push((rel_path, len, executable));
            } else {
                return Err(format!("refusing non-regular file at {}", abs_path.display()));
            }
        }
    }

    dirs.sort();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(WalkedTree { dirs, files, total_bytes })
}

const IO_BUF_BYTES: usize = 256 * 1024;

fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut buf = vec![0u8; IO_BUF_BYTES];
    sha256_file_with_buf(path, &mut buf)
}

fn sha256_file_with_buf(path: &Path, buf: &mut [u8]) -> Result<(u64, String), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(format!("refusing non-regular file or symlink at {}", path.display()));
    }
    let mut f = fs::File::open(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut len = 0u64;
    loop {
        let n = f.read(buf).map_err(|e| format!("could not read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((len, hex_encode(&hasher.finalize())))
}

fn copy_file_verified_with_buf(
    src: &Path,
    dst: &Path,
    expected_len: u64,
    executable: bool,
    progress: &Progress,
    buf: &mut [u8],
) -> Result<String, String> {
    if progress.cancel.load(Ordering::Relaxed) {
        return Err("Operation cancelled.".into());
    }
    let src_meta = fs::symlink_metadata(src).map_err(|e| format!("could not inspect {}: {e}", src.display()))?;
    if crate::is_symlink_or_reparse(&src_meta) || !src_meta.is_file() {
        return Err(format!("refusing symlink or non-regular file {}", src.display()));
    }
    if src_meta.len() != expected_len {
        return Err(format!("file size changed for {} (expected {expected_len}, found {})", src.display(), src_meta.len()));
    }
    let mut src_file = fs::File::open(src).map_err(|e| format!("could not open {}: {e}", src.display()))?;
    let mut dst_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| format!("could not create {}: {e}", dst.display()))?;

    let mut hasher = Sha256::new();
    let mut copied = 0u64;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            drop(dst_file);
            let _ = fs::remove_file(dst);
            return Err("Operation cancelled.".into());
        }
        let n = src_file.read(buf).map_err(|e| format!("could not read {}: {e}", src.display()))?;
        if n == 0 {
            break;
        }
        dst_file.write_all(&buf[..n]).map_err(|e| format!("could not write {}: {e}", dst.display()))?;
        hasher.update(&buf[..n]);
        copied += n as u64;
        progress.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    dst_file.flush().map_err(|e| format!("could not flush {}: {e}", dst.display()))?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    dst_file.sync_all().map_err(|e| format!("could not sync {}: {e}", dst.display()))?;
    drop(dst_file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut mode = src_meta.permissions().mode() & 0o777;
        if executable {
            mode |= 0o111;
        }
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = executable;

    if copied != expected_len {
        let _ = fs::remove_file(dst);
        return Err(format!("short copy for {} ({copied} of {expected_len} bytes)", dst.display()));
    }
    let src_sha = hex_encode(&hasher.finalize());
    let (dst_len, dst_sha) = sha256_file_with_buf(dst, buf)?;
    if dst_len != expected_len || dst_sha != src_sha {
        let _ = fs::remove_file(dst);
        return Err(format!("destination verification failed for {}", dst.display()));
    }
    Ok(src_sha)
}

fn write_bytes_new_verified(dst: &Path, bytes: &[u8]) -> Result<String, String> {
    write_tracked(dst, bytes, &mut Created::default())
}

fn write_tracked(dst: &Path, bytes: &[u8], created: &mut Created) -> Result<String, String> {
    let mut f = created.create(dst, fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst))
        .map_err(|e| format!("could not create {}: {e}", dst.display()))?;
    f.write_all(bytes).map_err(|e| format!("could not write {}: {e}", dst.display()))?;
    f.sync_all().map_err(|e| format!("could not sync {}: {e}", dst.display()))?;
    drop(f);
    let expected = hex_encode(&Sha256::digest(bytes));
    let (len, got) = sha256_file(dst)?;
    if len != bytes.len() as u64 || got != expected {
        // The caller cleans up its own staging paths.
        return Err(format!("verification failed for {}", dst.display()));
    }
    Ok(expected)
}

fn remove_tree_safe(root: &Path) -> Result<(), String> {
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not inspect {}: {e}", root.display())),
        Ok(m) if crate::is_symlink_or_reparse(&m) => return Err(format!("refusing to remove symlink {}", root.display())),
        Ok(m) if !m.is_dir() => return Err(format!("refusing to remove non-directory {}", root.display())),
        Ok(_) => {}
    }
    let canon_root = root.canonicalize().map_err(|e| format!("could not resolve {}: {e}", root.display()))?;
    let mut dirs = vec![root.to_path_buf()];
    let mut post_order = Vec::new();
    while let Some(d) = dirs.pop() {
        let dm = fs::symlink_metadata(&d).map_err(|e| format!("could not inspect {}: {e}", d.display()))?;
        if crate::is_symlink_or_reparse(&dm) || !dm.is_dir() {
            continue;
        }
        let canon_d = d.canonicalize().map_err(|e| format!("could not resolve {}: {e}", d.display()))?;
        if canon_d != canon_root && !canon_d.starts_with(&canon_root) {
            return Err(format!("refusing directory outside root: {}", d.display()));
        }
        post_order.push(d.clone());
        let entries = fs::read_dir(&d).map_err(|e| format!("could not read {}: {e}", d.display()))?;
        for e in entries.flatten() {
            let p = e.path();
            let em = fs::symlink_metadata(&p).map_err(|err| format!("could not inspect {}: {err}", p.display()))?;
            if crate::is_symlink_or_reparse(&em) {
                crate::unlink_symlink_or_junction(&p, &em).map_err(|err| format!("could not unlink {}: {err}", p.display()))?;
            } else if em.is_dir() {
                dirs.push(p);
            } else if fs::remove_file(&p).is_err() {
                let mut perms = em.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&p, perms);
                fs::remove_file(&p).map_err(|err| format!("could not remove {}: {err}", p.display()))?;
            }
        }
    }
    for d in post_order.into_iter().rev() {
        if fs::remove_dir(&d).is_err() {
            if let Ok(m) = fs::symlink_metadata(&d) {
                let mut perms = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&d, perms);
            }
            fs::remove_dir(&d).map_err(|e| format!("could not remove {}: {e}", d.display()))?;
        }
    }
    Ok(())
}

fn same_filesystem(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
            return ma.dev() == mb.dev();
        }
    }
    #[cfg(windows)]
    {
        if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
            return ca.components().next() == cb.components().next();
        }
    }
    let _ = (a, b);
    false
}

fn is_cross_device_err(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    if e.raw_os_error() == Some(18) {
        return true;
    }
    #[cfg(windows)]
    if e.raw_os_error() == Some(17) {
        return true;
    }
    false
}

struct ValidatedSource {
    folder_name: String,
    canon_lib: PathBuf,
    canon_common: PathBuf,
    canon_dir: PathBuf,
    src_manifest: PathBuf,
    manifest_bytes: Vec<u8>,
    build_id: u64,
    game_name: String,
    game_tree: WalkedTree,
    ws_acf: Option<(PathBuf, Vec<u8>)>,
    ws_content: Option<(PathBuf, WalkedTree)>,
}

fn manifest_has_music_config(app: &vdf::Obj) -> bool {
    ["UserConfig", "MountedConfig"].into_iter().any(|section| {
        app.obj(section).is_some_and(|cfg| {
            cfg.str("additional_audio_formats").is_some()
                || cfg.str("optional_audio_formats").is_some()
        })
    })
}

fn ensure_not_soundtrack(game: &InstalledGame, acf_music_config: bool, operation: &str) -> Result<(), String> {
    if crate::is_soundtrack(game) || acf_music_config {
        return Err(format!(
            "refusing to {operation} soundtrack {}: soundtracks under steamapps/music are not managed as game installs",
            game.install_dir.display()
        ));
    }
    Ok(())
}

/// Atomically stages manifest files aside before destructive cleanup and
/// restores them via `rename_new` if the operation fails or is cancelled.
#[derive(Default)]
struct ManifestRollback {
    staged: Vec<(PathBuf, PathBuf)>,
}

impl ManifestRollback {
    fn stage(&mut self, path: &Path, prefix: &str, app_id: AppId) -> Result<(), String> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("could not inspect {}: {e}", path.display())),
            Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_file() => {
                return Err(format!("refusing non-regular manifest {}", path.display()));
            }
            Ok(_) => {}
        }
        let parent = path
            .parent()
            .ok_or_else(|| format!("manifest {} has no parent directory", path.display()))?;
        let backup = parent.join(format!(".aurora-{prefix}-{app_id}-{}.bak", next_temp_tag()));
        rename_new(path, &backup)
            .map_err(|e| format!("could not stage manifest {}: {e}", path.display()))?;
        self.staged.push((path.to_path_buf(), backup));
        Ok(())
    }

    fn rollback(&mut self) {
        while let Some((original, backup)) = self.staged.pop() {
            // Never overwrite a newly created manifest at `original`.
            let _ = rename_new(&backup, &original);
        }
    }

    fn commit(mut self) -> Result<(), String> {
        let mut first_err: Option<String> = None;
        for (_, backup) in self.staged.drain(..) {
            if let Err(e) = fs::remove_file(&backup) {
                if let Ok(m) = fs::symlink_metadata(&backup)
                    && !crate::is_symlink_or_reparse(&m)
                {
                    let mut perms = m.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&backup, perms);
                    if let Err(e2) = fs::remove_file(&backup)
                        && first_err.is_none()
                    {
                        first_err = Some(format!("could not remove backup {}: {e2}", backup.display()));
                    }
                } else if first_err.is_none() {
                    first_err = Some(format!("could not remove backup {}: {e}", backup.display()));
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl Drop for ManifestRollback {
    fn drop(&mut self) {
        self.rollback();
    }
}

// VDF permits duplicate keys. A transaction must not pick the first of
// contradictory owners or folders, even when another consumer would.
fn selected_app_state<'a>(doc: &'a vdf::Obj, app_id: AppId, folder: &str) -> Option<&'a vdf::Obj> {
    fn unique<'a>(obj: &'a vdf::Obj, key: &str) -> Option<&'a vdf::Value> {
        let mut found = obj.iter().filter(|(name, _)| name.eq_ignore_ascii_case(key));
        let (_, value) = found.next()?;
        found.next().is_none().then_some(value)
    }
    if app_id == 0 || !crate::is_valid_folder_name(folder) { return None; }
    let app = unique(doc, "AppState")?.as_obj()?;
    let id = unique(app, "appid")?.as_str()?.trim().parse::<AppId>().ok()?;
    let declared = unique(app, "installdir")?.as_str()?;
    let same = if cfg!(windows) { declared.eq_ignore_ascii_case(folder) } else { declared == folder };
    (id == app_id && same).then_some(app)
}

/// True only for an unambiguous manifest belonging to this selected game copy.
pub fn matches_selected_install(text: &str, app_id: AppId, folder: &str) -> bool {
    vdf::parse(text).is_ok_and(|doc| selected_app_state(&doc, app_id, folder).is_some())
}

const UNINSTALL_IDENTITY: &str = "The installed game manifest has changed. Rescan the selected library before uninstalling.";

fn validate_uninstall_manifest(path: &Path, game: &InstalledGame, folder_name: &str) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return if fs::symlink_metadata(&game.install_dir).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                Ok(())
            } else {
                Err(UNINSTALL_IDENTITY.into())
            };
        }
        Err(e) => return Err(format!("could not inspect {}: {e}", path.display())),
        Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_file() => {
            return Err(format!("refusing non-regular manifest {}", path.display()));
        }
        Ok(_) => {}
    }
    const MAX_ACF: u64 = 4 * 1024 * 1024;
    let reader = fs::File::open(path).map_err(|_| UNINSTALL_IDENTITY)?;
    if !reader.metadata().is_ok_and(|m| m.is_file() && (1..=MAX_ACF).contains(&m.len())) {
        return Err(UNINSTALL_IDENTITY.into());
    }
    let mut text = String::new();
    if !reader.take(MAX_ACF + 1).read_to_string(&mut text).is_ok_and(|n| n <= MAX_ACF as usize) {
        return Err(UNINSTALL_IDENTITY.into());
    }
    let doc = vdf::parse(&text).map_err(|_| UNINSTALL_IDENTITY)?;
    let app = selected_app_state(&doc, game.app_id, folder_name).ok_or(UNINSTALL_IDENTITY)?;
    if InstallState::from_flags(app.u64("StateFlags").unwrap_or(0)) == InstallState::Downloading {
        return Err("Wait for the download to finish before modifying this game.".into());
    }
    if manifest_has_music_config(app) {
        ensure_not_soundtrack(game, true, "uninstall")?;
    }
    Ok(())
}

fn check_other_manifest_claims(
    steamapps: &Path,
    app_id: AppId,
    folder_name: &str,
    reject_same_app: bool,
) -> Result<(), String> {
    let entries = match fs::read_dir(steamapps) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not read {}: {e}", steamapps.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("could not read {}: {e}", steamapps.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(id_str) = name.strip_prefix("appmanifest_").and_then(|s| s.strip_suffix(".acf")) else {
            continue;
        };
        let Ok(file_app_id) = id_str.parse::<AppId>() else {
            continue;
        };
        if !reject_same_app && file_app_id == app_id {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
            if reject_same_app && file_app_id == app_id {
                return Err(format!("refusing non-regular manifest {}", path.display()));
            }
            continue;
        }
        if reject_same_app && file_app_id == app_id {
            return Err(format!("destination library already has a manifest for app {app_id}"));
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = vdf::parse(&text) else {
            continue;
        };
        let Some(app) = doc.obj("AppState") else {
            continue;
        };
        let claimed_id = app
            .u64("appid")
            .and_then(|v| AppId::try_from(v).ok())
            .unwrap_or(file_app_id);
        if reject_same_app && claimed_id == app_id {
            return Err(format!("destination library already has a manifest for app {app_id}"));
        }
        if let Some(other_dir) = app.str("installdir") {
            let same_folder = if cfg!(windows) {
                other_dir.eq_ignore_ascii_case(folder_name)
            } else {
                other_dir == folder_name
            };
            if same_folder && claimed_id != app_id {
                return Err(format!(
                    "refusing operation on {folder_name:?}: folder is also claimed by app {claimed_id}"
                ));
            }
        }
    }
    Ok(())
}

fn parse_and_validate_acf_detailed(
    path: &Path,
    expected_app: Option<AppId>,
) -> Result<(AppId, String, String, u64, InstallState, Vec<u8>, bool), String> {
    let _ = ensure_real_file(path, "appmanifest")?;
    let bytes = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{} is not valid UTF-8", path.display()))?;
    let doc = vdf::parse(text).map_err(|e| format!("could not parse {}: {e}", path.display()))?;
    let app = doc.obj("AppState").ok_or_else(|| format!("{} has no AppState section", path.display()))?;
    let app_id = app.u64("appid").and_then(|v| AppId::try_from(v).ok()).ok_or_else(|| format!("{} has no valid appid", path.display()))?;
    if let Some(exp) = expected_app
        && app_id != exp
    {
        return Err(format!("{} appid mismatch (expected {exp}, found {app_id})", path.display()));
    }
    let installdir = app.str("installdir").ok_or_else(|| format!("{} has no installdir", path.display()))?.to_string();
    if !crate::is_valid_folder_name(&installdir) {
        return Err(format!("{} has unsafe installdir {installdir:?}", path.display()));
    }
    let name = app.str("name").filter(|s| !s.is_empty()).unwrap_or("Unknown").to_string();
    let build_id = app.u64("buildid").unwrap_or(0);
    let state = InstallState::from_flags(app.u64("StateFlags").unwrap_or(0));
    let is_music = manifest_has_music_config(app);
    Ok((app_id, name, installdir, build_id, state, bytes, is_music))
}

fn parse_and_validate_acf(path: &Path, expected_app: Option<AppId>) -> Result<(AppId, String, String, u64, InstallState, Vec<u8>), String> {
    let (app_id, name, installdir, build_id, state, bytes, _) = parse_and_validate_acf_detailed(path, expected_app)?;
    Ok((app_id, name, installdir, build_id, state, bytes))
}

fn validate_game_source(game: &InstalledGame) -> Result<ValidatedSource, String> {
    if game.state == InstallState::Downloading {
        return Err("Wait for the download to finish before modifying this game.".into());
    }
    ensure_not_soundtrack(game, false, "move or back up")?;
    ensure_safe_input_path(&game.library, "source library")?;
    ensure_safe_input_path(&game.install_dir, "install folder")?;

    let src_steamapps = game.library.join("steamapps");
    let src_common = src_steamapps.join("common");
    crate::validate_common_child(&src_common, &game.install_dir)?;
    let folder_name = game
        .install_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid install folder name".to_string())?
        .to_string();

    let canon_lib = ensure_real_dir(&game.library, "source library")?;
    let canon_steamapps = ensure_real_dir(&src_steamapps, "source steamapps")?;
    let canon_common = ensure_real_dir(&src_common, "source common")?;
    let canon_dir = ensure_real_dir(&game.install_dir, "install folder")?;

    if canon_steamapps.parent() != Some(canon_lib.as_path())
        || canon_common.parent() != Some(canon_steamapps.as_path())
        || canon_dir.parent() != Some(canon_common.as_path())
    {
        return Err(format!("refusing {}: canonical path escapes {}", game.install_dir.display(), game.library.display()));
    }

    let src_manifest = src_steamapps.join(format!("appmanifest_{}.acf", game.app_id));
    let (_, acf_name, acf_dir, build_id, acf_state, manifest_bytes, is_music) = parse_and_validate_acf_detailed(&src_manifest, Some(game.app_id))?;
    ensure_not_soundtrack(game, is_music, "move or back up")?;
    if acf_state == InstallState::Downloading {
        return Err("Wait for the download to finish before modifying this game.".into());
    }
    let dir_matches = if cfg!(windows) { acf_dir.eq_ignore_ascii_case(&folder_name) } else { acf_dir == folder_name };
    if !dir_matches {
        return Err(format!("manifest installdir {acf_dir:?} does not match {}", game.install_dir.display()));
    }
    let game_tree = walk_dir_no_symlinks(&game.install_dir)?;

    let src_ws = src_steamapps.join("workshop");
    let mut ws_acf = None;
    let mut ws_content = None;
    match fs::symlink_metadata(&src_ws) {
        Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(format!("refusing workshop symlink or non-directory {}", src_ws.display()));
        }
        Ok(_) => {
            let acf_p = src_ws.join(format!("appworkshop_{}.acf", game.app_id));
            match fs::symlink_metadata(&acf_p) {
                Ok(_) => {
                    let _ = ensure_real_file(&acf_p, "workshop manifest")?;
                    let bytes = fs::read(&acf_p).map_err(|e| format!("could not read {}: {e}", acf_p.display()))?;
                    ws_acf = Some((acf_p, bytes));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("could not inspect {}: {e}", acf_p.display())),
            }
            let content_root = src_ws.join("content");
            match fs::symlink_metadata(&content_root) {
                Ok(cm) if crate::is_symlink_or_reparse(&cm) || !cm.is_dir() => {
                    return Err(format!("refusing workshop content symlink {}", content_root.display()));
                }
                Ok(_) => {
                    let app_ws = content_root.join(game.app_id.to_string());
                    match fs::symlink_metadata(&app_ws) {
                        Ok(_) => {
                            let tree = walk_dir_no_symlinks(&app_ws)?;
                            ws_content = Some((app_ws, tree));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(format!("could not inspect {}: {e}", app_ws.display())),
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("could not inspect {}: {e}", content_root.display())),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("could not inspect {}: {e}", src_ws.display())),
    }

    Ok(ValidatedSource {
        folder_name,
        canon_lib,
        canon_common,
        canon_dir,
        src_manifest,
        manifest_bytes,
        build_id,
        game_name: if game.name.is_empty() { acf_name } else { game.name.clone() },
        game_tree,
        ws_acf,
        ws_content,
    })
}

fn copy_walked_tree(
    src_root: &Path,
    dst_root: &Path,
    tree: &WalkedTree,
    progress: &Progress,
) -> Result<(), String> {
    let canon_dst = ensure_real_dir(dst_root, "destination staging folder")?;
    for rel_dir in &tree.dirs {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("Operation cancelled.".into());
        }
        create_dirs_inside(dst_root, &canon_dst, rel_dir)?;
    }
    let mut io_buf = vec![0u8; IO_BUF_BYTES];
    for (rel_file, size, exec) in &tree.files {
        let src_file = src_root.join(rel_file);
        let dst_file = resolve_inside_no_symlinks(dst_root, &canon_dst, rel_file)?;
        if let Some(parent) = rel_file.parent()
            && !parent.as_os_str().is_empty()
        {
            create_dirs_inside(dst_root, &canon_dst, parent)?;
        }
        copy_file_verified_with_buf(&src_file, &dst_file, *size, *exec, progress, &mut io_buf)?;
    }
    Ok(())
}

struct DstTargets {
    dst_steamapps: PathBuf,
    canon_dst_common: PathBuf,
    dst_common: PathBuf,
    dst_dir: PathBuf,
    dst_manifest: PathBuf,
    dst_ws_root: Option<PathBuf>,
    dst_ws_content_parent: Option<PathBuf>,
    dst_ws_acf: Option<PathBuf>,
    dst_ws_content: Option<PathBuf>,
}

fn prepare_dst_targets(
    dst_library: &Path,
    canon_dst_lib: &Path,
    app_id: AppId,
    folder_name: &str,
    has_ws_acf: bool,
    has_ws_content: bool,
) -> Result<DstTargets, String> {
    let (dst_steamapps, canon_dst_steamapps) = ensure_real_subdir(dst_library, canon_dst_lib, "steamapps", "destination steamapps")?;
    prepare_apps_targets(dst_steamapps, canon_dst_steamapps, app_id, folder_name, has_ws_acf, has_ws_content)
}

fn prepare_apps_targets(
    dst_steamapps: PathBuf, canon_dst_steamapps: PathBuf,
    app_id: AppId, folder_name: &str, has_ws_acf: bool, has_ws_content: bool,
) -> Result<DstTargets, String> {
    let (dst_common, canon_dst_common) = ensure_real_subdir(&dst_steamapps, &canon_dst_steamapps, "common", "destination common")?;
    let dst_dir = dst_common.join(folder_name);
    crate::validate_common_child(&dst_common, &dst_dir)?;
    ensure_not_exists_or_symlink(&dst_dir, "destination game folder")?;
    let dst_manifest = dst_steamapps.join(format!("appmanifest_{app_id}.acf"));
    ensure_not_exists_or_symlink(&dst_manifest, "destination appmanifest")?;

    let (dst_ws_root, dst_ws_content_parent, dst_ws_acf, dst_ws_content) = if has_ws_acf || has_ws_content {
        let (ws_root, canon_ws) = ensure_real_subdir(&dst_steamapps, &canon_dst_steamapps, "workshop", "destination workshop")?;
        let acf_dst = if has_ws_acf {
            let p = ws_root.join(format!("appworkshop_{app_id}.acf"));
            ensure_not_exists_or_symlink(&p, "destination workshop manifest")?;
            Some(p)
        } else {
            None
        };
        let (content_parent, content_dst) = if has_ws_content {
            let (cp, _) = ensure_real_subdir(&ws_root, &canon_ws, "content", "destination workshop content")?;
            let cd = cp.join(app_id.to_string());
            ensure_not_exists_or_symlink(&cd, "destination workshop folder")?;
            (Some(cp), Some(cd))
        } else {
            (None, None)
        };
        (Some(ws_root), content_parent, acf_dst, content_dst)
    } else {
        (None, None, None, None)
    };

    Ok(DstTargets {
        dst_steamapps,
        canon_dst_common,
        dst_common,
        dst_dir,
        dst_manifest,
        dst_ws_root,
        dst_ws_content_parent,
        dst_ws_acf,
        dst_ws_content,
    })
}

// Tags can repeat after a process restart. A name alone never authorizes
// removing an interrupted operation's files. Track exclusive creation and
// forget each temporary name as soon as it has been published.
#[derive(Default)]
struct Created(
    Vec<PathBuf>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    Vec<(PathBuf, fs::File)>,
);
impl Created {
    fn create<T>(&mut self, path: &Path, result: std::io::Result<T>) -> std::io::Result<T> {
        let value = result?;
        self.0.push(path.to_owned());
        Ok(value)
    }
    fn publish(&mut self, src: &Path, dst: &Path) -> std::io::Result<()> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let pinned = fs::File::open(src)?;
        rename_new(src, dst)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.1.push((dst.to_owned(), pinned));
        self.0.retain(|p| p != src);
        Ok(())
    }
    fn rollback(&self, path: &Path, directory: bool) {
        // A late manifest collision does not authorize removing a replacement
        // at the previously published name. Keep the old inode pinned.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::os::unix::fs::MetadataExt;
            let Some((_, pin)) = self.1.iter().find(|(p, _)| p == path) else { return };
            let (Ok(old), Ok(now)) = (pin.metadata(), fs::symlink_metadata(path)) else { return };
            if old.dev() != now.dev() || old.ino() != now.ino() || now.is_dir() != directory {
                return;
            }
        }
        if directory {
            let _ = remove_tree_safe(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
    fn owns(&self, path: &Path) -> bool {
        self.0.iter().any(|p| p == path)
    }
}

#[test]
fn stage_names_must_be_exclusively_created() {
    let mut created = Created::default();
    let a = Path::new("stage");
    let b = Path::new("other");
    created.create(a, Ok(())).unwrap();
    for kind in [
        std::io::ErrorKind::AlreadyExists,
        std::io::ErrorKind::PermissionDenied,
    ] {
        assert!(created.create::<()>(b, Err(kind.into())).is_err());
        assert!(!created.owns(b));
    }
    assert!(created.owns(a));
}

struct StagedInstall {
    created: Created,
    stage_game: PathBuf,
    stage_ws: Option<PathBuf>,
    stage_ws_acf: Option<PathBuf>,
    stage_manifest: PathBuf,
}

// A concurrent install or another launcher can create a destination between
// validation and publication. Never overwrite it, even during a rollback.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn rename_new(src: &Path, dst: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn rename_new(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dst) {
        Ok(_) => return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::rename(src, dst)
}

impl StagedInstall {
    fn cleanup_cancelled_move(&self) -> Result<(), String> {
        self.cleanup();
        for path in [Some(&self.stage_game), self.stage_ws.as_ref(), self.stage_ws_acf.as_ref(), Some(&self.stage_manifest)].into_iter().flatten() {
            // Never delete a replacement or treat permission errors as cleanup.
            match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return Err("Move stopped, but temporary files could not be verified as removed. Check both libraries.".into()),
            }
        }
        Ok(())
    }

    fn new(targets: &DstTargets, prefix: &str, app_id: AppId, has_ws_content: bool, has_ws_acf: bool) -> Self {
        let tag = next_temp_tag();
        Self {
            created: Created::default(),
            stage_game: targets.dst_common.join(format!(".aurora-{prefix}-{app_id}-{tag}")),
            stage_ws: targets.dst_ws_content_parent.as_ref().filter(|_| has_ws_content).map(|p| p.join(format!(".aurora-{prefix}-ws-{app_id}-{tag}"))),
            stage_ws_acf: targets.dst_ws_root.as_ref().filter(|_| has_ws_acf).map(|p| p.join(format!(".aurora-{prefix}-wsacf-{app_id}-{tag}.tmp"))),
            stage_manifest: targets.dst_steamapps.join(format!(".aurora-{prefix}-acf-{app_id}-{tag}.tmp")),
        }
    }

    fn cleanup(&self) {
        if self.created.owns(&self.stage_game) { let _ = remove_tree_safe(&self.stage_game); }
        if let Some(p) = &self.stage_ws {
            if self.created.owns(p) { let _ = remove_tree_safe(p); }
        }
        if let Some(p) = &self.stage_ws_acf {
            if self.created.owns(p) { let _ = fs::remove_file(p); }
        }
        if self.created.owns(&self.stage_manifest) { let _ = fs::remove_file(&self.stage_manifest); }
    }

    fn commit(mut self, targets: &DstTargets) -> Result<(), String> {
        if let Err(e) = self.created.publish(&self.stage_game, &targets.dst_dir) {
            self.cleanup();
            return Err(format!("could not finalize {}: {e}", targets.dst_dir.display()));
        }
        if let (Some(sws), Some(dws)) = (&self.stage_ws, &targets.dst_ws_content)
            && let Err(e) = self.created.publish(sws, dws)
        {
            self.created.rollback(&targets.dst_dir, true);
            self.cleanup();
            return Err(format!("could not finalize workshop {}: {e}", dws.display()));
        }
        if let (Some(sws_acf), Some(dws_acf)) = (&self.stage_ws_acf, &targets.dst_ws_acf)
            && let Err(e) = self.created.publish(sws_acf, dws_acf)
        {
            if let Some(dws) = &targets.dst_ws_content {
                self.created.rollback(dws, true);
            }
            self.created.rollback(&targets.dst_dir, true);
            self.cleanup();
            return Err(format!("could not finalize workshop manifest {}: {e}", dws_acf.display()));
        }
        if let Err(e) = self.created.publish(&self.stage_manifest, &targets.dst_manifest) {
            if let Some(dws_acf) = &targets.dst_ws_acf {
                self.created.rollback(dws_acf, false);
            }
            if let Some(dws) = &targets.dst_ws_content {
                self.created.rollback(dws, true);
            }
            self.created.rollback(&targets.dst_dir, true);
            self.cleanup();
            return Err(format!("could not finalize manifest {}: {e}", targets.dst_manifest.display()));
        }
        Ok(())
    }
}

// The final volume probe can outlive a rename of a temporary entry. Keep
// the actual objects alive through that probe, before either cleanup or
// publication. This is specific to moves; restore uses its own staging.
#[derive(Default)]
struct MovePins {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    entries: Vec<(PathBuf, fs::File)>,
}

impl MovePins {
    fn directory(&mut self, created: &mut Created, path: &Path) -> Result<PathBuf, String> {
        created.create(path, fs::create_dir(path)).map_err(|e| format!("could not create staging dir {}: {e}", path.display()))?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::os::fd::AsRawFd;
            let pin = open_move_directory(path)?;
            // The final dot lets the ordinary no-symlink directory check
            // inspect the directory itself rather than the procfs link.
            let anchor = PathBuf::from(format!("/proc/self/fd/{}/.", pin.as_raw_fd()));
            self.entries.push((path.to_owned(), pin));
            Ok(anchor)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        Ok(path.to_owned())
    }

    fn manifest(&mut self, created: &mut Created, path: &Path, bytes: &[u8]) -> Result<(), String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let file = created.create(path, fs::OpenOptions::new().create_new(true).write(true).open(path))
                .map_err(|e| format!("could not create {}: {e}", path.display()))?;
            // Retain the exclusive handle even if a full disk interrupts write or sync.
            self.entries.push((path.to_owned(), file));
            let (_, pin) = self.entries.last_mut().ok_or(MOVE_CHANGED)?;
            pin.write_all(bytes).and_then(|_| pin.sync_all()).map_err(|e| e.to_string())?;
            let (len, digest) = sha256_file(path)?;
            if len != bytes.len() as u64 || digest != hex_encode(&Sha256::digest(bytes)) {
                return Err(MOVE_CHANGED.into());
            }
            Ok(())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        write_tracked(path, bytes, created).map(|_| ())
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn matches(pin: &fs::File, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let (Ok(original), Ok(now)) = (pin.metadata(), fs::symlink_metadata(path)) else { return false };
        !crate::is_symlink_or_reparse(&now)
            && original.dev() == now.dev() && original.ino() == now.ino()
            && original.file_type() == now.file_type()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn snapshot(&self, created: &Created) -> Result<[u8; 32], String> {
        if created.0.len() != self.entries.len() { return Err(MOVE_CHANGED.into()); }
        let mut hash = Sha256::new();
        for (path, pin) in &self.entries {
            if !created.owns(path) || !Self::matches(pin, path) { return Err(MOVE_CHANGED.into()); }
            record_move(&mut hash, &pin.metadata().map_err(|_| MOVE_CHANGED)?, false);
        }
        Ok(hash.finalize().into())
    }
}

// Reserve one private directory so a repeated process/tag cannot authorize
// cleanup of another operation's temporary files.
fn publish_move_acf(published: &mut Created, tmp: &Path, bytes: &[u8], dst: &Path) -> Result<(), String> {
    fs::create_dir(tmp).map_err(|e| format!("could not reserve {}: {e}", tmp.display()))?;
    let file = tmp.join("manifest");
    let result = write_bytes_new_verified(&file, bytes)
        .and_then(|_| published.publish(&file, dst).map_err(|e| e.to_string()));
    if result.is_err() { let _ = fs::remove_file(file); }
    let _ = fs::remove_dir(tmp);
    result
}

// A late main-manifest collision is not permission to remove somebody
// else's Workshop manifest, even when it has the expected name and size.
fn rollback_move_acf(published: &Created, path: &Path, expected: &[u8]) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let Some((_, pin)) = published.1.iter().find(|(p, _)| p == path) else { return };
        let mut bytes = Vec::new();
        if pin.take(expected.len() as u64 + 1).read_to_end(&mut bytes).is_err() || bytes != expected {
            return;
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = expected;
    published.rollback(path, false);
}

const MOVE_CHANGED: &str = "Files changed during the move. Check both libraries before trying again.";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn sync_move_directories(src: &ValidatedSource, targets: &DstTargets) -> Result<(), String> {
    let sync = |dir: &Path| {
        ensure_real_dir(dir, "move destination")?;
        fs::File::open(dir).and_then(|file| file.sync_all())
            .map_err(|e| format!("could not sync {}: {e}", dir.display()))
    };
    let tree = |root: &Path, list: &WalkedTree| {
        for rel in list.dirs.iter().rev() { sync(&root.join(rel))?; }
        sync(root)
    };
    tree(&targets.dst_dir, &src.game_tree)?;
    if let Some((_, list)) = &src.ws_content {
        tree(targets.dst_ws_content.as_deref().ok_or(MOVE_CHANGED)?, list)?;
    }
    if let Some(p) = &targets.dst_ws_content_parent { sync(p)?; }
    if let Some(p) = &targets.dst_ws_root { sync(p)?; }
    sync(&targets.dst_common)?;
    // The root can be our own /proc/self/fd/N anchor, unlike its children.
    fs::File::open(&targets.dst_steamapps).and_then(|file| file.sync_all())
        .map_err(|e| format!("could not sync {}: {e}", targets.dst_steamapps.display()))
}

fn check_move_manifests(src: &ValidatedSource, targets: &DstTargets) -> Result<(), String> {
    let same = |path: &Path, expected: &[u8]| -> Result<(), String> {
        ensure_real_file(path, "manifest")?;
        if fs::read(path).map_err(|e| e.to_string())? != expected {
            return Err(MOVE_CHANGED.into());
        }
        Ok(())
    };
    same(&src.src_manifest, &src.manifest_bytes)?;
    same(&targets.dst_manifest, &src.manifest_bytes)?;
    if let Some((path, bytes)) = &src.ws_acf {
        same(path, bytes)?;
        same(targets.dst_ws_acf.as_deref().ok_or(MOVE_CHANGED)?, bytes)?;
    }
    Ok(())
}

const MOVE_CANCELLED_UNPUBLISHED: &str = "Operation cancelled.";
const MOVE_COPY_CANCELLED: &str = "Move canceled after copying. The source was kept. Check both libraries before trying again.";

// Metadata supplements the byte comparison. Remember one digest per pair,
// not a second set of paths or open descriptors for a large installation.
struct MoveStamp {
    digest: [u8; 32],
    shared: bool,
}

fn move_metadata(path: &Path, file: bool) -> Result<fs::Metadata, String> {
    let m = fs::symlink_metadata(path).map_err(|e| format!("{MOVE_CHANGED} {e}"))?;
    let right_type = if file { m.is_file() } else { m.is_dir() };
    if crate::is_symlink_or_reparse(&m) || !right_type {
        return Err(MOVE_CHANGED.into());
    }
    Ok(m)
}

fn record_move(hash: &mut Sha256, m: &fs::Metadata, shared: bool) {
    hash.update(m.len().to_le_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        hash.update(m.dev().to_le_bytes());
        hash.update(m.ino().to_le_bytes());
        hash.update(m.mtime().to_le_bytes());
        hash.update(m.mtime_nsec().to_le_bytes());
        if !shared {
            hash.update(m.ctime().to_le_bytes());
            hash.update(m.ctime_nsec().to_le_bytes());
        }
    }
    #[cfg(not(unix))]
    {
        let _ = shared;
        if let Ok(modified) = m.modified()
            && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
        {
            hash.update(dur.as_secs().to_le_bytes());
            hash.update(dur.subsec_nanos().to_le_bytes());
        }
    }
}

fn move_pair(from: &fs::Metadata, to: &fs::Metadata, shared: bool) -> MoveStamp {
    let mut hash = Sha256::new();
    record_move(&mut hash, from, shared);
    record_move(&mut hash, to, false);
    MoveStamp { digest: hash.finalize().into(), shared }
}

fn check_pair(from: &Path, to: &Path, expected: &MoveStamp) -> Result<(), String> {
    let current = move_pair(&move_metadata(from, true)?, &move_metadata(to, true)?, expected.shared);
    // Unlinking another name of this same inode changes ctime. In that
    // case check bytes again, without accepting a replacement inode.
    if current.digest != expected.digest
        || ((expected.shared || !cfg!(unix)) && sha256_file(from)? != sha256_file(to)?)
    {
        return Err(MOVE_CHANGED.into());
    }
    Ok(())
}

fn move_revision(
    src: &ValidatedSource, game: &InstalledGame, targets: &DstTargets, mut remember: impl FnMut(MoveStamp),
) -> Result<[u8; 32], String> {
    let mut hash = Sha256::new();
    let mut tree = |from: &Path, to: &Path, list: &WalkedTree| -> Result<(), String> {
        for base in [from, to] {
            record_move(&mut hash, &move_metadata(base, false)?, false);
            for rel in &list.dirs {
                record_move(&mut hash, &move_metadata(&base.join(rel), false)?, false);
            }
        }
        for (rel, _, _) in &list.files {
            let source = move_metadata(&from.join(rel), true)?;
            let copy = move_metadata(&to.join(rel), true)?;
            record_move(&mut hash, &source, false);
            record_move(&mut hash, &copy, false);
            #[cfg(unix)]
            let shared = std::os::unix::fs::MetadataExt::nlink(&source) > 1;
            #[cfg(not(unix))]
            let shared = false;
            remember(move_pair(&source, &copy, shared));
        }
        Ok(())
    };
    tree(&game.install_dir, &targets.dst_dir, &src.game_tree)?;
    if let Some((from, list)) = &src.ws_content {
        tree(from, targets.dst_ws_content.as_deref().ok_or(MOVE_CHANGED)?, list)?;
    }
    Ok(hash.finalize().into())
}

// A game may save progress during a long copy. Compare the current bytes,
// including same-length edits, before deleting anything on the source volume.
fn check_move_tree(from: &Path, to: &Path, expected: &WalkedTree, progress: &Progress) -> Result<(), String> {
    if progress.move_cancelled() { return Err(MOVE_COPY_CANCELLED.into()); }
    let current = walk_dir_no_symlinks(from)?;
    if current.dirs != expected.dirs || current.files != expected.files {
        return Err(MOVE_CHANGED.into());
    }
    let target = ensure_real_dir(to, "moved game")?;
    let mut a = vec![0u8; IO_BUF_BYTES];
    let mut b = vec![0u8; IO_BUF_BYTES];
    for (rel, size, _) in &expected.files {
        if progress.move_cancelled() { return Err(MOVE_COPY_CANCELLED.into()); }
        let dst = resolve_inside_no_symlinks(to, &target, rel)?;
        ensure_real_file(&dst, "moved file")?;
        let mut source = fs::File::open(from.join(rel)).map_err(|e| e.to_string())?;
        let mut copy = fs::File::open(dst).map_err(|e| e.to_string())?;
        let mut left = *size;
        while left > 0 {
            if progress.move_cancelled() { return Err(MOVE_COPY_CANCELLED.into()); }
            let n = left.min(IO_BUF_BYTES as u64) as usize;
            source.read_exact(&mut a[..n]).map_err(|e| e.to_string())?;
            copy.read_exact(&mut b[..n]).map_err(|e| e.to_string())?;
            if a[..n] != b[..n] { return Err(MOVE_CHANGED.into()); }
            left -= n as u64;
        }
        if source.read(&mut a[..1]).map_err(|e| e.to_string())? != 0
            || copy.read(&mut b[..1]).map_err(|e| e.to_string())? != 0
        {
            return Err(MOVE_CHANGED.into());
        }
    }
    Ok(())
}

// Never recursively delete entries which arrived after the original walk.
fn remove_moved_files(
    root: &Path, tree: &WalkedTree, destination: &Path, stamps: &[MoveStamp],
    check: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let canonical = ensure_real_dir(root, "source folder")?;
    for (i, (rel, _, _)) in tree.files.iter().enumerate() {
        let path = resolve_inside_no_symlinks(root, &canonical, rel)?;
        // The source or its verified copy can change while deleting earlier
        // entries. Do not unlink a late replacement or the last readable copy.
        // A detached card may still be readable via the pinned fd. Recheck
        // the live selection between batches as well as the individual files.
        if i % 512 == 0 { check()?; }
        check_pair(&path, &destination.join(rel), stamps.get(i).ok_or(MOVE_CHANGED)?)?;
        if fs::remove_file(&path).is_err() {
            if let Ok(m) = fs::symlink_metadata(&path)
                && !crate::is_symlink_or_reparse(&m)
            {
                let mut perms = m.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                let _ = fs::set_permissions(&path, perms);
            }
            fs::remove_file(&path).map_err(|e| format!("{MOVE_CHANGED} {e}"))?;
        }
    }
    for rel in tree.dirs.iter().rev() {
        let path = resolve_inside_no_symlinks(root, &canonical, rel)?;
        fs::remove_dir(path).map_err(|e| format!("{MOVE_CHANGED} {e}"))?;
    }
    fs::remove_dir(root).map_err(|e| format!("{MOVE_CHANGED} {e}"))
}

// A rename alone cannot prove that all files we started with are still
// available. Verify both trees before retiring either source manifest.
fn check_renamed_tree(root: &Path, expected: &WalkedTree) -> Result<(), String> {
    let actual = walk_dir_no_symlinks(root)?;
    if actual.dirs != expected.dirs || actual.files != expected.files {
        return Err(MOVE_CHANGED.into());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn check_move_mounts(game: &InstalledGame, dst_library: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let folder = game.install_dir.file_name().ok_or(MOVE_CHANGED)?;
    let table = fs::read("/proc/self/mountinfo").map_err(|_| MOVE_CHANGED)?;
    for library in [&game.library as &Path, dst_library] {
        let apps = library.canonicalize().map_err(|_| MOVE_CHANGED)?.join("steamapps");
        let paths = [
            apps.join("common").join(folder),
            apps.join(format!("appmanifest_{}.acf", game.app_id)),
            apps.join("workshop/content").join(game.app_id.to_string()),
            apps.join(format!("workshop/appworkshop_{}.acf", game.app_id)),
        ];
        let entries = paths.each_ref().map(|p| p.as_os_str().as_bytes());
        crate::odin_storage::check_move_paths(&table, apps.as_os_str().as_bytes(), &entries)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// The selected target must itself be measurable. Walking to an existing
// parent of a vanished mount would authorize a different volume.
fn check_move_capacity(required: u64, available: Option<u64>) -> Result<(), String> {
    match available {
        None => Err("Cannot check free space on the destination library. Reconnect its drive and retry the move.".into()),
        Some(free) if free == 0 || free < required => Err(format!(
            "Not enough free space in destination library (need {required} bytes, {free} available)."
        )),
        Some(_) => Ok(()),
    }
}

/// Move an installed game (plus its manifest and any workshop content) to `dst_library`.
pub fn move_game(game: &InstalledGame, dst_library: &Path, progress: &Progress) -> Result<MoveReport, String> {
    move_game_impl(game, dst_library, progress, true)
}

fn move_game_impl(game: &InstalledGame, dst_library: &Path, progress: &Progress, allow_rename: bool) -> Result<MoveReport, String> {
    move_game_checked(game, dst_library, progress, allow_rename, |_| Ok(()))
}

/// Run the caller's storage check at transitions that can publish or remove files.
#[derive(Clone, Copy)]
pub enum MoveStep { Prepare, Copy(u64), Renamed, Copied }

pub fn move_game_checked(
    game: &InstalledGame, dst_library: &Path, progress: &Progress, allow_rename: bool,
    check: impl Fn(MoveStep) -> Result<(), String>,
) -> Result<MoveReport, String> {
    progress.finish_move(move_between(game, dst_library, progress, allow_rename, None, check))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn move_game_locked(
    game: &InstalledGame, dst_library: &Path, progress: &Progress,
    from: &fs::File, to: &fs::File, check: impl Fn(MoveStep) -> Result<(), String>,
) -> Result<MoveReport, String> {
    use std::os::fd::AsRawFd;
    let anchor = |dir: &fs::File| PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    progress.finish_move(move_between(game, dst_library, progress, true, Some((&anchor(from), &anchor(to))), check))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn open_move_directory(path: &Path) -> Result<fs::File, String> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pin = fs::File::from(open(path, flags, Mode::empty()).map_err(|e| e.to_string())?);
    if !MovePins::matches(&pin, path) { return Err(MOVE_CHANGED.into()); }
    Ok(pin)
}

// Keep the validated source across mount checks and the switch to the
// caller's steamapps descriptor. A path alone may now name another copy.
struct MoveDirectory {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pin: fs::File,
}

impl MoveDirectory {
    fn capture(path: &Path) -> Result<Self, String> {
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = path;
        Ok(Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            pin: open_move_directory(path)?,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        return MovePins::matches(&self.pin, path);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = path; true }
    }

    fn read_root(&self, fallback: &Path) -> PathBuf {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::os::fd::AsRawFd;
            let _ = fallback;
            PathBuf::from(format!("/proc/self/fd/{}", self.pin.as_raw_fd()))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        fallback.to_owned()
    }
}

fn move_between(
    game: &InstalledGame, dst_library: &Path, progress: &Progress, allow_rename: bool,
    anchors: Option<(&Path, &Path)>, check: impl Fn(MoveStep) -> Result<(), String>,
) -> Result<MoveReport, String> {
    // Check before walking, then at every volume recheck, including the
    // last one immediately before source cleanup.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let check = |step| {
        check(step)?;
        check_move_mounts(game, dst_library)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    check_move_mounts(game, dst_library)?;
    let mut src = validate_game_source(game)?;
    let original = MoveDirectory::capture(&game.install_dir)?;
    let original_ws = src.ws_content.as_ref().map(|(dir, _)| MoveDirectory::capture(dir)).transpose()?;
    ensure_safe_input_path(dst_library, "destination library")?;
    let canon_dst_lib = ensure_real_dir(dst_library, "destination library")?;
    if canon_dst_lib == src.canon_lib {
        return Err("Source and destination library folders are the same.".into());
    }
    let src_canon_apps = src.canon_lib.join("steamapps");
    let dst_canon_apps = canon_dst_lib.join("steamapps");
    if canon_dst_lib.starts_with(&src.canon_dir)
        || src.canon_dir.starts_with(&canon_dst_lib)
        || canon_dst_lib.starts_with(&src_canon_apps)
        || src.canon_lib.starts_with(&dst_canon_apps)
    {
        return Err("Destination library overlaps with the game folder.".into());
    }

    check(MoveStep::Prepare)?;
    let mut anchored;
    let (game, targets) = if let Some((from, to)) = anchors {
        let dst_apps = canon_dst_lib.join("steamapps");
        if from.canonicalize().map_err(|e| e.to_string())? != src.canon_lib.join("steamapps")
            || to.canonicalize().map_err(|e| e.to_string())? != dst_apps
        {
            return Err(MOVE_CHANGED.into());
        }
        anchored = game.clone();
        anchored.install_dir = from.join("common").join(&src.folder_name);
        src.src_manifest = from.join(format!("appmanifest_{}.acf", game.app_id));
        let workshop = from.join("workshop");
        if let Some((path, _)) = &mut src.ws_acf {
            *path = workshop.join(format!("appworkshop_{}.acf", game.app_id));
        }
        if let Some((path, _)) = &mut src.ws_content {
            *path = workshop.join("content").join(game.app_id.to_string());
        }
        let targets = prepare_apps_targets(to.to_owned(), dst_apps, game.app_id, &src.folder_name,
            src.ws_acf.is_some(), src.ws_content.is_some())?;
        (&anchored, targets)
    } else {
        let targets = prepare_dst_targets(dst_library, &canon_dst_lib, game.app_id, &src.folder_name,
            src.ws_acf.is_some(), src.ws_content.is_some())?;
        (game, targets)
    };
    let check_source = || -> Result<(), String> {
        if !original.matches(&game.install_dir) { return Err(MOVE_CHANGED.into()); }
        if let Some((dir, _)) = &src.ws_content && !original_ws.as_ref().is_some_and(|ws| ws.matches(dir)) {
            return Err(MOVE_CHANGED.into());
        }
        Ok(())
    };
    check_source()?;
    check_other_manifest_claims(&targets.dst_steamapps, game.app_id, &src.folder_name, true)?;
    let has_ws = src.ws_acf.is_some() || src.ws_content.is_some();

    let ws_bytes = src.ws_content.as_ref().map_or(0, |(_, t)| t.total_bytes);
    let acf_bytes = src.manifest_bytes.len() as u64 + src.ws_acf.as_ref().map_or(0, |(_, b)| b.len() as u64);
    let total_bytes = src.game_tree.total_bytes.saturating_add(ws_bytes).saturating_add(acf_bytes);
    progress.total_bytes.store(total_bytes.max(1), Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);

    if progress.move_cancelled() {
        return Err(MOVE_CANCELLED_UNPUBLISHED.into());
    }

    let files_moved = src.game_tree.files.len() + src.ws_content.as_ref().map_or(0, |(_, t)| t.files.len());

    let ws_same_fs = targets
        .dst_ws_content_parent
        .as_ref()
        .is_none_or(|p| same_filesystem(&src.canon_common, p));

    // Fast path on the same filesystem: atomic rename after full source validation.
    if allow_rename && same_filesystem(&src.canon_common, &targets.canon_dst_common) && ws_same_fs {
        check(MoveStep::Prepare)?;
        check_source()?;
        if !progress.enter_move_phase(MovePhase::Committing) {
            return Err(MOVE_CANCELLED_UNPUBLISHED.into());
        }
        match rename_new(&game.install_dir, &targets.dst_dir) {
            Ok(()) => {
                let res = (|| -> Result<(), String> {
                    if let (Some((src_ws_dir, _)), Some(dst_ws_dir)) = (&src.ws_content, &targets.dst_ws_content)
                        && let Err(e) = rename_new(src_ws_dir, dst_ws_dir)
                    {
                        let _ = rename_new(&targets.dst_dir, &game.install_dir);
                        return Err(format!("could not move workshop content: {e}"));
                    }
                    let mut published = Created::default();
                    if let (Some((_, ws_bytes)), Some(dst_acf_p)) = (&src.ws_acf, &targets.dst_ws_acf) {
                        let tmp = targets.dst_ws_root.as_ref().unwrap().join(format!(".aurora-move-wsacf-{}.tmp", next_temp_tag()));
                        if let Err(e) = publish_move_acf(&mut published, &tmp, ws_bytes, dst_acf_p) {
                            if let (Some((src_ws_dir, _)), Some(dst_ws_dir)) = (&src.ws_content, &targets.dst_ws_content) {
                                let _ = rename_new(dst_ws_dir, src_ws_dir);
                            }
                            let _ = rename_new(&targets.dst_dir, &game.install_dir);
                            return Err(e);
                        }
                    }
                    let tmp_acf = targets.dst_steamapps.join(format!(".aurora-move-acf-{}.tmp", next_temp_tag()));
                    if let Err(e) = publish_move_acf(&mut published, &tmp_acf, &src.manifest_bytes, &targets.dst_manifest) {
                        if let (Some((_, bytes)), Some(path)) = (&src.ws_acf, &targets.dst_ws_acf) {
                            rollback_move_acf(&published, path, bytes);
                        }
                        if let (Some((src_ws_dir, _)), Some(dst_ws_dir)) = (&src.ws_content, &targets.dst_ws_content) {
                            let _ = rename_new(dst_ws_dir, src_ws_dir);
                        }
                        let _ = rename_new(&targets.dst_dir, &game.install_dir);
                        return Err(e);
                    }
                    // Keep BOTH source manifests until the new main manifest is
                    // durable and the originally selected volumes still match.
                    check(MoveStep::Renamed)?;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        sync_move_directories(&src, &targets)?;
                        check(MoveStep::Renamed)?;
                    }
                    check_renamed_tree(&targets.dst_dir, &src.game_tree)?;
                    if let Some((_, tree)) = &src.ws_content {
                        check_renamed_tree(targets.dst_ws_content.as_deref().ok_or(MOVE_CHANGED)?, tree)?;
                    }
                    parse_and_validate_acf(&targets.dst_manifest, Some(game.app_id))?;
                    check_move_manifests(&src, &targets)?;
                    let mut retire = ManifestRollback::default();
                    if let Some((old, _)) = &src.ws_acf {
                        retire
                            .stage(old, "retire-wsacf", game.app_id)
                            .map_err(|e| format!("moved game, but could not remove {}: {e}", old.display()))?;
                    }
                    retire
                        .stage(&src.src_manifest, "retire-acf", game.app_id)
                        .map_err(|e| format!("could not remove old manifest {}: {e}", src.src_manifest.display()))?;
                    retire.commit()?;
                    Ok(())
                })();
                res?;
                progress.done_bytes.store(total_bytes.max(1), Ordering::Relaxed);
                return Ok(MoveReport {
                    app_id: game.app_id,
                    from_library: game.library.clone(),
                    to_library: dst_library.to_path_buf(),
                    new_install_dir: dst_library.join("steamapps/common").join(&src.folder_name),
                    bytes_moved: total_bytes,
                    files_moved,
                    workshop_moved: has_ws,
                    used_rename: true,
                });
            }
            Err(e) if is_cross_device_err(&e) => {}
            Err(e) => return Err(format!("could not move {}: {e}", game.install_dir.display())),
        }
    }

    check(MoveStep::Copy(total_bytes))?;
    check_source()?;
    // An EXDEV on the fast path published nothing. The copy can be stopped again.
    if !progress.enter_move_phase(MovePhase::Copying) {
        return Err(MOVE_CANCELLED_UNPUBLISHED.into());
    }
    // Cross-filesystem path: check free space, copy & SHA-256 verify in staging, swap, then remove source.
    check_move_capacity(total_bytes, fs4::available_space(&targets.canon_dst_common).ok())?;

    let mut staged = StagedInstall::new(&targets, "move", game.app_id, src.ws_content.is_some(), src.ws_acf.is_some());
    let mut pins = MovePins::default();
    let stage_res = (|| -> Result<(), String> {
        let root = pins.directory(&mut staged.created, &staged.stage_game)?;
        copy_walked_tree(&original.read_root(&game.install_dir), &root, &src.game_tree, progress)?;

        if let (Some((src_ws_dir, ws_tree)), Some(sws)) = (&src.ws_content, &staged.stage_ws) {
            let root = pins.directory(&mut staged.created, sws)?;
            let source = original_ws.as_ref().ok_or(MOVE_CHANGED)?.read_root(src_ws_dir);
            copy_walked_tree(&source, &root, ws_tree, progress)?;
        }
        if let (Some((_, ws_bytes)), Some(sws_acf)) = (&src.ws_acf, &staged.stage_ws_acf) {
            pins.manifest(&mut staged.created, sws_acf, ws_bytes)?;
            progress.done_bytes.fetch_add(ws_bytes.len() as u64, Ordering::Relaxed);
        }
        pins.manifest(&mut staged.created, &staged.stage_manifest, &src.manifest_bytes)?;
        progress.done_bytes.fetch_add(src.manifest_bytes.len() as u64, Ordering::Relaxed);
        Ok(())
    })();

    // A failure to identify our entries is not permission to delete them.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let before = pins.snapshot(&staged.created)?;
    check(MoveStep::Prepare)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if before != pins.snapshot(&staged.created)? {
        return Err(MOVE_CHANGED.into());
    }
    // If the source vanished, even a cancelled transfer may now hold
    // the only remaining copy. Do not publish it or discard it.
    check_source()?;
    if let Err(e) = stage_res {
        if e == MOVE_CANCELLED_UNPUBLISHED {
            staged.cleanup_cancelled_move()?;
        } else {
            staged.cleanup();
        }
        return Err(e);
    }

    if !progress.enter_move_phase(MovePhase::Publishing) {
        staged.cleanup_cancelled_move()?;
        return Err(MOVE_CANCELLED_UNPUBLISHED.into());
    }
    staged.commit(&targets)?;

    // Verify destination manifest parses cleanly before removing source.
    if let Err(e) = parse_and_validate_acf(&targets.dst_manifest, Some(game.app_id)) {
        return Err(format!("destination verification failed: {e}"));
    }

    check(MoveStep::Copied)?;
    check_source()?;
    check_move_manifests(&src, &targets)?;
    if !progress.enter_move_phase(MovePhase::CopiedSourceRetained) {
        return Err(MOVE_COPY_CANCELLED.into());
    }
    let mut stamps = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    sync_move_directories(&src, &targets)?;
    stamps.try_reserve_exact(files_moved).map_err(|e| format!("{MOVE_CHANGED} {e}"))?;
    let revision = move_revision(&src, game, &targets, |stamp| stamps.push(stamp))?;
    let verification = (|| -> Result<(), String> {
        check_move_tree(&game.install_dir, &targets.dst_dir, &src.game_tree, progress)?;
        if let Some((path, tree)) = &src.ws_content {
            check_move_tree(path, targets.dst_ws_content.as_deref().ok_or(MOVE_CHANGED)?, tree, progress)?;
        }
        Ok(())
    })();
    // Recheck both original copies before claiming a post-publication Stop retained the source.
    if verification.as_ref().is_err_and(|error| error == MOVE_COPY_CANCELLED) {
        check(MoveStep::Copied)?;
        check_source()?;
        check_move_manifests(&src, &targets)?;
    }
    verification?;
    check(MoveStep::Copied)?;
    check_source()?;
    if revision != move_revision(&src, game, &targets, |_| {})? { return Err(MOVE_CHANGED.into()); }
    check_move_manifests(&src, &targets)?;
    if stamps.len() != files_moved { return Err(MOVE_CHANGED.into()); }
    if !progress.enter_move_phase(MovePhase::Committing) {
        return Err(MOVE_COPY_CANCELLED.into());
    }
    let (game_stamps, workshop_stamps) = stamps.split_at(src.game_tree.files.len());
    // After Workshop cleanup its source root should no longer exist.
    // Continue checking the main folder while processing subsequent batches.
    let still_copied = || {
        check(MoveStep::Copied)?;
        if !original.matches(&game.install_dir) { return Err(MOVE_CHANGED.into()); }
        check_move_manifests(&src, &targets)
    };
    if let Some((path, tree)) = &src.ws_content {
        remove_moved_files(path, tree, targets.dst_ws_content.as_deref().ok_or(MOVE_CHANGED)?, workshop_stamps, || {
            still_copied()?;
            check_source()
        })?;
    }
    remove_moved_files(&game.install_dir, &src.game_tree, &targets.dst_dir, game_stamps, &still_copied)?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // The source directory is now vacant, just as after a rename.
        // Recheck both live libraries before retiring either old manifest.
        check(MoveStep::Renamed)?;
        check_move_manifests(&src, &targets)?;
    }
    let mut retire = ManifestRollback::default();
    if let Some((path, _)) = &src.ws_acf {
        retire
            .stage(path, "retire-wsacf", game.app_id)
            .map_err(|e| format!("moved game, but could not remove {}: {e}", path.display()))?;
    }
    retire
        .stage(&src.src_manifest, "retire-acf", game.app_id)
        .map_err(|e| format!("moved game, but could not remove {}: {e}", src.src_manifest.display()))?;
    retire.commit()?;

    if total_bytes == 0 {
        progress.done_bytes.store(1, Ordering::Relaxed);
    }

    Ok(MoveReport {
        app_id: game.app_id,
        from_library: game.library.clone(),
        to_library: dst_library.to_path_buf(),
        new_install_dir: dst_library.join("steamapps/common").join(&src.folder_name),
        bytes_moved: total_bytes,
        files_moved,
        workshop_moved: has_ws,
        used_rename: false,
    })
}

/// Back up an installed game (`appmanifest_<id>.acf`, `common/<installdir>`, and `aurora-backup.json`)
/// into `backup_dir`.
pub fn backup_game(game: &InstalledGame, backup_dir: &Path, progress: &Progress) -> Result<BackupReport, String> {
    let src = validate_game_source(game)?;
    ensure_safe_input_path(backup_dir, "backup folder")?;

    match fs::symlink_metadata(backup_dir) {
        Ok(m) if crate::is_symlink_or_reparse(&m) || !m.is_dir() => {
            return Err(format!("refusing backup folder {}: not a real directory", backup_dir.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = backup_dir.parent().ok_or_else(|| format!("backup folder {} has no parent", backup_dir.display()))?;
            let _ = ensure_real_dir(parent, "backup parent folder")?;
            fs::create_dir(backup_dir).map_err(|e| format!("could not create backup folder {}: {e}", backup_dir.display()))?;
        }
        Err(e) => return Err(format!("could not inspect backup folder {}: {e}", backup_dir.display())),
    }

    let canon_backup = ensure_real_dir(backup_dir, "backup folder")?;
    if canon_backup.starts_with(&src.canon_dir) || src.canon_dir.starts_with(&canon_backup) {
        return Err("Backup folder cannot overlap with the game install folder.".into());
    }

    struct Reservation(PathBuf);
    impl Drop for Reservation {
        fn drop(&mut self) {
            let _ = fs::remove_dir(&self.0);
        }
    }
    let lock = backup_dir.join(".aurora-backup.lock");
    fs::create_dir(&lock).map_err(|e| format!("could not reserve backup destination {}: {e}", lock.display()))?;
    let _reservation = Reservation(lock);

    let final_meta = backup_dir.join("aurora-backup.json");
    let acf_name = format!("appmanifest_{}.acf", game.app_id);
    let final_acf = backup_dir.join(&acf_name);
    let final_common = backup_dir.join("common");
    let final_game_dir = final_common.join(&src.folder_name);

    ensure_not_exists_or_symlink(&final_meta, "aurora-backup.json")?;
    ensure_not_exists_or_symlink(&final_acf, "backup appmanifest")?;
    if backup_entry(&final_common)?.is_some() {
        let _ = ensure_real_dir(&final_common, "backup common")?;
        ensure_not_exists_or_symlink(&final_game_dir, "backup game folder")?;
    }

    let has_ws = src.ws_acf.is_some() || src.ws_content.is_some();
    if has_ws {
        ensure_not_exists_or_symlink(&backup_dir.join("workshop"), "backup workshop folder")?;
    }

    let ws_bytes = src.ws_content.as_ref().map_or(0, |(_, t)| t.total_bytes);
    let acf_bytes = src.manifest_bytes.len() as u64 + src.ws_acf.as_ref().map_or(0, |(_, b)| b.len() as u64);
    let total_bytes = src.game_tree.total_bytes.saturating_add(ws_bytes).saturating_add(acf_bytes);
    if let Some(avail) = available_space(&canon_backup)
        && avail < total_bytes
    {
        return Err(format!("Not enough free space in backup folder (need {total_bytes} bytes, {avail} available)."));
    }

    progress.total_bytes.store(total_bytes.max(1), Ordering::Relaxed);
    progress.done_bytes.store(0, Ordering::Relaxed);

    let stage_root = backup_dir.join(format!(".aurora-backup-{}-{}", game.app_id, next_temp_tag()));
    fs::create_dir(&stage_root).map_err(|e| format!("could not create staging dir {}: {e}", stage_root.display()))?;
    let cleanup = || {
        let _ = remove_tree_safe(&stage_root);
    };

    let stage_res = (|| -> Result<BackupManifest, String> {
        let canon_stage = ensure_real_dir(&stage_root, "backup staging")?;
        let (stage_common, canon_stage_common) = ensure_real_subdir(&stage_root, &canon_stage, "common", "staging common")?;
        let (stage_game, canon_stage_game) = ensure_real_subdir(&stage_common, &canon_stage_common, &src.folder_name, "staging game")?;

        let mut dirs = Vec::with_capacity(src.game_tree.dirs.len());
        for rel_dir in &src.game_tree.dirs {
            if progress.cancel.load(Ordering::Relaxed) {
                return Err("Operation cancelled.".into());
            }
            create_dirs_inside(&stage_game, &canon_stage_game, rel_dir)?;
            dirs.push(rel_dir.to_string_lossy().replace('\\', "/"));
        }

        let mut io_buf = vec![0u8; IO_BUF_BYTES];
        let mut files = Vec::with_capacity(src.game_tree.files.len());
        for (rel_file, size, exec) in &src.game_tree.files {
            if let Some(p) = rel_file.parent()
                && !p.as_os_str().is_empty()
            {
                create_dirs_inside(&stage_game, &canon_stage_game, p)?;
            }
            let src_file = game.install_dir.join(rel_file);
            let dst_file = resolve_inside_no_symlinks(&stage_game, &canon_stage_game, rel_file)?;
            let sha256 = copy_file_verified_with_buf(&src_file, &dst_file, *size, *exec, progress, &mut io_buf)?;
            files.push(BackupFile {
                path: rel_file.to_string_lossy().replace('\\', "/"),
                size: *size,
                sha256,
                executable: *exec,
            });
        }

        let mut appworkshop = None;
        let mut appworkshop_sha256 = None;
        let mut workshop_dirs = Vec::new();
        let mut workshop_files = Vec::new();
        if has_ws {
            let (stage_ws, canon_stage_ws) = ensure_real_subdir(&stage_root, &canon_stage, "workshop", "staging workshop")?;
            if let Some((_, ws_acf_bytes)) = &src.ws_acf {
                let ws_acf_name = format!("appworkshop_{}.acf", game.app_id);
                let sha = write_bytes_new_verified(&stage_ws.join(&ws_acf_name), ws_acf_bytes)?;
                progress.done_bytes.fetch_add(ws_acf_bytes.len() as u64, Ordering::Relaxed);
                appworkshop = Some(ws_acf_name);
                appworkshop_sha256 = Some(sha);
            }
            if let Some((src_ws_dir, ws_tree)) = &src.ws_content {
                let (stage_ws_content, canon_ws_content) = ensure_real_subdir(&stage_ws, &canon_stage_ws, "content", "staging workshop content")?;
                let (stage_ws_app, canon_ws_app) = ensure_real_subdir(&stage_ws_content, &canon_ws_content, &game.app_id.to_string(), "staging workshop app")?;
                for rel_dir in &ws_tree.dirs {
                    create_dirs_inside(&stage_ws_app, &canon_ws_app, rel_dir)?;
                    workshop_dirs.push(rel_dir.to_string_lossy().replace('\\', "/"));
                }
                for (rel_file, size, exec) in &ws_tree.files {
                    if let Some(p) = rel_file.parent()
                        && !p.as_os_str().is_empty()
                    {
                        create_dirs_inside(&stage_ws_app, &canon_ws_app, p)?;
                    }
                    let src_file = src_ws_dir.join(rel_file);
                    let dst_file = resolve_inside_no_symlinks(&stage_ws_app, &canon_ws_app, rel_file)?;
                    let sha256 = copy_file_verified_with_buf(&src_file, &dst_file, *size, *exec, progress, &mut io_buf)?;
                    workshop_files.push(BackupFile {
                        path: rel_file.to_string_lossy().replace('\\', "/"),
                        size: *size,
                        sha256,
                        executable: *exec,
                    });
                }
            }
        }

        let appmanifest_sha256 = write_bytes_new_verified(&stage_root.join(&acf_name), &src.manifest_bytes)?;
        progress.done_bytes.fetch_add(src.manifest_bytes.len() as u64, Ordering::Relaxed);

        let mut seen_files = HashSet::with_capacity(files.len());
        for f in &files {
            let rel = validate_rel_path(&f.path)?;
            if !seen_files.insert(dedup_rel_key(&rel)) {
                return Err(format!("cannot create cross-platform backup: case-colliding file path {:?}", f.path));
            }
        }
        let mut seen_ws = HashSet::with_capacity(workshop_files.len());
        for f in &workshop_files {
            let rel = validate_rel_path(&f.path)?;
            if !seen_ws.insert(dedup_rel_key(&rel)) {
                return Err(format!("cannot create cross-platform backup: case-colliding workshop path {:?}", f.path));
            }
        }

        let created_at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let manifest = BackupManifest {
            version: 1,
            app_id: game.app_id,
            name: src.game_name.clone(),
            install_dir: src.folder_name.clone(),
            build_id: src.build_id,
            created_at,
            total_bytes: src.game_tree.total_bytes.saturating_add(ws_bytes),
            appmanifest: acf_name.clone(),
            appmanifest_sha256,
            dirs,
            files,
            appworkshop,
            appworkshop_sha256,
            workshop_dirs,
            workshop_files,
        };
        let json = serde_json::to_vec_pretty(&manifest).map_err(|e| format!("could not serialize backup manifest: {e}"))?;
        if json.len() as u64 > MAX_BACKUP_MANIFEST_BYTES {
            return Err(format!("backup manifest exceeds {} byte limit", MAX_BACKUP_MANIFEST_BYTES));
        }
        write_bytes_new_verified(&stage_root.join("aurora-backup.json"), &json)?;

        if progress.cancel.load(Ordering::Relaxed) {
            return Err("Operation cancelled.".into());
        }
        Ok(manifest)
    })();

    let manifest = match stage_res {
        Ok(m) => m,
        Err(e) => {
            cleanup();
            return Err(e);
        }
    };

    // Move staged artifacts into backup_dir cleanly.
    let (_, canon_backup_common) = match ensure_real_subdir(backup_dir, &canon_backup, "common", "backup common") {
        Ok(x) => x,
        Err(e) => {
            cleanup();
            return Err(e);
        }
    };
    let _ = canon_backup_common;
    let mut artifacts = vec![(stage_root.join("common").join(&src.folder_name), final_game_dir, true)];
    if has_ws {
        artifacts.push((stage_root.join("workshop"), backup_dir.join("workshop"), true));
    }
    artifacts.push((stage_root.join(&acf_name), final_acf, false));
    artifacts.push((stage_root.join("aurora-backup.json"), final_meta.clone(), false));
    let published = publish_backup(&artifacts);
    cleanup();
    published?;

    if total_bytes == 0 {
        progress.done_bytes.store(1, Ordering::Relaxed);
    }

    Ok(BackupReport {
        app_id: game.app_id,
        backup_dir: backup_dir.to_path_buf(),
        manifest_path: final_meta,
        bytes_copied: total_bytes,
        files_copied: manifest.files.len() + manifest.workshop_files.len(),
    })
}

/// Publish a new backup folder on the exact drive selected by the user.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn backup_selected(
    game: &InstalledGame, dest: &Path, progress: &Progress,
    source: &crate::odin_storage::LibraryId, parent: &crate::odin_storage::BackupFolder,
) -> Result<BackupReport, String> {
    use crate::odin_storage::{GameTarget, StorageError, recheck};
    let check = || -> Result<PathBuf, StorageError> {
        let folder = game.install_dir.file_name().and_then(|n| n.to_str()).ok_or(StorageError::UnsafeDirectory)?;
        recheck(&game.library, Some(source))?.check_game(folder, GameTarget::Existing)?;
        parent.destination(dest)
    };
    let pinned = check().map_err(|e| e.to_string())?;
    ensure_not_exists_or_symlink(&pinned, "backup folder")?;
    let stage = pinned.with_file_name(format!(".aurora-export-{}-{}", game.app_id, next_temp_tag()));
    fs::create_dir(&stage).map_err(|e| format!("could not create backup folder: {e}"))?;
    let result: Result<BackupReport, String> = (|| {
        let mut report = backup_game(game, &stage, progress)?;
        check().map_err(|e| e.to_string())?;
        if progress.cancel.load(Ordering::Relaxed) {
            return Err("Operation cancelled.".into());
        }
        rename_new(&stage, &pinned).map_err(|e| format!("could not publish backup: {e}"))?;
        report.backup_dir = dest.to_owned();
        report.manifest_path = dest.join("aurora-backup.json");
        Ok(report)
    })();
    if result.is_err() {
        let _ = remove_tree_safe(&stage);
    }
    let report = result?;
    parent.destination(dest).map_err(|e| e.to_string())?;
    Ok(report)
}

fn publish_backup(artifacts: &[(PathBuf, PathBuf, bool)]) -> Result<(), String> {
    let mut published = Created::default();
    for (index, (source, dest, _)) in artifacts.iter().enumerate() {
        if let Err(e) = published.publish(source, dest) {
            for (_, moved, directory) in artifacts[..index].iter().rev() {
                published.rollback(moved, *directory);
            }
            return Err(format!("could not finalize {}: {e}", dest.display()));
        }
    }
    Ok(())
}

enum BackupLayout {
    Aurora {
        manifest: BackupManifest,
        digest: [u8; 32],
        game_dir: PathBuf,
        acf_path: PathBuf,
        ws_acf_path: Option<PathBuf>,
        ws_content_dir: Option<PathBuf>,
    },
    Standard {
        app_id: AppId,
        name: String,
        install_dir: String,
        build_id: u64,
        acf_bytes: Vec<u8>,
        game_dir: PathBuf,
        ws_acf: Option<(PathBuf, Vec<u8>)>,
        ws_content_dir: Option<PathBuf>,
        estimated_bytes: u64,
    },
}

const MAX_BACKUP_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

fn dedup_rel_key(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn read_and_validate_aurora_backup(backup_dir: &Path) -> Result<BackupLayout, String> {
    let meta_path = backup_dir.join("aurora-backup.json");
    let _ = ensure_real_file(&meta_path, "aurora-backup.json")?;
    let file = fs::File::open(&meta_path).map_err(|e| format!("could not read aurora-backup.json: {e}"))?;
    let mut raw_bytes = Vec::new();
    file.take(MAX_BACKUP_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw_bytes)
        .map_err(|e| format!("could not read aurora-backup.json: {e}"))?;
    if raw_bytes.len() as u64 > MAX_BACKUP_MANIFEST_BYTES {
        return Err(format!("aurora-backup.json exceeds {} byte limit", MAX_BACKUP_MANIFEST_BYTES));
    }
    let raw = String::from_utf8(raw_bytes).map_err(|e| format!("invalid UTF-8 in aurora-backup.json: {e}"))?;
    let manifest: BackupManifest = serde_json::from_str(&raw).map_err(|e| format!("invalid aurora-backup.json: {e}"))?;

    if manifest.version != 1 {
        return Err(format!("unsupported backup manifest version {}", manifest.version));
    }
    if manifest.app_id == 0 {
        return Err("invalid app_id in aurora-backup.json".into());
    }
    if !crate::is_valid_folder_name(&manifest.install_dir) {
        return Err(format!("unsafe install_dir {:?} in aurora-backup.json", manifest.install_dir));
    }
    let expected_acf = format!("appmanifest_{}.acf", manifest.app_id);
    if manifest.appmanifest != expected_acf {
        return Err(format!("unsafe appmanifest {:?} in aurora-backup.json", manifest.appmanifest));
    }
    if !is_valid_sha256_hex(&manifest.appmanifest_sha256) {
        return Err("invalid appmanifest_sha256 in aurora-backup.json".into());
    }

    let acf_path = backup_dir.join(&expected_acf);
    let (_, _, acf_installdir, _, _, _) = parse_and_validate_acf(&acf_path, Some(manifest.app_id))?;
    let dir_matches = if cfg!(windows) {
        acf_installdir.eq_ignore_ascii_case(&manifest.install_dir)
    } else {
        acf_installdir == manifest.install_dir
    };
    if !dir_matches {
        return Err("appmanifest installdir does not match aurora-backup.json".into());
    }
    let (_, actual_acf_sha) = sha256_file(&acf_path)?;
    if !actual_acf_sha.eq_ignore_ascii_case(&manifest.appmanifest_sha256) {
        return Err("backup integrity check failed: appmanifest SHA-256 mismatch".into());
    }

    let common_dir = backup_dir.join("common");
    let _ = ensure_real_dir(&common_dir, "backup common")?;
    let game_dir = common_dir.join(&manifest.install_dir);
    crate::validate_common_child(&common_dir, &game_dir)?;
    let canon_common = ensure_real_dir(&common_dir, "backup common")?;
    let canon_game = ensure_real_dir(&game_dir, "backup game folder")?;
    if canon_game.parent() != Some(canon_common.as_path()) {
        return Err("backup game folder escapes common directory".into());
    }

    for d in &manifest.dirs {
        validate_rel_path(d)?;
    }
    let mut seen = HashSet::with_capacity(manifest.files.len());
    for f in &manifest.files {
        let rel = validate_rel_path(&f.path)?;
        if !is_valid_sha256_hex(&f.sha256) {
            return Err(format!("invalid sha256 for {:?} in aurora-backup.json", f.path));
        }
        if !seen.insert(dedup_rel_key(&rel)) {
            return Err(format!("duplicate file entry {:?} in aurora-backup.json", f.path));
        }
    }

    let mut ws_acf_path = None;
    let mut ws_content_dir = None;
    if manifest.appworkshop.is_some() || !manifest.workshop_files.is_empty() || !manifest.workshop_dirs.is_empty() {
        let ws_root = backup_dir.join("workshop");
        let _ = ensure_real_dir(&ws_root, "backup workshop")?;
        if let Some(ws_acf_name) = &manifest.appworkshop {
            let expected_ws = format!("appworkshop_{}.acf", manifest.app_id);
            if ws_acf_name != &expected_ws {
                return Err(format!("unsafe appworkshop name {ws_acf_name:?}"));
            }
            let sha_want = manifest.appworkshop_sha256.as_deref().ok_or("missing appworkshop_sha256")?;
            if !is_valid_sha256_hex(sha_want) {
                return Err("invalid appworkshop_sha256".into());
            }
            let p = ws_root.join(ws_acf_name);
            let (_, actual) = sha256_file(&p)?;
            if !actual.eq_ignore_ascii_case(sha_want) {
                return Err("backup integrity check failed: appworkshop SHA-256 mismatch".into());
            }
            ws_acf_path = Some(p);
        }
        for d in &manifest.workshop_dirs {
            validate_rel_path(d)?;
        }
        let mut ws_seen = HashSet::with_capacity(manifest.workshop_files.len());
        for f in &manifest.workshop_files {
            let rel = validate_rel_path(&f.path)?;
            if !is_valid_sha256_hex(&f.sha256) {
                return Err(format!("invalid workshop sha256 for {:?}", f.path));
            }
            if !ws_seen.insert(dedup_rel_key(&rel)) {
                return Err(format!("duplicate workshop file {:?}", f.path));
            }
        }
        if !manifest.workshop_files.is_empty() || !manifest.workshop_dirs.is_empty() {
            let content = ws_root.join("content");
            let _ = ensure_real_dir(&content, "backup workshop content")?;
            let app_ws = content.join(manifest.app_id.to_string());
            let _ = ensure_real_dir(&app_ws, "backup workshop app folder")?;
            ws_content_dir = Some(app_ws);
        }
    }

    Ok(BackupLayout::Aurora { digest: Sha256::digest(raw.as_bytes()).into(), manifest, game_dir, acf_path, ws_acf_path, ws_content_dir })
}

// Only an absent optional entry permits trying another layout.
fn backup_entry(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not inspect {}: {e}", path.display())),
    }
}

fn find_standard_backup(backup_dir: &Path) -> Result<BackupLayout, String> {
    let mut candidates = Vec::new();
    let mut search_roots = vec![backup_dir.to_path_buf()];
    let steamapps_sub = backup_dir.join("steamapps");
    if let Some(m) = backup_entry(&steamapps_sub)? {
        if crate::is_symlink_or_reparse(&m) {
            return Err(format!("refusing symlink at {}", steamapps_sub.display()));
        }
        if m.is_dir() {
            // A nested Aurora export must be selected as an Aurora export.
            // Never treat a visible (or unreadable) index as a legacy ACF set.
            if backup_entry(&steamapps_sub.join("aurora-backup.json"))?.is_some() {
                return Err("The backup changed. Select the backup folder again.".into());
            }
            search_roots.push(steamapps_sub);
        }
    }

    for root in search_roots {
        let entries = fs::read_dir(&root).map_err(|e| format!("could not read {}: {e}", root.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("could not read {}: {e}", root.display()))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(id_str) = name.strip_prefix("appmanifest_").and_then(|s| s.strip_suffix(".acf")) else {
                continue;
            };
            let Ok(id) = id_str.parse::<AppId>() else { continue };
            if id == 0 {
                return Err("The backup changed. Select the backup folder again.".into());
            }
            let acf_path = entry.path();
            let (parsed_id, game_name, install_dir, build_id, _, acf_bytes) = parse_and_validate_acf(&acf_path, Some(id))?;
            let common_candidate = root.join("common").join(&install_dir);
            let direct_candidate = root.join(&install_dir);
            let game_dir = if backup_entry(&common_candidate)?.is_some() {
                if let Some(cm) = backup_entry(&root.join("common"))?
                    && (crate::is_symlink_or_reparse(&cm) || !cm.is_dir())
                {
                    return Err(format!("refusing symlink common directory in {}", root.display()));
                }
                let _ = ensure_real_dir(&common_candidate, "backup game folder")?;
                common_candidate
            } else if root == backup_dir && backup_entry(&direct_candidate)?.is_some() {
                let _ = ensure_real_dir(&direct_candidate, "backup game folder")?;
                direct_candidate
            } else {
                continue;
            };

            let ws_root = root.join("workshop");
            let mut ws_acf = None;
            let mut ws_content_dir = None;
            if backup_entry(&ws_root)?.is_some() {
                ensure_real_dir(&ws_root, "backup workshop")?;
                let wp = ws_root.join(format!("appworkshop_{parsed_id}.acf"));
                if backup_entry(&wp)?.is_some() {
                    let _ = ensure_real_file(&wp, "workshop manifest")?;
                    let bytes = fs::read(&wp).map_err(|e| format!("could not read {}: {e}", wp.display()))?;
                    ws_acf = Some((wp, bytes));
                }
                let ws_content_root = ws_root.join("content");
                if backup_entry(&ws_content_root)?.is_some() {
                    let _ = ensure_real_dir(&ws_content_root, "workshop content root")?;
                    let wc = ws_content_root.join(parsed_id.to_string());
                    if backup_entry(&wc)?.is_some() {
                        let _ = ensure_real_dir(&wc, "workshop content")?;
                        ws_content_dir = Some(wc);
                    }
                }
            }
            let estimated_bytes = vdf::parse(std::str::from_utf8(&acf_bytes).unwrap_or(""))
                .ok()
                .and_then(|d| d.obj("AppState").and_then(|a| a.u64("SizeOnDisk")))
                .unwrap_or(0);
            candidates.push(BackupLayout::Standard {
                app_id: parsed_id,
                name: game_name,
                install_dir,
                build_id,
                acf_bytes,
                game_dir,
                ws_acf,
                ws_content_dir,
                estimated_bytes,
            });
        }
    }

    match candidates.len() {
        0 => {
            if backup_dir.join("sku.sis").exists() {
                Err("Valve compressed .sis backup archives aren't supported; choose an Aurora backup or a folder containing appmanifest_*.acf and game files.".into())
            } else {
                Err("No valid game backup found in this folder (expected aurora-backup.json or appmanifest_*.acf with game files).".into())
            }
        }
        1 => Ok(candidates.into_iter().next().unwrap()),
        _ => Err("Multiple game backups found in this folder; choose a specific game backup folder.".into()),
    }
}

fn inspect_backup_layout(backup_dir: &Path) -> Result<BackupLayout, String> {
    ensure_safe_input_path(backup_dir, "backup folder")?;
    let _ = ensure_real_dir(backup_dir, "backup folder")?;
    if backup_entry(&backup_dir.join("aurora-backup.json"))?.is_some() {
        read_and_validate_aurora_backup(backup_dir)
    } else {
        find_standard_backup(backup_dir)
    }
}

/// Inspect a backup folder quickly for UI confirmation before restoring.
pub fn inspect_backup(backup_dir: &Path) -> Result<BackupInfo, String> {
    inspected_info(backup_dir, &inspect_backup_layout(backup_dir)?)
}

// Keep confirmation cheap. A legacy ACF does not identify which source
// directories were selected, and may be identical on two removable volumes.
fn inspected_info(_root: &Path, layout: &BackupLayout) -> Result<BackupInfo, String> {
    let info = backup_info(layout);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let info = {
        use std::os::unix::fs::MetadataExt;
        let (game, workshop) = match layout {
            BackupLayout::Aurora { game_dir, ws_content_dir, .. }
            | BackupLayout::Standard { game_dir, ws_content_dir, .. } => (game_dir, ws_content_dir),
        };
        let mut hash = Sha256::new();
        hash.update(info.metadata_digest);
        for path in [Some(_root), Some(game.as_path()), workshop.as_deref()].into_iter().flatten() {
            let dir = ensure_real_dir(path, "backup source")?;
            let meta = fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
            if !meta.is_dir() {
                return Err("The backup changed. Select the backup folder again.".into());
            }
            hash.update(dir.as_os_str().as_encoded_bytes());
            hash.update([0]);
            hash.update(meta.dev().to_le_bytes());
            hash.update(meta.ino().to_le_bytes());
            hash.update(meta.ctime().to_le_bytes());
            hash.update(meta.ctime_nsec().to_le_bytes());
        }
        BackupInfo { metadata_digest: hash.finalize().into(), ..info }
    };
    Ok(info)
}

fn backup_info(layout: &BackupLayout) -> BackupInfo {
    match layout {
        BackupLayout::Aurora { manifest, digest, .. } => BackupInfo {
            metadata_digest: *digest,
            app_id: manifest.app_id,
            name: manifest.name.clone(),
            install_dir: manifest.install_dir.clone(),
            build_id: manifest.build_id,
            total_bytes: manifest.total_bytes,
            is_aurora: true,
            file_count: manifest.files.len(),
        },
        BackupLayout::Standard { app_id, name, install_dir, build_id, estimated_bytes, acf_bytes, ws_acf, .. } => BackupInfo {
            metadata_digest: {
                let mut hash = Sha256::new();
                hash.update(Sha256::digest(acf_bytes));
                if let Some((_, bytes)) = ws_acf {
                    hash.update(Sha256::digest(bytes));
                }
                hash.finalize().into()
            },
            app_id: *app_id,
            name: name.clone(),
            install_dir: install_dir.clone(),
            build_id: *build_id,
            total_bytes: *estimated_bytes,
            is_aurora: false,
            file_count: 0,
        },
    }
}

/// Restore a game backup (Aurora `aurora-backup.json` or standard Steam `.acf` + game files) into `dst_library`.
pub fn restore_game(backup_dir: &Path, dst_library: &Path, progress: &Progress) -> Result<RestoreReport, String> {
    restore_game_checked(backup_dir, dst_library, progress, None, None, |_| Ok(()))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub fn restore_selected(
    backup_dir: &Path, dst_library: &Path, progress: &Progress,
    info: &BackupInfo, target: &crate::odin_storage::LibraryId,
) -> Result<RestoreReport, String> {
    use crate::odin_storage::{GameTarget, recheck};
    use std::os::fd::AsRawFd;
    let pinned = recheck(dst_library, Some(target)).map_err(|e| e.to_string())?;
    let apps = PathBuf::from(format!("/proc/self/fd/{}", pinned.steamapps().as_raw_fd()));
    let report = restore_game_checked(backup_dir, dst_library, progress, Some(info), Some(&apps), |peak| {
        let current = recheck(dst_library, Some(target)).map_err(|e| e.to_string())?;
        current.check_game(&info.install_dir, GameTarget::Fresh).map_err(|e| e.to_string())?;
        if peak.is_some() {
            current.space().require_peak(peak).map_err(|e| e.to_string())?;
        }
        Ok(())
    })?;
    let current = recheck(dst_library, Some(target)).map_err(|e| e.to_string())?;
    current.check_game(&info.install_dir, GameTarget::Existing).map_err(|e| e.to_string())?;
    Ok(report)
}

/// The worker must validate the exact layout it will use. Check the selected
/// volume before making directories, staging bytes and publishing or cleaning up.
fn restore_game_checked(
    backup_dir: &Path, dst_library: &Path, progress: &Progress,
    expected: Option<&BackupInfo>, anchor: Option<&Path>, check: impl Fn(Option<u64>) -> Result<(), String>,
) -> Result<RestoreReport, String> {
    let layout = inspect_backup_layout(backup_dir)?;
    if let Some(info) = expected {
        if &inspected_info(backup_dir, &layout)? != info {
            return Err("The backup changed. Select the backup folder again.".into());
        }
        check(Some(info.total_bytes))?;
    }
    ensure_safe_input_path(dst_library, "destination library")?;
    let canon_backup = ensure_real_dir(backup_dir, "backup folder")?;
    let canon_dst_lib = ensure_real_dir(dst_library, "destination library")?;

    // An absent game folder does not release another manifest's claim.
    let check_claims = || -> Result<(), String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(info) = expected && anchor.is_some() && crate::move_owners(dst_library)?.iter().any(|g| {
            g.app_id == info.app_id || g.install_dir.file_name() == Some(std::ffi::OsStr::new(&info.install_dir))
        }) {
            return Err(crate::odin_storage::StorageError::Occupied.to_string());
        }
        Ok(())
    };
    let confirm_source = |()| -> Result<(), String> {
        if let Some(info) = expected && &inspect_backup(backup_dir)? != info {
            return Err("The backup changed. Select the backup folder again.".into());
        }
        // Keep conflicts on the staging error path so we can remove our
        // temporary files after the pinned destination is checked again.
        check_claims()
    };
    let prepare = |app_id: AppId, folder: &str, ws_acf: bool, ws_content: bool| {
        check_claims()?;
        if let Some(apps) = anchor {
            prepare_apps_targets(apps.to_owned(), canon_dst_lib.join("steamapps"), app_id, folder, ws_acf, ws_content)
        } else {
            prepare_dst_targets(dst_library, &canon_dst_lib, app_id, folder, ws_acf, ws_content)
        }
    };
    match layout {
        BackupLayout::Aurora { manifest, game_dir, acf_path, ws_acf_path, ws_content_dir, .. } => {
            // Reject any symlinks or unsafe entries inside the backup tree before copying.
            let _ = walk_dir_no_symlinks(&game_dir)?;
            if let Some(ws_dir) = &ws_content_dir {
                let _ = walk_dir_no_symlinks(ws_dir)?;
            }

            check(None)?;
            let targets = prepare(
                manifest.app_id,
                &manifest.install_dir,
                ws_acf_path.is_some(),
                ws_content_dir.is_some(),
            )?;
            if targets.canon_dst_common.starts_with(&canon_backup) || canon_backup.starts_with(&targets.canon_dst_common) {
                return Err("Backup folder and destination library common folder cannot overlap.".into());
            }

            let acf_bytes = fs::read(&acf_path).map_err(|e| format!("could not read {}: {e}", acf_path.display()))?;
            let ws_acf_bytes = match &ws_acf_path {
                Some(p) => Some(fs::read(p).map_err(|e| format!("could not read {}: {e}", p.display()))?),
                None => None,
            };
            let total_bytes = manifest.files.iter().chain(&manifest.workshop_files)
                .try_fold(0u64, |sum, f| sum.checked_add(f.size))
                .ok_or("The required space is too large")?
                .saturating_add(acf_bytes.len() as u64)
                .saturating_add(ws_acf_bytes.as_ref().map_or(0, |b| b.len() as u64));
            check(Some(total_bytes))?;
            if let Some(avail) = available_space(&targets.canon_dst_common)
                && avail < total_bytes
            {
                return Err(format!("Not enough free space in destination library (need {total_bytes} bytes, {avail} available)."));
            }

            progress.total_bytes.store(total_bytes.max(1), Ordering::Relaxed);
            progress.done_bytes.store(0, Ordering::Relaxed);

            let mut staged = StagedInstall::new(&targets, "restore", manifest.app_id, ws_content_dir.is_some(), ws_acf_bytes.is_some());
            let canon_backup_game = ensure_real_dir(&game_dir, "backup game folder")?;
            let stage_res = (|| -> Result<(), String> {
                staged.created.create(&staged.stage_game, fs::create_dir(&staged.stage_game)).map_err(|e| format!("could not create staging dir {}: {e}", staged.stage_game.display()))?;
                let canon_stage = ensure_real_dir(&staged.stage_game, "restore staging")?;
                for d in &manifest.dirs {
                    let rel = validate_rel_path(d)?;
                    create_dirs_inside(&staged.stage_game, &canon_stage, &rel)?;
                }
                let mut io_buf = vec![0u8; IO_BUF_BYTES];
                for f in &manifest.files {
                    let rel = validate_rel_path(&f.path)?;
                    if let Some(p) = rel.parent()
                        && !p.as_os_str().is_empty()
                    {
                        create_dirs_inside(&staged.stage_game, &canon_stage, p)?;
                    }
                    let src_file = resolve_inside_no_symlinks(&game_dir, &canon_backup_game, &rel)?;
                    let dst_file = resolve_inside_no_symlinks(&staged.stage_game, &canon_stage, &rel)?;
                    let got_sha = copy_file_verified_with_buf(&src_file, &dst_file, f.size, f.executable, progress, &mut io_buf)?;
                    if !got_sha.eq_ignore_ascii_case(&f.sha256) {
                        return Err(format!("Backup integrity check failed for {}: SHA-256 mismatch.", f.path));
                    }
                }
                if let (Some(src_ws_dir), Some(sws)) = (&ws_content_dir, &staged.stage_ws) {
                    let canon_ws_src = ensure_real_dir(src_ws_dir, "backup workshop content")?;
                    staged.created.create(sws, fs::create_dir(sws)).map_err(|e| format!("could not create workshop staging {}: {e}", sws.display()))?;
                    let canon_sws = ensure_real_dir(sws, "workshop staging")?;
                    for d in &manifest.workshop_dirs {
                        let rel = validate_rel_path(d)?;
                        create_dirs_inside(sws, &canon_sws, &rel)?;
                    }
                    for f in &manifest.workshop_files {
                        let rel = validate_rel_path(&f.path)?;
                        if let Some(p) = rel.parent()
                            && !p.as_os_str().is_empty()
                        {
                            create_dirs_inside(sws, &canon_sws, p)?;
                        }
                        let src_file = resolve_inside_no_symlinks(src_ws_dir, &canon_ws_src, &rel)?;
                        let dst_file = resolve_inside_no_symlinks(sws, &canon_sws, &rel)?;
                        let got_sha = copy_file_verified_with_buf(&src_file, &dst_file, f.size, f.executable, progress, &mut io_buf)?;
                        if !got_sha.eq_ignore_ascii_case(&f.sha256) {
                            return Err(format!("Backup integrity check failed for workshop {}: SHA-256 mismatch.", f.path));
                        }
                    }
                }
                if let (Some(bytes), Some(sws_acf)) = (&ws_acf_bytes, &staged.stage_ws_acf) {
                    let got = write_tracked(sws_acf, bytes, &mut staged.created)?;
                    if !got.eq_ignore_ascii_case(manifest.appworkshop_sha256.as_deref().unwrap_or("")) {
                        return Err("Backup integrity check failed for appworkshop manifest.".into());
                    }
                    progress.done_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
                let got_acf = write_tracked(&staged.stage_manifest, &acf_bytes, &mut staged.created)?;
                if !got_acf.eq_ignore_ascii_case(&manifest.appmanifest_sha256) {
                    return Err("Backup integrity check failed for appmanifest.".into());
                }
                progress.done_bytes.fetch_add(acf_bytes.len() as u64, Ordering::Relaxed);
                if progress.cancel.load(Ordering::Relaxed) {
                    return Err("Operation cancelled.".into());
                }
                Ok(())
            })();

            let stage_res = stage_res.and_then(confirm_source);
            check(None)?;
            if let Err(e) = stage_res {
                staged.cleanup();
                return Err(e);
            }

            if progress.cancel.load(Ordering::Relaxed) {
                staged.cleanup();
                return Err("Operation cancelled.".into());
            }
            staged.commit(&targets)?;
            if total_bytes == 0 {
                progress.done_bytes.store(1, Ordering::Relaxed);
            }

            Ok(RestoreReport {
                app_id: manifest.app_id,
                name: manifest.name,
                library: dst_library.to_path_buf(),
                install_dir: dst_library.join("steamapps/common").join(&manifest.install_dir),
                bytes_restored: total_bytes,
                files_restored: manifest.files.len() + manifest.workshop_files.len(),
                verified_aurora: true,
            })
        }
        BackupLayout::Standard { app_id, name, install_dir, acf_bytes, game_dir, ws_acf, ws_content_dir, .. } => {
            let game_tree = walk_dir_no_symlinks(&game_dir)?;
            let ws_tree = match &ws_content_dir {
                Some(p) => Some((p.clone(), walk_dir_no_symlinks(p)?)),
                None => None,
            };

            check(None)?;
            let targets = prepare(
                app_id,
                &install_dir,
                ws_acf.is_some(),
                ws_tree.is_some(),
            )?;
            if targets.canon_dst_common.starts_with(&canon_backup) || canon_backup.starts_with(&targets.canon_dst_common) {
                return Err("Backup folder and destination library common folder cannot overlap.".into());
            }

            let total_bytes = game_tree
                .total_bytes
                .saturating_add(ws_tree.as_ref().map_or(0, |(_, t)| t.total_bytes))
                .saturating_add(acf_bytes.len() as u64)
                .saturating_add(ws_acf.as_ref().map_or(0, |(_, b)| b.len() as u64));
            check(Some(total_bytes))?;
            if let Some(avail) = available_space(&targets.canon_dst_common)
                && avail < total_bytes
            {
                return Err(format!("Not enough free space in destination library (need {total_bytes} bytes, {avail} available)."));
            }

            progress.total_bytes.store(total_bytes.max(1), Ordering::Relaxed);
            progress.done_bytes.store(0, Ordering::Relaxed);

            let mut staged = StagedInstall::new(&targets, "restore", app_id, ws_tree.is_some(), ws_acf.is_some());
            let stage_res = (|| -> Result<(), String> {
                staged.created.create(&staged.stage_game, fs::create_dir(&staged.stage_game)).map_err(|e| format!("could not create staging dir {}: {e}", staged.stage_game.display()))?;
                copy_walked_tree(&game_dir, &staged.stage_game, &game_tree, progress)?;
                if let (Some((src_ws_dir, wt)), Some(sws)) = (&ws_tree, &staged.stage_ws) {
                    staged.created.create(sws, fs::create_dir(sws)).map_err(|e| format!("could not create workshop staging {}: {e}", sws.display()))?;
                    copy_walked_tree(src_ws_dir, sws, wt, progress)?;
                }
                if let (Some((_, bytes)), Some(sws_acf)) = (&ws_acf, &staged.stage_ws_acf) {
                    write_tracked(sws_acf, bytes, &mut staged.created)?;
                    progress.done_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
                write_tracked(&staged.stage_manifest, &acf_bytes, &mut staged.created)?;
                progress.done_bytes.fetch_add(acf_bytes.len() as u64, Ordering::Relaxed);
                if progress.cancel.load(Ordering::Relaxed) {
                    return Err("Operation cancelled.".into());
                }
                Ok(())
            })();

            let stage_res = stage_res.and_then(confirm_source);
            check(None)?;
            if let Err(e) = stage_res {
                staged.cleanup();
                return Err(e);
            }

            if progress.cancel.load(Ordering::Relaxed) {
                staged.cleanup();
                return Err("Operation cancelled.".into());
            }
            staged.commit(&targets)?;
            if total_bytes == 0 {
                progress.done_bytes.store(1, Ordering::Relaxed);
            }

            let files_restored = game_tree.files.len() + ws_tree.as_ref().map_or(0, |(_, t)| t.files.len());
            Ok(RestoreReport {
                app_id,
                name,
                library: dst_library.to_path_buf(),
                install_dir: dst_library.join("steamapps/common").join(&install_dir),
                bytes_restored: total_bytes,
                files_restored,
                verified_aurora: false,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise the reader shared by Properties and DLC review. This is an
    // index snapshot, not a launch or a download/cleanup authorization.
    #[test]
    fn m49l_depot_snapshot_stays_on_the_selected_library_and_committed_index() {
        use std::hash::{BuildHasher, RandomState};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                for copy in ["selected", "other-copy"] {
                    let library = self.0.join(copy);
                    let steamapps = library.join("steamapps");
                    let _ = fs::remove_file(steamapps.join("appmanifest_4242.acf"));
                    let _ = fs::remove_dir(steamapps);
                    let _ = fs::remove_dir(library);
                }
                let _ = fs::remove_dir(&self.0);
            }
        }
        let path = std::env::temp_dir().join(format!(
            "aurora-depot-snapshot-{:016x}",
            RandomState::new().hash_one(std::process::id()),
        ));
        fs::create_dir(&path).unwrap();
        let tmp = Fixture(path);
        let game = |name: &str| {
            let library = tmp.0.join(name);
            InstalledGame {
                app_id: 4242,
                name: "Synthetic title".into(),
                install_dir: library.join("steamapps/common/fixture"),
                library,
                size_on_disk: 0,
                last_updated: Some(123),
                last_update_bytes: None,
                last_played: None,
                playtime_minutes: None,
                state: InstallState::Downloading,
            }
        };
        let a = game("selected");
        let b = game("other-copy");
        let snapshot = |game: &InstalledGame| {
            installed_depots(game)
                .into_iter()
                .map(|d| (d.depot, d.manifest, d.size, d.dlc_app))
                .collect::<Vec<_>>()
        };
        let write = |game: &InstalledGame, state: &str| {
            let path = manifest_file(game);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("\"AppState\" {{ \"appid\" \"4242\" {state} }}")).unwrap();
        };
        write(
            &b,
            r#""InstalledDepots" { "22" { "manifest" "90" "dlcappid" "5002" } }"#,
        );
        assert!(snapshot(&a).is_empty(), "an absent copy must not borrow another manifest");
        assert_eq!(snapshot(&b), [(22, 90, 0, Some(5002))]);

        let staged = r#""StagedDepots" { "22" { "manifest" "99" "dlcappid" "5002" } }"#;
        write(&a, staged);
        assert!(snapshot(&a).is_empty(), "uncommitted index data alone is not installed");

        write(
            &a,
            &format!(r#"
                {staged}
                "InstalledDepots" {{
                    "22" {{ "manifest" "18446744073709551615" "size" "11" "dlcappid" "5001" }}
                    "30" {{ "dlcappid" "5003" }}
                    "31" {{ "manifest" "not-a-gid" "dlcappid" "5004" }}
                }}
            "#),
        );
        assert_eq!(snapshot(&a), [(22, u64::MAX, 11, Some(5001))]);

        write(
            &a,
            r#""InstalledDepots" { "22" { "manifest" "33" "size" "12" "dlcappid" "5002" }
                                  "022" { "manifest" "34" "size" "13" "dlcappid" "5001" }
                                  "23" { "manifest" "35" "size" "14" "dlcappid" "5001" } }"#,
        );
        // Both conflicting versions must survive in the raw view so the
        // caller can reject ambiguity rather than authorize a guessed version.
        assert_eq!(
            snapshot(&a),
            [(22, 33, 12, Some(5002)), (22, 34, 13, Some(5001)), (23, 35, 14, Some(5001))],
        );
        assert_eq!(installed_dlc(&a), [5001, 5002]);
        assert_eq!(snapshot(&b), [(22, 90, 0, Some(5002))]);
    }

    #[test]
    fn verification_requires_the_installed_depot_and_full_gid() {
        let mut data = PAYLOAD_MAGIC.to_le_bytes().to_vec();
        data.extend(0u32.to_le_bytes());
        assert!(read_manifest_for(&data, Some((42, u64::MAX))).is_err());
        let meta = proto::ContentManifestMetadata {
            depot_id: Some(42), gid_manifest: Some(u64::MAX), ..Default::default()
        }.encode_to_vec();
        for n in 1..=2 {
            data.extend(METADATA_MAGIC.to_le_bytes());
            data.extend((meta.len() as u32).to_le_bytes());
            data.extend(&meta);
            assert_eq!(read_manifest_for(&data, Some((42, u64::MAX))).is_ok(), n == 1);
            assert!(read_manifest_for(&data, Some((42, 7))).is_err());
            assert!(read_manifest_for(&data, Some((41, u64::MAX))).is_err());
        }
    }

    #[test]
    fn wave9_verify_does_not_override_an_earlier_file_list() {
        let mut bytes = Vec::new();
        for _ in 0..2 {
            bytes.extend(PAYLOAD_MAGIC.to_le_bytes());
            bytes.extend(0u32.to_le_bytes());
        }
        bytes.extend(END_MAGIC.to_le_bytes());
        assert!(read_manifest(&bytes).is_err());
    }

    #[test]
    fn parses_a_manifest() {
        let payload = proto::ContentManifestPayload {
            mappings: vec![
                proto::content_manifest_payload::FileMapping { filename: Some("bin\\game.exe".into()), size: Some(3), sha_content: Some(vec![1; 20]), ..Default::default() },
                proto::content_manifest_payload::FileMapping { filename: Some("bin".into()), flags: Some(64), ..Default::default() },
            ],
        };
        let body = payload.encode_to_vec();
        let mut data = PAYLOAD_MAGIC.to_le_bytes().to_vec();
        data.extend((body.len() as u32).to_le_bytes());
        data.extend(body);
        data.extend(END_MAGIC.to_le_bytes());
        let files = read_manifest(&data).unwrap().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "bin/game.exe");
    }

    #[test]
    fn refuses_to_uninstall_outside_common() {
        let g = InstalledGame {
            app_id: 1,
            name: "x".into(),
            install_dir: PathBuf::from("C:/Windows"),
            library: PathBuf::from("C:/Games"),
            size_on_disk: 0,
            last_updated: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
            last_update_bytes: None,
        };
        assert!(uninstall(&g).is_err());
    }

    // No existing fixture is reused or removed. All registered libraries are
    // explicit children of this exclusive, canonical temporary directory.
    fn uninstall_replay_root() -> PathBuf {
        use std::hash::{BuildHasher, RandomState};
        let root = std::env::temp_dir().canonicalize().unwrap()
            .join(format!("aurora-uninstall-replay-{:016x}", RandomState::new().hash_one(0u8)));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        { use std::os::unix::fs::DirBuilderExt; builder.mode(0o700); }
        builder.create(&root).unwrap();
        root
    }

    // Exercise actual authorization on the selected platform. Testing only the
    // retired ARM wrapper would make every negative case pass for the wrong reason.
    fn try_uninstall_negative_fixture(fixture: &Path, game: &InstalledGame, p: &Progress) -> Result<(), String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let _scope = discover_uninstall_fixture(fixture, &game.library, None);
            let volume = crate::odin_storage::scanned_library(&game.library).expect("live fixture volume");
            let review = UninstallReview::capture(7, 11, game, &volume)?;
            uninstall_reviewed(game, p, &review).map(|_| ())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { let _ = fixture; uninstall_with(game, p) }
    }

    #[test]
    fn refuses_dotdot_traversal_and_unlinks_symlink_without_deleting_target() {
        let root = uninstall_replay_root();
        let lib = root.join("lib");
        let apps = lib.join("steamapps");
        let common = apps.join("common");
        let compat = apps.join("compatdata");
        fs::create_dir_all(&common).unwrap();
        fs::create_dir_all(&compat).unwrap();
        let save = compat.join("precious.sav");
        fs::write(&save, b"important save").unwrap();

        for bad_dir in [common.join(".."), common.join("."), common.join("sub").join("..")] {
            let g = InstalledGame {
                app_id: 99,
                name: "Evil".into(),
                install_dir: bad_dir.clone(),
                library: lib.clone(),
                size_on_disk: 0,
                last_updated: None,
                last_played: None,
                playtime_minutes: None,
                state: model::InstallState::Installed,
                last_update_bytes: None,
            };
            assert!(try_uninstall_negative_fixture(&root, &g, &Progress::default()).is_err(), "accepted {bad_dir:?}");
            assert!(save.exists(), "deleted steamapps/compatdata via {bad_dir:?}!");
            assert!(common.exists(), "deleted steamapps/common via {bad_dir:?}!");
        }

        #[cfg(unix)]
        {
            let outside = root.join("outside");
            fs::create_dir_all(&outside).unwrap();
            let victim = outside.join("victim.txt");
            fs::write(&victim, b"do not delete").unwrap();
            let sym_game = common.join("SymGame");
            std::os::unix::fs::symlink(&outside, &sym_game).unwrap();
            fs::write(apps.join("appmanifest_77.acf"),
                r#""AppState" { "appid" "77" "name" "SymGame" "installdir" "SymGame" "StateFlags" "4" }"#).unwrap();

            let g = InstalledGame {
                app_id: 77,
                name: "SymGame".into(),
                install_dir: sym_game.clone(),
                library: lib.clone(),
                size_on_disk: 0,
                last_updated: None,
                last_played: None,
                playtime_minutes: None,
                state: model::InstallState::Installed,
                last_update_bytes: None,
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                // A top-level link cannot be a reviewed installation on ARM.
                // Keep both names, then test unlinking a link *inside* a real reviewed copy.
                let acf = manifest_file(&g);
                let bytes = fs::read(&acf).unwrap();
                assert!(try_uninstall_negative_fixture(&root, &g, &Progress::default()).is_err());
                assert_eq!(fs::read_link(&sym_game).unwrap(), outside);
                assert_eq!(fs::read(&acf).unwrap(), bytes);
                assert_eq!(fs::read(&victim).unwrap(), b"do not delete");
                fs::rename(&sym_game, root.join("refused-link")).unwrap();
                fs::create_dir(&sym_game).unwrap();
                std::os::unix::fs::symlink(&outside, sym_game.join("linked-data")).unwrap();
            }
            uninstall_fixture_copy(&root, &g, None).unwrap();
            assert_eq!(fs::read(&victim).unwrap(), b"do not delete", "uninstall followed a symlink");
            assert!(fs::symlink_metadata(&sym_game).is_err(), "symlink itself should be unlinked");
            assert!(!apps.join("appmanifest_77.acf").exists());
        }

        fs::remove_dir_all(&root).unwrap();
    }

    fn temp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("aurora-manage-{tag}-{}-{}", std::process::id(), next_temp_tag()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn make_test_game(lib: &Path, app_id: AppId, folder: &str, name: &str, with_workshop: bool) -> InstalledGame {
        let apps = lib.join("steamapps");
        let common = apps.join("common");
        let dir = common.join(folder);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("empty_sub")).unwrap();
        fs::write(dir.join("readme.txt"), b"hello aurora").unwrap();
        fs::write(dir.join("bin").join("run.sh"), b"#!/bin/sh\necho ok\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("bin").join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let acf = format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"installdir\"\t\t\"{folder}\"\n\t\"buildid\"\t\t\"4242\"\n\t\"SizeOnDisk\"\t\t\"30\"\n\t\"StateFlags\"\t\t\"4\"\n}}\n"
        );
        fs::write(apps.join(format!("appmanifest_{app_id}.acf")), acf).unwrap();

        if with_workshop {
            let ws = apps.join("workshop");
            let item_dir = ws.join("content").join(app_id.to_string()).join("9001");
            fs::create_dir_all(&item_dir).unwrap();
            fs::write(item_dir.join("mod.pak"), b"workshop-payload").unwrap();
            let ws_acf = format!(
                "\"AppWorkshop\"\n{{\n\t\"appid\"\t\t\"{app_id}\"\n\t\"WorkshopItemsInstalled\"\n\t{{\n\t\t\"9001\"\n\t\t{{\n\t\t\t\"size\"\t\t\"16\"\n\t\t\t\"timeupdated\"\t\t\"1700000000\"\n\t\t}}\n\t}}\n}}\n"
            );
            fs::write(ws.join(format!("appworkshop_{app_id}.acf")), ws_acf).unwrap();
        }

        InstalledGame {
            app_id,
            name: name.into(),
            install_dir: dir,
            library: lib.to_path_buf(),
            size_on_disk: 30,
            last_updated: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
            last_update_bytes: None,
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_rollback_keeps_changed_or_replaced_workshop_manifest() {
        for scenario in ["original", "edited", "replaced"] {
            let root = temp_root("rollback-proof");
            let path = root.join("workshop.acf");
            let mut published = Created::default();
            publish_move_acf(&mut published, &root.join("stage"), b"old", &path).unwrap();
            if scenario == "edited" {
                fs::write(&path, b"new").unwrap();
            } else if scenario == "replaced" {
                fs::rename(&path, root.join("first")).unwrap();
                fs::write(&path, b"old").unwrap();
            }
            rollback_move_acf(&published, &path, b"old");
            match scenario {
                "edited" => assert_eq!(fs::read(&path).unwrap(), b"new"),
                "replaced" => assert_eq!(fs::read(&path).unwrap(), b"old"),
                _ => assert!(!path.exists()),
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_source_must_survive_the_first_mount_probe() {
        for fast in [false, true] {
            for workshop in [false, true] {
                let root = temp_root("move-rebound");
                let from = root.join("source");
                let to = root.join("copy");
                fs::create_dir(&to).unwrap();
                let game = make_test_game(&from, 620, "Synthetic", "Synthetic", true);
                let source = if workshop {
                    from.join("steamapps/workshop/content/620")
                } else {
                    game.install_dir.clone()
                };
                let first = std::cell::Cell::new(true);
                let result = move_game_checked(&game, &to, &Progress::default(), fast, |step| {
                    if matches!(step, MoveStep::Prepare) && first.replace(false) {
                        fs::rename(&source, root.join("saved")).unwrap();
                        fs::create_dir(&source).unwrap();
                        fs::write(source.join("foreign"), b"other").unwrap();
                    }
                    Ok(())
                });
                assert_eq!(result.unwrap_err(), MOVE_CHANGED);
                assert_eq!(fs::read(source.join("foreign")).unwrap(), b"other");
                assert!(from.join("steamapps/appmanifest_620.acf").is_file());
                assert!(!to.join("steamapps/common/Synthetic").exists());
                fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_staging_replacement_survives_cancel_and_commit() {
        for cancel in [true, false] {
            for directory in [true, false] {
                let root = temp_root("move-stage-replaced");
                let from = root.join("source");
                let to = root.join("copy");
                fs::create_dir(&to).unwrap();
                let game = make_test_game(&from, 620, "Synthetic", "Synthetic", true);
                let progress = Progress::default();
                let prepared = std::cell::Cell::new(false);
                let apps = to.join("steamapps");
                let (parent, prefix) = if directory {
                    (apps.join("common"), ".aurora-move-620-")
                } else {
                    (apps.clone(), ".aurora-move-acf-620-")
                };
                let stage = || fs::read_dir(&parent).unwrap().flatten()
                    .find(|e| e.file_name().to_string_lossy().starts_with(prefix)).unwrap().path();
                let result = move_game_checked(&game, &to, &progress, false, |step| {
                    if matches!(step, MoveStep::Prepare) && prepared.replace(true) {
                        let path = stage();
                        fs::rename(&path, root.join("original")).unwrap();
                        if directory {
                            fs::create_dir(&path).unwrap();
                            fs::write(path.join("late"), b"not staged").unwrap();
                        } else {
                            fs::copy(root.join("original"), &path).unwrap();
                        }
                        progress.cancel.store(cancel, Ordering::Relaxed);
                    }
                    Ok(())
                });
                assert_eq!(result.unwrap_err(), MOVE_CHANGED);
                if directory {
                    assert_eq!(fs::read(stage().join("late")).unwrap(), b"not staged");
                } else {
                    assert_eq!(fs::read(stage()).unwrap(), fs::read(root.join("original")).unwrap());
                }
                assert!(!apps.join("appmanifest_620.acf").exists());
                assert_eq!(fs::read(game.install_dir.join("readme.txt")).unwrap(), b"hello aurora");
                assert!(from.join("steamapps/workshop/content/620/9001/mod.pak").is_file());
                fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_cleanup_keeps_source_on_late_same_size_replacement() {
        for replace_source in [true, false] {
            let root = temp_root("late-copy");
            let from = root.join("source");
            let to = root.join("copy");
            for dir in [&from, &to] {
                fs::create_dir(dir).unwrap();
                fs::write(dir.join("save"), b"old").unwrap();
            }
            let tree = walk_dir_no_symlinks(&from).unwrap();
            let stamp = move_pair(
                &move_metadata(&from.join("save"), true).unwrap(),
                &move_metadata(&to.join("save"), true).unwrap(), false,
            );
            let changed = if replace_source { &from } else { &to };
            fs::rename(changed.join("save"), root.join("original")).unwrap();
            fs::write(changed.join("save"), b"new").unwrap();
            assert_eq!(remove_moved_files(&from, &tree, &to, &[stamp], || Ok(())).unwrap_err(), MOVE_CHANGED);
            assert_eq!(fs::read(from.join("save")).unwrap(), if replace_source { b"new" } else { b"old" });
            assert_eq!(fs::read(changed.join("save")).unwrap(), b"new");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_cleanup_stops_after_workshop_if_the_selected_volume_disappears() {
        let root = temp_root("late-volume");
        let from = root.join("source");
        let to = root.join("copy");
        fs::create_dir(&to).unwrap();
        let game = make_test_game(&from, 620, "Synthetic", "Synthetic", true);
        let workshop = from.join("steamapps/workshop/content/620");
        let result = move_game_checked(&game, &to, &Progress::default(), false, |step| {
            if matches!(step, MoveStep::Copied) && !workshop.exists() {
                return Err("lost volume".into());
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err(), "lost volume");
        assert_eq!(fs::read(game.install_dir.join("readme.txt")).unwrap(), b"hello aurora");
        for lib in [&from, &to] {
            assert!(lib.join("steamapps/appmanifest_620.acf").is_file());
            assert!(lib.join("steamapps/workshop/appworkshop_620.acf").is_file());
        }
        assert_eq!(fs::read(to.join("steamapps/workshop/content/620/9001/mod.pak")).unwrap(), b"workshop-payload");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_cleanup_tolerates_another_link_being_retired() {
        let root = temp_root("copy-links");
        let from = root.join("source");
        let to = root.join("copy");
        fs::create_dir(&to).unwrap();
        let game = make_test_game(&from, 620, "Synthetic", "Synthetic", true);
        fs::hard_link(game.install_dir.join("readme.txt"), game.install_dir.join("second")).unwrap();
        move_game_impl(&game, &to, &Progress::default(), false).unwrap();
        for file in ["readme.txt", "second"] {
            assert_eq!(fs::read(to.join("steamapps/common/Synthetic").join(file)).unwrap(), b"hello aurora");
        }
        assert!(!game.install_dir.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn move_game_never_clobbers_a_late_manifest_or_loses_workshop_on_rollback() {
        for fast in [true, false] {
            let root = temp_root("move-collision");
            let src = root.join("source");
            let dst = root.join("destination");
            fs::create_dir_all(&dst).unwrap();
            let game = make_test_game(&src, 620, "Synthetic", "Synthetic", true);
            let acf = "steamapps/appmanifest_620.acf";
            let workshop = "steamapps/workshop/appworkshop_620.acf";
            let original = fs::read(src.join(workshop)).unwrap();
            let prepared = std::cell::Cell::new(false);
            let result = move_game_checked(&game, &dst, &Progress::default(), fast, |step| {
                if matches!(step, MoveStep::Prepare) && prepared.replace(true) {
                    // A different install took the name after destination validation.
                    fs::write(dst.join(acf), b"other install").unwrap();
                }
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(fs::read(dst.join(acf)).unwrap(), b"other install");
            assert!(src.join(acf).is_file());
            assert_eq!(fs::read(src.join(workshop)).unwrap(), original);
            assert_eq!(fs::read(src.join("steamapps/common/Synthetic/readme.txt")).unwrap(), b"hello aurora");
            assert_eq!(fs::read(src.join("steamapps/workshop/content/620/9001/mod.pak")).unwrap(), b"workshop-payload");
            assert!(!dst.join(workshop).exists());
            assert!(!dst.join("steamapps/common/Synthetic").exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn move_game_keeps_source_manifests_if_renamed_content_is_missing() {
        for rel in ["common/Synthetic/readme.txt", "workshop/content/620/9001/mod.pak"] {
            let root = temp_root("rename-incomplete");
            let src = root.join("source");
            let dst = root.join("destination");
            fs::create_dir_all(&dst).unwrap();
            let game = make_test_game(&src, 620, "Synthetic", "Synthetic", true);
            let missing = dst.join("steamapps").join(rel);
            let result = move_game_checked(&game, &dst, &Progress::default(), true, |step| {
                if matches!(step, MoveStep::Renamed) && missing.exists() {
                    fs::rename(&missing, root.join("moved-during-verification")).unwrap();
                }
                Ok(())
            });
            assert_eq!(result.unwrap_err(), MOVE_CHANGED);
            assert!(src.join("steamapps/appmanifest_620.acf").is_file());
            assert!(src.join("steamapps/workshop/appworkshop_620.acf").is_file());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn move_cancel_after_publication_reports_the_retained_source() {
        let root = temp_root("cancel-published");
        let from = root.join("source");
        let to = root.join("copy");
        fs::create_dir(&to).unwrap();
        let game = make_test_game(&from, 620, "Synthetic", "Synthetic", true);
        let progress = Progress::default();
        let result = move_game_checked(&game, &to, &progress, false, |step| {
            if matches!(step, MoveStep::Copied) {
                progress.cancel.store(true, Ordering::Relaxed);
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err(), MOVE_COPY_CANCELLED);
        for base in [&from, &to] {
            assert!(base.join("steamapps/appmanifest_620.acf").is_file());
            assert_eq!(fs::read(base.join("steamapps/common/Synthetic/readme.txt")).unwrap(), b"hello aurora");
            assert_eq!(fs::read(base.join("steamapps/workshop/content/620/9001/mod.pak")).unwrap(), b"workshop-payload");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_game_stops_before_cleaning_the_source_if_the_volume_changes() {
        for fast in [true, false] {
            let root = temp_root("move-swap");
            let src = root.join("source");
            let dst = root.join("destination");
            fs::create_dir_all(&dst).unwrap();
            let game = make_test_game(&src, 620, "Synthetic", "Synthetic", true);
            let result = move_game_checked(&game, &dst, &Progress::default(), fast, |step| match step {
                MoveStep::Renamed | MoveStep::Copied => Err("library changed".to_owned()),
                _ => Ok(()),
            });
            assert_eq!(result.err().as_deref(), Some("library changed"));
            for base in [&src, &dst] {
                assert!(base.join("steamapps/appmanifest_620.acf").is_file());
                assert!(base.join("steamapps/workshop/appworkshop_620.acf").is_file());
            }
            assert_eq!(fs::read(dst.join("steamapps/common/Synthetic/readme.txt")).unwrap(), b"hello aurora");
            if !fast {
                assert_eq!(fs::read(src.join("steamapps/common/Synthetic/readme.txt")).unwrap(), b"hello aurora");
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn wave9_move_capacity_never_falls_back_to_an_ancestor_or_unknown_disk() {
        assert!(check_move_capacity(1, None).is_err());
        assert!(check_move_capacity(0, Some(0)).is_err());
        assert!(check_move_capacity(2, Some(1)).is_err());
        assert!(check_move_capacity(u64::MAX, Some(u64::MAX)).is_ok());
    }

    #[test]
    fn move_game_cross_dir_copy_and_same_fs_rename_with_workshop() {
        let root = temp_root("move");
        let lib1 = root.join("lib1");
        let lib2 = root.join("lib2");
        let lib3 = root.join("lib3");
        fs::create_dir_all(&lib1).unwrap();
        fs::create_dir_all(&lib2).unwrap();
        fs::create_dir_all(&lib3).unwrap();

        let game = make_test_game(&lib1, 620, "Portal 2", "Portal 2", true);

        // 1) Cross-filesystem copy+verify path (allow_rename = false).
        let p_copy = Progress::default();
        let rep1 = move_game_impl(&game, &lib2, &p_copy, false).unwrap();
        assert!(!rep1.used_rename);
        assert!(rep1.workshop_moved);
        assert_eq!(rep1.files_moved, 3);
        assert!((p_copy.fraction() - 1.0).abs() < 0.001);
        assert!(!lib1.join("steamapps/appmanifest_620.acf").exists());
        assert!(!lib1.join("steamapps/common/Portal 2").exists());
        assert!(!lib1.join("steamapps/workshop/appworkshop_620.acf").exists());
        assert!(!lib1.join("steamapps/workshop/content/620").exists());

        assert_eq!(fs::read(lib2.join("steamapps/common/Portal 2/readme.txt")).unwrap(), b"hello aurora");
        assert!(lib2.join("steamapps/common/Portal 2/empty_sub").is_dir());
        assert_eq!(fs::read(lib2.join("steamapps/workshop/content/620/9001/mod.pak")).unwrap(), b"workshop-payload");
        assert!(lib2.join("steamapps/workshop/appworkshop_620.acf").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(lib2.join("steamapps/common/Portal 2/bin/run.sh")).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "executable bit should be preserved");
        }
        let scanned2 = crate::scan_library(&lib2);
        assert_eq!(scanned2.len(), 1);
        assert_eq!(scanned2[0].app_id, 620);
        assert!(crate::scan_library(&lib1).is_empty());

        // 2) Same-filesystem atomic rename path (`move_game`).
        let moved_game = scanned2.into_iter().next().unwrap();
        let p_ren = Progress::default();
        let rep2 = move_game(&moved_game, &lib3, &p_ren).unwrap();
        assert!(rep2.used_rename);
        assert!(rep2.workshop_moved);
        assert!((p_ren.fraction() - 1.0).abs() < 0.001);
        assert!(!lib2.join("steamapps/appmanifest_620.acf").exists());
        assert!(!lib2.join("steamapps/common/Portal 2").exists());
        assert_eq!(fs::read(lib3.join("steamapps/common/Portal 2/bin/run.sh")).unwrap(), b"#!/bin/sh\necho ok\n");
        assert_eq!(fs::read(lib3.join("steamapps/workshop/content/620/9001/mod.pak")).unwrap(), b"workshop-payload");
        assert_eq!(crate::scan_library(&lib3).len(), 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_game_refuses_downloading_same_lib_existing_dest_and_cancel() {
        let root = temp_root("move-guards");
        let lib1 = root.join("lib1");
        let lib2 = root.join("lib2");
        fs::create_dir_all(&lib1).unwrap();
        fs::create_dir_all(&lib2).unwrap();

        let mut game = make_test_game(&lib1, 440, "TF2", "Team Fortress 2", false);
        game.state = InstallState::Downloading;
        assert!(move_game(&game, &lib2, &Progress::default()).is_err());
        game.state = InstallState::Installed;

        // Same library refused.
        assert!(move_game(&game, &lib1, &Progress::default()).is_err());

        // Existing destination dir refused without deleting destination or source.
        fs::create_dir_all(lib2.join("steamapps/common/TF2")).unwrap();
        fs::write(lib2.join("steamapps/common/TF2/keep.txt"), b"keep").unwrap();
        assert!(move_game(&game, &lib2, &Progress::default()).is_err());
        assert!(lib2.join("steamapps/common/TF2/keep.txt").exists());
        assert!(game.install_dir.join("readme.txt").exists());
        fs::remove_dir_all(lib2.join("steamapps/common/TF2")).unwrap();

        // Cancellation preserves source and cleans staging.
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        assert!(move_game_impl(&game, &lib2, &p, false).is_err());
        assert!(game.install_dir.join("readme.txt").exists());
        assert!(lib1.join("steamapps/appmanifest_440.acf").exists());
        assert!(!lib2.join("steamapps/appmanifest_440.acf").exists());
        let left: Vec<_> = fs::read_dir(lib2.join("steamapps/common")).unwrap().flatten().collect();
        assert!(left.is_empty(), "staging should be cleaned up: {left:?}");

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn restore_rollback_leaves_replaced_public_names_untouched() {
        let root = temp_root("restore-replaced");
        for directory in [false, true] {
            let stage = root.join("stage");
            let published = root.join("published");
            let saved = root.join("saved");
            let mut files = Created::default();
            if directory { fs::create_dir(&stage).unwrap(); } else { fs::write(&stage, b"own").unwrap(); }
            files.publish(&stage, &published).unwrap();
            fs::rename(&published, &saved).unwrap();
            if directory { fs::create_dir(&published).unwrap(); }
            let other = if directory { published.join("late") } else { published.clone() };
            fs::write(&other, b"another installation").unwrap();
            files.rollback(&published, directory);
            assert_eq!(fs::read(&other).unwrap(), b"another installation");
            if !directory {
                fs::remove_file(&published).unwrap();
                fs::remove_file(&saved).unwrap();
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn backup_reservation_and_rollback_preserve_other_artifacts() {
        let root = temp_root("backup-reservation");
        let lib = root.join("lib");
        let game = make_test_game(&lib, 730, "CS2", "CS2", false);
        let dest = root.join("dest");
        fs::create_dir_all(dest.join(".aurora-backup.lock")).unwrap();
        assert!(backup_game(&game, &dest, &Progress::default()).unwrap_err().contains("reserve"));
        assert!(dest.join(".aurora-backup.lock").is_dir());
        fs::write(root.join("source"), b"new").unwrap();
        fs::write(dest.join("other"), b"previous").unwrap();
        let artifacts = [
            (root.join("source"), dest.join("new"), false),
            (root.join("missing"), dest.join("other"), false),
        ];
        assert!(publish_backup(&artifacts).is_err());
        assert!(!dest.join("new").exists());
        assert_eq!(fs::read(dest.join("other")).unwrap(), b"previous");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_dotdot_and_symlinks_in_move_backup_and_restore() {
        let root = temp_root("sec");
        let lib1 = root.join("lib1");
        let lib2 = root.join("lib2");
        let outside = root.join("outside");
        let bkp = root.join("backup");
        fs::create_dir_all(&lib1).unwrap();
        fs::create_dir_all(&lib2).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();

        let game = make_test_game(&lib1, 730, "CS2", "Counter-Strike 2", false);

        // `..` traversal rejected everywhere.
        let mut bad = game.clone();
        bad.install_dir = lib1.join("steamapps/common/..").join("common/CS2");
        assert!(move_game(&bad, &lib2, &Progress::default()).is_err());
        assert!(backup_game(&bad, &bkp, &Progress::default()).is_err());
        assert!(move_game(&game, &lib2.join("..").join("lib2"), &Progress::default()).is_err());
        assert!(backup_game(&game, &bkp.join("..").join("backup"), &Progress::default()).is_err());
        assert!(restore_game(&bkp.join("..").join("backup"), &lib2, &Progress::default()).is_err());
        assert!(restore_game(&bkp, &lib2.join("..").join("lib2"), &Progress::default()).is_err());

        #[cfg(unix)]
        {
            // Nested symlink inside game folder must be rejected by move & backup.
            let nested_sym = game.install_dir.join("escape");
            std::os::unix::fs::symlink(&outside, &nested_sym).unwrap();
            assert!(move_game(&game, &lib2, &Progress::default()).is_err());
            assert!(backup_game(&game, &bkp, &Progress::default()).is_err());
            assert!(outside.join("secret.txt").exists());
            fs::remove_file(&nested_sym).unwrap();

            // Clean backup first, then plant a symlink inside the backup and verify restore rejects it.
            backup_game(&game, &bkp, &Progress::default()).unwrap();
            std::os::unix::fs::symlink(outside.join("secret.txt"), bkp.join("common/CS2/planted")).unwrap();
            assert!(restore_game(&bkp, &lib2, &Progress::default()).is_err());
            assert!(!lib2.join("steamapps/common/CS2").exists());

            // Symlinked destination library must be rejected.
            let sym_lib = root.join("sym_lib");
            std::os::unix::fs::symlink(&lib2, &sym_lib).unwrap();
            assert!(move_game(&game, &sym_lib, &Progress::default()).is_err());
            assert!(restore_game(&bkp, &sym_lib, &Progress::default()).is_err());
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_and_restore_aurora_round_trip_and_integrity_checks() {
        let root = temp_root("backup-rt");
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let root = root.canonicalize().unwrap();
        let lib1 = root.join("lib1");
        let lib2 = root.join("lib2");
        let bkp = root.join("backups").join("Hades (1145360)");
        fs::create_dir_all(&lib1).unwrap();
        fs::create_dir_all(&lib2).unwrap();
        fs::create_dir_all(root.join("backups")).unwrap();

        let game = make_test_game(&lib1, 1145360, "Hades", "Hades", true);
        let p_bkp = Progress::default();
        let brep = backup_game(&game, &bkp, &p_bkp).unwrap();
        assert_eq!(brep.files_copied, 3);
        assert!((p_bkp.fraction() - 1.0).abs() < 0.001);
        assert!(bkp.join("aurora-backup.json").is_file());
        assert!(bkp.join("appmanifest_1145360.acf").is_file());
        assert!(bkp.join("common/Hades/readme.txt").is_file());

        let info = inspect_backup(&bkp).unwrap();
        assert!(info.is_aurora);
        assert_eq!(info.app_id, 1145360);
        assert_eq!(info.name, "Hades");
        assert_eq!(info.install_dir, "Hades");
        assert_eq!(info.build_id, 4242);
        assert_eq!(info.file_count, 2);

        // Corrupt a backed-up file: restore MUST fail SHA-256 check and leave lib2 clean.
        let bad_bkp = root.join("bad_bkp");
        fs::create_dir_all(&bad_bkp).unwrap();
        let p_corrupt = Progress::default();
        backup_game(&game, &bad_bkp, &p_corrupt).unwrap();
        fs::write(bad_bkp.join("common/Hades/readme.txt"), b"TAMPERED!!!!").unwrap();
        let err = restore_game(&bad_bkp, &lib2, &Progress::default()).unwrap_err();
        assert!(err.contains("SHA-256") || err.contains("mismatch") || err.contains("size"), "unexpected err: {err}");
        assert!(!lib2.join("steamapps/common/Hades").exists());
        assert!(!lib2.join("steamapps/appmanifest_1145360.acf").exists());

        // Corrupt appmanifest_1145360.acf without updating aurora-backup.json: MUST fail.
        let bad_acf_bkp = root.join("bad_acf_bkp");
        backup_game(&game, &bad_acf_bkp, &Progress::default()).unwrap();
        let mut acf_text = fs::read_to_string(bad_acf_bkp.join("appmanifest_1145360.acf")).unwrap();
        acf_text.push_str("\n// tampered\n");
        fs::write(bad_acf_bkp.join("appmanifest_1145360.acf"), acf_text).unwrap();
        let err = restore_game(&bad_acf_bkp, &lib2, &Progress::default()).unwrap_err();
        assert!(err.contains("SHA-256") || err.contains("mismatch"), "unexpected err: {err}");

        // Valid round-trip restore into lib2, after the real reviewed removal
        // on ARM (legacy non-ARM behavior remains exercised elsewhere).
        uninstall_fixture_copy(&root, &game, None).unwrap();
        assert!(crate::scan_library(&lib1).is_empty());

        let p_res = Progress::default();
        let rrep = restore_game(&bkp, &lib2, &p_res).unwrap();
        assert!(rrep.verified_aurora);
        assert_eq!(rrep.app_id, 1145360);
        assert_eq!(rrep.files_restored, 3);
        assert!((p_res.fraction() - 1.0).abs() < 0.001);

        assert_eq!(fs::read(lib2.join("steamapps/common/Hades/readme.txt")).unwrap(), b"hello aurora");
        assert!(lib2.join("steamapps/common/Hades/empty_sub").is_dir());
        assert_eq!(fs::read(lib2.join("steamapps/workshop/content/1145360/9001/mod.pak")).unwrap(), b"workshop-payload");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(lib2.join("steamapps/common/Hades/bin/run.sh")).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "executable bit should be preserved on restore");
        }
        let scanned = crate::scan_library(&lib2);
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].app_id, 1145360);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn restore_confirmation_follows_the_selected_legacy_tree() {
        let root = temp_root("restore-reselect");
        let source = root.join("source");
        let backup = source.join("steamapps");
        let game = make_test_game(&source, 42, "Demo", "Demo", false);
        let expected = inspect_backup(&backup).unwrap();
        fs::rename(&game.install_dir, backup.join("Demo")).unwrap();
        let swapped = inspect_backup(&backup).unwrap();
        assert_ne!(expected, swapped);
        let result = restore_game_checked(&backup, &root, &Progress::default(), Some(&expected), None, |_| {
            panic!("a changed source must fail before writing")
        });
        assert!(result.is_err());
        let dest = root.join("dest");
        fs::create_dir(&dest).unwrap();
        let result = restore_game_checked(&backup, &dest, &Progress::default(), Some(&swapped), None, |peak| {
            if peak.is_some() && dest.join("steamapps/common").is_dir() {
                fs::write(backup.join("aurora-backup.json"), b"invalid").unwrap();
            }
            Ok(())
        });
        assert!(result.is_err());
        assert!(!dest.join("steamapps/common/Demo").exists());
        assert!(!dest.join("steamapps/appmanifest_42.acf").exists());
        assert_eq!(fs::read(backup.join("Demo/readme.txt")).unwrap(), b"hello aurora");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn restore_other_owner_and_unreadable_rows_are_not_free_space() {
        let root = temp_root("restore-owners");
        let source = root.join("source");
        let dest = root.join("dest");
        let backup = source.join("steamapps");
        make_test_game(&source, 42, "Demo", "Demo", false);
        let expected = inspect_backup(&backup).unwrap();
        let other = make_test_game(&dest, 43, "Demo", "Other", false);
        fs::remove_dir_all(&other.install_dir).unwrap();
        let (id, _) = crate::odin_storage::preview(&dest, None).unwrap();
        let r = restore_selected(&backup, &dest, &Progress::default(), &expected, &id);
        assert_eq!(r.unwrap_err(), crate::odin_storage::StorageError::Occupied.to_string());
        let apps = dest.join("steamapps");
        let claim = apps.join("appmanifest_43.acf");
        let existing = fs::read(&claim).unwrap();
        fs::remove_file(&claim).unwrap();
        let prepared = std::cell::Cell::new(false);
        let r = restore_game_checked(&backup, &dest, &Progress::default(), Some(&expected), Some(&apps), |peak| {
            if peak.is_some() && prepared.replace(true) {
                fs::write(&claim, &existing).unwrap();
            }
            Ok(())
        });
        assert_eq!(r.unwrap_err(), crate::odin_storage::StorageError::Occupied.to_string());
        assert_eq!(fs::read(&claim).unwrap(), existing);
        assert_eq!(fs::read_dir(apps.join("common")).unwrap().count(), 0);
        assert!(!apps.join("appmanifest_42.acf").exists());
        fs::write(&claim, b"\"AppState\" {}").unwrap();
        assert!(!crate::scan_rows(&dest, false).1);
        assert!(crate::move_owners(&dest).is_err());
        assert!(!other.install_dir.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_supports_standard_steam_backup_layouts() {
        let root = temp_root("std-bkp");

        // Layout A: <bkp>/appmanifest_<id>.acf + <bkp>/common/<installdir>
        let bkp_a = root.join("layout_a");
        fs::create_dir_all(bkp_a.join("common/GameA")).unwrap();
        fs::write(bkp_a.join("common/GameA/data.bin"), b"payload-a").unwrap();
        fs::write(
            bkp_a.join("appmanifest_101.acf"),
            "\"AppState\" { \"appid\" \"101\" \"name\" \"Game A\" \"installdir\" \"GameA\" \"StateFlags\" \"4\" }",
        )
        .unwrap();
        let lib_a = root.join("lib_a");
        fs::create_dir_all(&lib_a).unwrap();
        let info_a = inspect_backup(&bkp_a).unwrap();
        assert!(!info_a.is_aurora);
        assert_eq!(info_a.app_id, 101);
        let rep_a = restore_game(&bkp_a, &lib_a, &Progress::default()).unwrap();
        assert!(!rep_a.verified_aurora);
        assert_eq!(fs::read(lib_a.join("steamapps/common/GameA/data.bin")).unwrap(), b"payload-a");
        assert_eq!(crate::scan_library(&lib_a).len(), 1);

        // Layout B: <bkp>/steamapps/appmanifest_<id>.acf + <bkp>/steamapps/common/<installdir>
        let bkp_b = root.join("layout_b");
        fs::create_dir_all(bkp_b.join("steamapps/common/GameB")).unwrap();
        fs::write(bkp_b.join("steamapps/common/GameB/data.bin"), b"payload-b").unwrap();
        fs::write(
            bkp_b.join("steamapps/appmanifest_102.acf"),
            "\"AppState\" { \"appid\" \"102\" \"name\" \"Game B\" \"installdir\" \"GameB\" \"StateFlags\" \"4\" }",
        )
        .unwrap();
        let lib_b = root.join("lib_b");
        fs::create_dir_all(&lib_b).unwrap();
        restore_game(&bkp_b, &lib_b, &Progress::default()).unwrap();
        assert_eq!(fs::read(lib_b.join("steamapps/common/GameB/data.bin")).unwrap(), b"payload-b");
        assert_eq!(crate::scan_library(&lib_b)[0].app_id, 102);

        // Layout C: <bkp>/appmanifest_<id>.acf + <bkp>/<installdir>
        let bkp_c = root.join("layout_c");
        fs::create_dir_all(bkp_c.join("GameC")).unwrap();
        fs::write(bkp_c.join("GameC/data.bin"), b"payload-c").unwrap();
        fs::write(
            bkp_c.join("appmanifest_103.acf"),
            "\"AppState\" { \"appid\" \"103\" \"name\" \"Game C\" \"installdir\" \"GameC\" \"StateFlags\" \"4\" }",
        )
        .unwrap();
        let lib_c = root.join("lib_c");
        fs::create_dir_all(&lib_c).unwrap();
        restore_game(&bkp_c, &lib_c, &Progress::default()).unwrap();
        assert_eq!(fs::read(lib_c.join("steamapps/common/GameC/data.bin")).unwrap(), b"payload-c");
        assert_eq!(crate::scan_library(&lib_c)[0].app_id, 103);

        // Tampered aurora-backup.json traversal rejected.
        let bkp_bad_json = root.join("bad_json");
        fs::create_dir_all(bkp_bad_json.join("common/Evil")).unwrap();
        fs::write(bkp_bad_json.join("appmanifest_104.acf"), "\"AppState\" { \"appid\" \"104\" \"installdir\" \"Evil\" }").unwrap();
        fs::write(
            bkp_bad_json.join("aurora-backup.json"),
            r#"{"version":1,"app_id":104,"name":"Evil","install_dir":"../Evil","build_id":1,"created_at":1,"total_bytes":0,"appmanifest":"appmanifest_104.acf","appmanifest_sha256":"0000000000000000000000000000000000000000000000000000000000000000","files":[]}"#,
        )
        .unwrap();
        assert!(inspect_backup(&bkp_bad_json).is_err());

        // Refuses restoring onto an existing installation without clobbering it.
        assert!(restore_game(&bkp_c, &lib_c, &Progress::default()).is_err());
        assert_eq!(fs::read(lib_c.join("steamapps/common/GameC/data.bin")).unwrap(), b"payload-c");

        // Refuses symlink inside a standard Steam backup folder.
        #[cfg(unix)]
        {
            let outside = root.join("outside_std");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("leak.txt"), b"secret").unwrap();
            std::os::unix::fs::symlink(outside.join("leak.txt"), bkp_c.join("GameC/sym")).unwrap();
            let lib_c2 = root.join("lib_c2");
            fs::create_dir_all(&lib_c2).unwrap();
            assert!(restore_game(&bkp_c, &lib_c2, &Progress::default()).is_err());
            assert!(!lib_c2.join("steamapps/common/GameC").exists());
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn build_test_depot_manifest(depot: u32, gid: u64, entries: &[(&str, &[u8])]) -> Vec<u8> {
        encode_test_depot_mappings(depot, gid, entries.iter().map(|(name, bytes)| {
            proto::content_manifest_payload::FileMapping {
                filename: Some((*name).into()),
                size: Some(bytes.len() as u64),
                sha_content: Some(Sha1::digest(bytes).to_vec()),
                ..Default::default()
            }
        }).collect())
    }

    fn encode_test_depot_mappings(
        depot: u32, gid: u64, mappings: Vec<proto::content_manifest_payload::FileMapping>,
    ) -> Vec<u8> {
        let payload = proto::ContentManifestPayload { mappings }.encode_to_vec();
        let meta = proto::ContentManifestMetadata {
            depot_id: Some(depot),
            gid_manifest: Some(gid),
            ..Default::default()
        }
        .encode_to_vec();
        let mut data = Vec::new();
        data.extend(PAYLOAD_MAGIC.to_le_bytes());
        data.extend((payload.len() as u32).to_le_bytes());
        data.extend(payload);
        data.extend(METADATA_MAGIC.to_le_bytes());
        data.extend((meta.len() as u32).to_le_bytes());
        data.extend(meta);
        data.extend(END_MAGIC.to_le_bytes());
        data
    }

    fn zero_byte_mapping(name: &str, digest: [u8; 20]) -> proto::content_manifest_payload::FileMapping {
        proto::content_manifest_payload::FileMapping {
            filename: Some(name.into()), size: Some(0), sha_content: Some(digest.to_vec()),
            ..Default::default()
        }
    }

    #[test]
    fn w112_manifest_zero_byte_records_must_be_explicit_and_chunkless() {
        let zero = zero_byte_mapping("empty", ZERO_SHA1);
        let legacy = zero_byte_mapping("legacy", EMPTY_SHA1);
        for expected in [zero.clone(), legacy] {
            let data = encode_test_depot_mappings(42, 9, vec![expected.clone()]);
            let parsed = read_manifest_for(&data, Some((42, 9))).unwrap().unwrap();
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].size, 0);
            assert_eq!(parsed[0].sha1, expected.sha_content.unwrap());
        }

        let mut with_chunk = zero.clone();
        with_chunk.chunks.push(Default::default());
        let mut missing_size = zero.clone();
        missing_size.size = None;
        let mut missing_sha = zero.clone();
        missing_sha.sha_content = None;
        let mut wrong_len = zero.clone();
        wrong_len.sha_content = Some(vec![0; 19]);
        let mut too_long = zero.clone();
        too_long.sha_content = Some(vec![0; 21]);
        let mut nonzero_size = zero.clone();
        nonzero_size.size = Some(1);
        let mut malformed_link = zero.clone();
        malformed_link.flags = Some(0x200);
        for bad in [
            with_chunk, missing_size, missing_sha, wrong_len, too_long, nonzero_size,
            malformed_link, zero_byte_mapping("empty", [0x11; 20]),
        ] {
            let data = encode_test_depot_mappings(42, 9, vec![zero.clone(), bad]);
            assert!(read_manifest_for(&data, Some((42, 9))).is_err());
        }

        // Neither the directory nor the real link is a verified regular file;
        // preserve the existing exclusion of these mappings.
        let mut dir = zero.clone();
        dir.filename = Some("dir".into());
        dir.flags = Some(64);
        dir.sha_content = None;
        let mut link = zero.clone();
        link.filename = Some("link".into());
        link.flags = Some(0x200);
        link.linktarget = Some("empty".into());
        let data = encode_test_depot_mappings(42, 9, vec![zero, dir, link]);
        let parsed = read_manifest_for(&data, Some((42, 9))).unwrap().unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].path, "empty");
    }

    #[test]
    fn w112_verify_steam_zero_byte_manifest_and_reject_nonempty_or_bad_digest() {
        // Create a new, exclusive local temporary fixture. Never reuse, delete,
        // or traverse pre-existing directories; no real game/Steam paths.
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!(
            "aurora-manage-w112-zero-{}-{nonce}", next_temp_tag()
        ));
        fs::create_dir(&root).unwrap();
        let steam = root.join("steam");
        let lib = root.join("library");
        let depotcache = steam.join("depotcache");
        let game_dir = lib.join("steamapps/common/ZeroVerifyFixture");
        fs::create_dir_all(&depotcache).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("empty"), b"").unwrap();
        fs::write(game_dir.join("legacy"), b"").unwrap();
        fs::write(game_dir.join("payload.bin"), b"abc").unwrap();

        let first = vec![
            zero_byte_mapping("empty", ZERO_SHA1),
            zero_byte_mapping("legacy", EMPTY_SHA1),
            proto::content_manifest_payload::FileMapping {
                filename: Some("payload.bin".into()), size: Some(3),
                sha_content: Some(Sha1::digest(b"abc").to_vec()), ..Default::default()
            },
        ];
        let p1 = depotcache.join("701_9999.manifest");
        fs::write(&p1, encode_test_depot_mappings(701, 9999, first.clone())).unwrap();
        // Identical file overlap with the alternate accepted encoding.
        fs::write(depotcache.join("702_8888.manifest"), encode_test_depot_mappings(
            702, 8888, vec![zero_byte_mapping("empty", EMPTY_SHA1)],
        )).unwrap();
        let acf = concat!(
            "\"AppState\"\n{\n",
            "\t\"appid\"\t\"700\"\n",
            "\t\"name\"\t\"ZeroVerifyFixture\"\n",
            "\t\"installdir\"\t\"ZeroVerifyFixture\"\n",
            "\t\"StateFlags\"\t\"4\"\n",
            "\t\"InstalledDepots\"\n\t{\n",
            "\t\t\"701\"\t{ \"manifest\" \"9999\" \"size\" \"3\" }\n",
            "\t\t\"702\"\t{ \"manifest\" \"8888\" \"size\" \"0\" }\n",
            "\t}\n}\n",
        );
        fs::write(lib.join("steamapps/appmanifest_700.acf"), acf).unwrap();
        let game = InstalledGame {
            app_id: 700, name: "ZeroVerifyFixture".into(), install_dir: game_dir.clone(),
            library: lib, size_on_disk: 3, last_updated: None, last_update_bytes: None,
            last_played: None, playtime_minutes: None, state: InstallState::Installed,
        };
        let progress = Progress::default();
        let report = verify(&steam, &game, &progress);
        assert!(report.healthy());
        assert_eq!((report.files, report.ok), (3, 3));
        assert!(report.corrupt.is_empty() && report.missing.is_empty());
        assert_eq!(progress.total_bytes.load(Ordering::Relaxed), 3);
        assert_eq!(progress.done_bytes.load(Ordering::Relaxed), 3);

        fs::write(game_dir.join("empty"), b"x").unwrap();
        let report = verify(&steam, &game, &Progress::default());
        assert!(!report.healthy());
        assert_eq!((report.files, report.ok), (3, 2));
        assert_eq!(report.corrupt, vec!["empty"]);
        fs::write(game_dir.join("empty"), b"").unwrap();

        fs::write(game_dir.join("payload.bin"), b"abd").unwrap();
        let report = verify(&steam, &game, &Progress::default());
        assert!(!report.healthy());
        assert_eq!(report.corrupt, vec!["payload.bin"]);
        fs::write(game_dir.join("payload.bin"), b"abc").unwrap();

        // Even if another depot has a valid overlapping file, the malformed
        // manifest cannot disappear silently or yield a healthy report.
        let mut bad = first.clone();
        bad[0].sha_content = Some(vec![0x11; 20]);
        fs::write(&p1, encode_test_depot_mappings(701, 9999, bad)).unwrap();
        let report = verify(&steam, &game, &Progress::default());
        assert!(!report.healthy());
        assert_eq!(report.unchecked_depots, vec![701]);

        let mut bad = first.clone();
        bad[2].sha_content = Some(ZERO_SHA1.to_vec());
        fs::write(&p1, encode_test_depot_mappings(701, 9999, bad)).unwrap();
        let report = verify(&steam, &game, &Progress::default());
        assert!(!report.healthy());
        assert_eq!(report.unchecked_depots, vec![701]);
        fs::write(&p1, encode_test_depot_mappings(701, 9999, first)).unwrap();
        assert!(verify(&steam, &game, &Progress::default()).healthy());
    }

    #[test]
    fn soundtracks_under_music_or_music_manifests_are_refused_and_untouched() {
        let root = temp_root("soundtrack-guard");
        let internal = root.join("internal-btrfs");
        let sd = root.join("sdcard");
        let bkp = root.join("backup");
        fs::create_dir_all(internal.join("steamapps/music/Album OST")).unwrap();
        fs::create_dir_all(&sd).unwrap();
        fs::create_dir_all(&bkp).unwrap();
        fs::write(internal.join("steamapps/music/Album OST/01.flac"), b"lossless-audio").unwrap();
        let ost_acf = concat!(
            "\"AppState\"\n{\n",
            "\t\"appid\"\t\t\"8100\"\n",
            "\t\"name\"\t\t\"Album OST\"\n",
            "\t\"installdir\"\t\t\"Album OST\"\n",
            "\t\"StateFlags\"\t\t\"4\"\n",
            "}\n",
        );
        fs::write(internal.join("steamapps/appmanifest_8100.acf"), ost_acf).unwrap();

        let ost = InstalledGame {
            app_id: 8100,
            name: "Album OST".into(),
            install_dir: internal.join("steamapps/music/Album OST"),
            library: internal.clone(),
            size_on_disk: 14,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };

        assert!(move_game(&ost, &sd, &Progress::default()).is_err());
        assert!(move_game_impl(&ost, &sd, &Progress::default(), false).is_err());
        assert!(backup_game(&ost, &bkp, &Progress::default()).is_err());
        assert!(uninstall(&ost).is_err());
        assert_eq!(fs::read(internal.join("steamapps/music/Album OST/01.flac")).unwrap(), b"lossless-audio");
        assert!(internal.join("steamapps/appmanifest_8100.acf").is_file());
        assert!(!sd.join("steamapps/common/Album OST").exists());
        assert!(!sd.join("steamapps/music/Album OST").exists());

        // Even if a soundtrack row fell back to steamapps/common, a manifest carrying
        // Steam's soundtrack audio-format config is refused by move, backup, and uninstall.
        fs::create_dir_all(internal.join("steamapps/common/Shared Title")).unwrap();
        fs::create_dir_all(internal.join("steamapps/music/Shared Title")).unwrap();
        fs::write(internal.join("steamapps/common/Shared Title/file.dat"), b"common-data").unwrap();
        fs::write(internal.join("steamapps/music/Shared Title/track.mp3"), b"music-data").unwrap();
        let cfg_ost_acf = concat!(
            "\"AppState\"\n{\n",
            "\t\"appid\"\t\t\"8101\"\n",
            "\t\"name\"\t\t\"Shared Title Soundtrack\"\n",
            "\t\"installdir\"\t\t\"Shared Title\"\n",
            "\t\"StateFlags\"\t\t\"4\"\n",
            "\t\"UserConfig\"\n\t{\n\t\t\"additional_audio_formats\"\t\t\"flac\"\n\t}\n",
            "}\n",
        );
        fs::write(internal.join("steamapps/appmanifest_8101.acf"), cfg_ost_acf).unwrap();
        let fallback_ost = InstalledGame {
            app_id: 8101,
            name: "Shared Title Soundtrack".into(),
            install_dir: internal.join("steamapps/common/Shared Title"),
            library: internal.clone(),
            size_on_disk: 11,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        assert!(move_game(&fallback_ost, &sd, &Progress::default()).is_err());
        assert!(backup_game(&fallback_ost, &bkp, &Progress::default()).is_err());
        assert!(uninstall(&fallback_ost).is_err());
        assert_eq!(fs::read(internal.join("steamapps/music/Shared Title/track.mp3")).unwrap(), b"music-data");
        assert!(internal.join("steamapps/appmanifest_8101.acf").is_file());

        // Moving a real game in common leaves a sibling soundtrack under steamapps/music untouched.
        let real_game = make_test_game(&internal, 8102, "RealGame", "RealGame", false);
        fs::create_dir_all(internal.join("steamapps/music/RealGame")).unwrap();
        fs::write(internal.join("steamapps/music/RealGame/ost.flac"), b"keep-ost").unwrap();
        move_game_impl(&real_game, &sd, &Progress::default(), false).unwrap();
        assert_eq!(fs::read(sd.join("steamapps/common/RealGame/readme.txt")).unwrap(), b"hello aurora");
        assert_eq!(fs::read(internal.join("steamapps/music/RealGame/ost.flac")).unwrap(), b"keep-ost");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dual_drive_move_verifies_content_rejects_claims_overlaps_and_preserves_late_manifests() {
        let root = temp_root("dual-drive-hardening");
        let internal = root.join("internal-btrfs");
        let sd = root.join("sdcard");
        fs::create_dir_all(&internal).unwrap();
        fs::create_dir_all(&sd).unwrap();

        let game = make_test_game(&internal, 620, "Portal2", "Portal 2", true);
        let compat_save = internal.join("steamapps/compatdata/620/pfx/save.sav");
        fs::create_dir_all(compat_save.parent().unwrap()).unwrap();
        fs::write(&compat_save, b"user-save-v1").unwrap();

        // 1) Overlapping destination inside steamapps/compatdata is refused.
        assert!(move_game(&game, &internal.join("steamapps/compatdata"), &Progress::default()).is_err());
        assert_eq!(fs::read(&compat_save).unwrap(), b"user-save-v1");

        // 2) Destination manifest claiming the same installdir (even if common/Portal2 is missing) is refused.
        fs::create_dir_all(sd.join("steamapps/common")).unwrap();
        let other_claim = sd.join("steamapps/appmanifest_999.acf");
        fs::write(
            &other_claim,
            "\"AppState\" { \"appid\" \"999\" \"name\" \"Other\" \"installdir\" \"Portal2\" \"StateFlags\" \"4\" }",
        )
        .unwrap();
        assert!(move_game_impl(&game, &sd, &Progress::default(), false).is_err());
        assert!(other_claim.is_file());
        assert!(game.install_dir.join("readme.txt").is_file());
        fs::remove_file(&other_claim).unwrap();

        // 3) Same-size edit on source during cross-drive copy fails verification and keeps source & saves intact.
        let edited = std::cell::Cell::new(false);
        let res = move_game_checked(&game, &sd, &Progress::default(), false, |step| {
            if matches!(step, MoveStep::Copied) && !edited.replace(true) {
                // Same 12-byte length as "hello aurora" to verify byte-for-byte check_move_tree.
                fs::write(game.install_dir.join("readme.txt"), b"UPDATED SAVE").unwrap();
            }
            Ok(())
        });
        assert_eq!(res.unwrap_err(), MOVE_CHANGED);
        assert_eq!(fs::read(game.install_dir.join("readme.txt")).unwrap(), b"UPDATED SAVE");
        assert!(internal.join("steamapps/appmanifest_620.acf").is_file());
        assert_eq!(fs::read(&compat_save).unwrap(), b"user-save-v1");

        // 4) Late manifest collision on destination never clobbers the colliding manifest and rolls back cleanly.
        let sd2 = root.join("sdcard2");
        fs::create_dir_all(&sd2).unwrap();
        let prepared = std::cell::Cell::new(false);
        let res2 = move_game_checked(&game, &sd2, &Progress::default(), false, |step| {
            if matches!(step, MoveStep::Prepare) && prepared.replace(true) {
                fs::write(sd2.join("steamapps/appmanifest_620.acf"), b"foreign-manifest").unwrap();
            }
            Ok(())
        });
        assert!(res2.is_err());
        assert_eq!(fs::read(sd2.join("steamapps/appmanifest_620.acf")).unwrap(), b"foreign-manifest");
        assert!(!sd2.join("steamapps/common/Portal2").exists());
        assert!(!sd2.join("steamapps/workshop/appworkshop_620.acf").exists());
        assert!(internal.join("steamapps/appmanifest_620.acf").is_file());
        assert_eq!(fs::read(&compat_save).unwrap(), b"user-save-v1");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wave9_manifest_identity_requires_one_owner_and_one_folder() {
        let yes = r#""AppState" { "appid" "7" "installdir" "Game One" }"#;
        assert!(matches_selected_install(yes, 7, "Game One"));
        assert!(!matches_selected_install(yes, 8, "Game One"));
        assert!(!matches_selected_install(yes, 7, "Other folder"));
        assert!(!matches_selected_install(yes, 0, "Game One"));
        for no in [
            r#""AppState" { "appid" "7" "AppID" "8" "installdir" "Game One" }"#,
            r#""AppState" { "appid" "7" "installdir" "Game One" "installdir" "Other" }"#,
            r#""AppState" { "appid" "7" "installdir" "Game One" } "appstate" {}"#,
            r#""AppState" { "appid" "7" }"#,
            "",
        ] { assert!(!matches_selected_install(no, 7, "Game One")); }
    }

    #[test]
    fn wave9_uninstall_keeps_unowned_files_and_retires_only_a_matching_residual_manifest() {
        let root = uninstall_replay_root();
        let lib = root.join("lib");
        let game = make_test_game(&lib, 9, "Arcade", "Arcade", false);
        let acf = manifest_file(&game);
        let valid = fs::read(&acf).unwrap();
        let save = lib.join("steamapps/compatdata/9/pfx/save");
        fs::create_dir_all(save.parent().unwrap()).unwrap();
        fs::write(&save, b"my save").unwrap();
        for incomplete in ["", "broken", r#""AppState" { "appid" "9" }"#,
                           r#""AppState" { "appid" "8" "installdir" "Arcade" }"#] {
            fs::write(&acf, incomplete).unwrap();
            assert!(try_uninstall_negative_fixture(&root, &game, &Progress::default()).is_err());
            assert!(game.install_dir.join("readme.txt").is_file());
            assert_eq!(fs::read(&acf).unwrap(), incomplete.as_bytes());
        }
        fs::remove_file(&acf).unwrap();
        assert!(try_uninstall_negative_fixture(&root, &game, &Progress::default()).is_err());
        let kept = lib.join("saved-copy");
        fs::rename(&game.install_dir, &kept).unwrap();
        fs::write(&acf, &valid).unwrap();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // A matching orphan ACF alone is not a reviewed ARM installation.
            assert!(try_uninstall_negative_fixture(&root, &game, &Progress::default()).is_err());
            assert_eq!(fs::read(&acf).unwrap(), valid);
            assert_eq!(fs::read(kept.join("readme.txt")).unwrap(), b"hello aurora");
            // A fresh review may retire this new, empty copy, never the moved tree.
            fs::create_dir(&game.install_dir).unwrap();
        }
        uninstall_fixture_copy(&root, &game, None).unwrap();
        assert!(!acf.exists() && kept.join("readme.txt").is_file());
        assert_eq!(fs::read(&save).unwrap(), b"my save");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn uninstall_protects_compatdata_other_games_and_rolls_back_manifest_on_cancel_or_error() {
        let root = uninstall_replay_root();
        let lib = root.join("lib");
        let target = make_test_game(&lib, 500, "TargetGame", "Target Game", false);
        let other = make_test_game(&lib, 501, "OtherGame", "Other Game", false);
        let compat_save = lib.join("steamapps/compatdata/500/pfx/user.sav");
        fs::create_dir_all(compat_save.parent().unwrap()).unwrap();
        fs::write(&compat_save, b"precious-save").unwrap();

        // 1) Refuses while downloading.
        let mut downloading = target.clone();
        downloading.state = InstallState::Downloading;
        assert!(try_uninstall_negative_fixture(&root, &downloading, &Progress::default()).is_err());
        assert!(target.install_dir.join("readme.txt").is_file());

        // 2) Refuses when manifest installdir does not match game.install_dir.
        let mut wrong_dir = target.clone();
        wrong_dir.install_dir = other.install_dir.clone();
        assert!(try_uninstall_negative_fixture(&root, &wrong_dir, &Progress::default()).is_err());
        assert!(other.install_dir.join("readme.txt").is_file());
        assert!(lib.join("steamapps/appmanifest_500.acf").is_file());

        // 3) Refuses when another manifest also claims the same installdir.
        let shared_claim = lib.join("steamapps/appmanifest_502.acf");
        fs::write(
            &shared_claim,
            "\"AppState\" { \"appid\" \"502\" \"name\" \"CoOwner\" \"installdir\" \"TargetGame\" \"StateFlags\" \"4\" }",
        )
        .unwrap();
        assert!(try_uninstall_negative_fixture(&root, &target, &Progress::default()).is_err());
        assert!(target.install_dir.join("readme.txt").is_file());
        assert!(lib.join("steamapps/appmanifest_500.acf").is_file());
        fs::remove_file(&shared_claim).unwrap();

        // 4) Cancelled uninstall preserves all files and manifest with no leftover .bak.
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        assert!(try_uninstall_negative_fixture(&root, &target, &p).is_err());
        assert!(target.install_dir.join("readme.txt").is_file());
        assert!(lib.join("steamapps/appmanifest_500.acf").is_file());

        // 5) ManifestRollback restores both manifests atomically if dropped without commit.
        let acf_path = lib.join("steamapps/appmanifest_500.acf");
        let original_acf = fs::read(&acf_path).unwrap();
        {
            let mut guard = ManifestRollback::default();
            guard.stage(&acf_path, "test-rollback", 500).unwrap();
            assert!(!acf_path.exists());
            // Drop without commit -> rolls back atomically.
        }
        assert_eq!(fs::read(&acf_path).unwrap(), original_acf);

        // 6) Successful uninstall removes target game + manifest while preserving compatdata and other games.
        uninstall_fixture_copy(&root, &target, None).unwrap();
        assert!(!target.install_dir.exists());
        assert!(!acf_path.exists());
        assert_eq!(fs::read(&compat_save).unwrap(), b"precious-save");
        assert_eq!(fs::read(other.install_dir.join("readme.txt")).unwrap(), b"hello aurora");
        assert!(lib.join("steamapps/appmanifest_501.acf").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn l10_08_uninstall_removes_only_selected_library_copy_and_rescans_remaining() {
        use std::collections::BTreeMap;
        use std::hash::{BuildHasher, RandomState};
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};

        struct Scratch(PathBuf, (u64, u64));
        impl Drop for Scratch {
            fn drop(&mut self) {
                // Only clean the private directory we created, not a
                // replacement at the same path. Linux does not follow links.
                if fs::symlink_metadata(&self.0).is_ok_and(|m| {
                    m.is_dir() && (m.dev(), m.ino()) == self.1
                }) {
                    let _ = fs::remove_dir_all(&self.0);
                }
            }
        }

        // Record directory presence and exact file bytes within the fixture.
        // No followed links, scans outside the fixture or host library config.
        fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
            let mut contents = BTreeMap::new();
            let mut dirs = vec![root.to_path_buf()];
            while let Some(dir) = dirs.pop() {
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    let relative = path.strip_prefix(root).unwrap().to_path_buf();
                    let ty = fs::symlink_metadata(&path).unwrap().file_type();
                    let bytes = if ty.is_dir() {
                        dirs.push(path);
                        None
                    } else {
                        assert!(ty.is_file(), "unexpected fixture entry: {relative:?}");
                        Some(fs::read(path).unwrap())
                    };
                    assert!(contents.insert(relative, bytes).is_none());
                }
            }
            contents
        }

        let parent = std::env::temp_dir().canonicalize().unwrap();
        let root = parent.join(format!("aurora-l10-uninstall-{:016x}", RandomState::new().hash_one(0u8)));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap(); // Exclusive; never reuse existing content.
        let identity = fs::symlink_metadata(&root).unwrap();
        let scratch = Scratch(root, (identity.dev(), identity.ino()));
        let root = &scratch.0;
        let canonical = root.canonicalize().unwrap();
        assert_eq!(&canonical, root);
        assert_eq!(canonical.parent(), Some(parent.as_path()));
        assert!(identity.is_dir() && identity.mode() & 0o777 == 0o700);

        let a = root.join("a");
        let b = root.join("b");
        const APP: AppId = 1_900_000_101;
        const OTHER_APP: AppId = 1_900_000_102;
        let a_game = make_test_game(&a, APP, "Demo", "Synthetic Demo", true);
        let b_game = make_test_game(&b, APP, "Demo", "Synthetic Demo", false);
        let other = make_test_game(&a, OTHER_APP, "Other", "Synthetic Other", false);
        fs::write(a_game.install_dir.join("disk.txt"), b"selected A").unwrap();
        fs::write(a_game.install_dir.join("in-install.sav"), b"intentionally inside the deletion scope").unwrap();
        fs::write(b_game.install_dir.join("disk.txt"), b"surviving B").unwrap();
        fs::write(other.install_dir.join("disk.txt"), b"unrelated app").unwrap();
        let save = a.join(format!("steamapps/compatdata/{APP}/pfx/user.sav"));
        fs::create_dir_all(save.parent().unwrap()).unwrap();
        fs::write(&save, b"compatdata save must survive").unwrap();
        let shader = a.join(format!("steamapps/shadercache/{APP}/cache.bin"));
        fs::create_dir_all(shader.parent().unwrap()).unwrap();
        fs::write(&shader, b"shader cache is not uninstalled").unwrap();
        fs::write(root.join("outside-libraries.bin"), b"unregistered sentinel").unwrap();

        let rescan = || {
            let (mut first, a_complete) = crate::scan_rows(&a, false);
            let (second, b_complete) = crate::scan_rows(&b, false);
            assert!(a_complete && b_complete, "an incomplete scan is not an uninstall");
            first.extend(second);
            crate::merge_installations(first)
        };
        let (primary, copies) = rescan();
        assert_eq!(copies.len(), 3);
        assert_eq!(copies.iter().filter(|g| g.app_id == APP).count(), 2);
        let selected = primary.iter().find(|g| g.app_id == APP).unwrap();
        assert_eq!(selected.library, a);
        assert_eq!(selected.install_dir, a_game.install_dir);
        let common = a.join("steamapps/common");
        assert_eq!(selected.install_dir.parent(), Some(common.as_path()));
        assert_eq!(selected.install_dir.canonicalize().unwrap(), selected.install_dir);
        assert!(selected.install_dir.starts_with(root));

        let manifest = manifest_file(selected);
        let game_rel = selected.install_dir.strip_prefix(root).unwrap();
        let manifest_rel = manifest.strip_prefix(root).unwrap();
        let mut expected = contents(root);
        assert!(expected.contains_key(manifest_rel));
        assert!(expected.contains_key(&game_rel.join("in-install.sav")));
        expected.retain(|p, _| p.as_path() != manifest_rel && !p.starts_with(game_rel));

        uninstall_fixture_copy(root, selected, Some(&b_game)).unwrap();
        assert_eq!(contents(root), expected, "only the selected installation and its ACF may disappear");
        let (primary, copies) = rescan();
        assert_eq!(copies.len(), 2);
        assert_eq!(copies.iter().filter(|g| g.app_id == APP).count(), 1);
        let remaining = primary.iter().find(|g| g.app_id == APP).unwrap();
        assert_eq!(remaining.library, b);
        assert_eq!(remaining.install_dir, b_game.install_dir);
        assert!(primary.iter().any(|g| g.app_id == OTHER_APP && g.install_dir == other.install_dir));
    }

    #[test]
    fn verify_checks_manifest_identity_detects_missing_corrupt_and_honors_cancel() {
        assert!(!VerifyReport::default().healthy());

        let root = temp_root("verify-hardening");
        let steam = root.join("steam");
        let lib = root.join("sdcard");
        let game_dir = lib.join("steamapps/common/VerifyGame");
        fs::create_dir_all(steam.join("depotcache")).unwrap();
        fs::create_dir_all(game_dir.join("bin")).unwrap();

        let payload_a = b"alpha-content";
        let payload_b = b"bravo-binary-data";
        fs::write(game_dir.join("readme.txt"), payload_a).unwrap();
        fs::write(game_dir.join("bin/game.bin"), payload_b).unwrap();

        let depot_bytes = build_test_depot_manifest(701, 9999, &[
            ("readme.txt", payload_a),
            ("bin/game.bin", payload_b),
        ]);
        fs::write(steam.join("depotcache/701_9999.manifest"), depot_bytes).unwrap();
        let acf = concat!(
            "\"AppState\"\n{\n",
            "\t\"appid\"\t\t\"700\"\n",
            "\t\"name\"\t\t\"VerifyGame\"\n",
            "\t\"installdir\"\t\t\"VerifyGame\"\n",
            "\t\"StateFlags\"\t\t\"4\"\n",
            "\t\"InstalledDepots\"\n\t{\n\t\t\"701\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"9999\"\n\t\t\t\"size\"\t\t\"30\"\n\t\t}\n\t}\n",
            "}\n",
        );
        fs::write(lib.join("steamapps/appmanifest_700.acf"), acf).unwrap();

        let game = InstalledGame {
            app_id: 700,
            name: "VerifyGame".into(),
            install_dir: game_dir.clone(),
            library: lib.clone(),
            size_on_disk: 30,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };

        // 1) Clean installation passes verification.
        let ok_rep = verify(&steam, &game, &Progress::default());
        assert!(ok_rep.healthy());
        assert_eq!(ok_rep.files, 2);
        assert_eq!(ok_rep.ok, 2);
        assert_eq!(crate::odin_verify::classify(&ok_rep), crate::odin_verify::Outcome::Passed);

        // 2) Same-length corruption is caught.
        fs::write(game_dir.join("bin/game.bin"), b"BRAVO-binary-data").unwrap();
        let bad_rep = verify(&steam, &game, &Progress::default());
        assert!(!bad_rep.healthy());
        assert_eq!(bad_rep.ok, 1);
        assert_eq!(bad_rep.corrupt, vec!["bin/game.bin"]);
        assert_eq!(crate::odin_verify::classify(&bad_rep), crate::odin_verify::Outcome::NeedsReview(1));

        // 3) Missing file is reported in missing.
        fs::write(game_dir.join("bin/game.bin"), payload_b).unwrap();
        fs::remove_file(game_dir.join("readme.txt")).unwrap();
        let miss_rep = verify(&steam, &game, &Progress::default());
        assert!(!miss_rep.healthy());
        assert_eq!(miss_rep.missing, vec!["readme.txt"]);

        // 4) Cancelled verification is never healthy.
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        let cancel_rep = verify(&steam, &game, &p);
        assert!(cancel_rep.cancelled);
        assert!(!cancel_rep.healthy());
        assert_eq!(crate::odin_verify::classify(&cancel_rep), crate::odin_verify::Outcome::Cancelled);

        // 5) Mismatched installdir or soundtrack path is refused (never healthy).
        let mut wrong = game.clone();
        wrong.install_dir = lib.join("steamapps/music/VerifyGame");
        let ost_rep = verify(&steam, &wrong, &Progress::default());
        assert!(!ost_rep.healthy());
        assert_eq!(ost_rep.files, 0);

        let _ = fs::remove_dir_all(&root);
    }
}

/// A workshop item installed for a game (from `appworkshop_<app>.acf`).
#[derive(Debug, Clone)]
pub struct WorkshopItem {
    pub id: u64,
    pub size: u64,
    /// Unix seconds.
    pub updated: u64,
    pub folder: PathBuf,
}

/// A value parsed from a file, re-read only when the file changes (its size
/// or modification time): pages call these every frame, and a workshop
/// manifest can list thousands of mods.
fn cached_read<T: Clone + Send + 'static>(cache: &'static std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, u64, T)>>>, path: &Path, parse: impl FnOnce(Option<String>) -> T) -> T {
    let stamp = fs::metadata(path).ok().map(|m| (m.modified().ok(), m.len()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(Default::default);
    if let (Some((modified, len)), Some((m, l, v))) = (stamp, map.get(path)) {
        if *m == modified && *l == len {
            return v.clone();
        }
    }
    let value = parse(fs::read_to_string(path).ok());
    match stamp {
        Some((modified, len)) => {
            map.insert(path.to_path_buf(), (modified, len, value.clone()));
        }
        None => {
            map.remove(path);
        }
    }
    value
}

pub fn workshop_items(game: &InstalledGame) -> Vec<WorkshopItem> {
    static CACHE: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, u64, Vec<WorkshopItem>)>>> = std::sync::Mutex::new(None);
    let ws = game.library.join("steamapps").join("workshop");
    let acf = ws.join(format!("appworkshop_{}.acf", game.app_id));
    cached_read(&CACHE, &acf, |text| parse_workshop_items(game, &ws, text))
}

fn parse_workshop_items(game: &InstalledGame, ws: &Path, text: Option<String>) -> Vec<WorkshopItem> {
    let Some(text) = text else { return Vec::new() };
    let Ok(doc) = vdf::parse(&text) else { return Vec::new() };
    let content = ws.join("content").join(game.app_id.to_string());
    let mut items: Vec<WorkshopItem> = doc
        .path(&["AppWorkshop", "WorkshopItemsInstalled"])
        .map(|o| {
            o.iter()
                .filter_map(|(id, v)| {
                    let o = v.as_obj()?;
                    let id: u64 = id.parse().ok()?;
                    Some(WorkshopItem { id, size: o.u64("size").unwrap_or(0), updated: o.u64("timeupdated").unwrap_or(0), folder: content.join(id.to_string()) })
                })
                .collect()
        })
        .unwrap_or_default();
    items.sort_by_key(|i| std::cmp::Reverse(i.updated));
    items
}

/// Delete a workshop item's downloaded files (Steam re-downloads it unless
/// you also unsubscribe). Refuses symlinks/reparse points at every Workshop
/// directory boundary (`workshop`, `content`, `<app>`, `<item>`) and verifies
/// canonical containment so a crafted symlink can never escape.
pub fn delete_workshop_files(item: &WorkshopItem) -> Result<(), String> {
    // Only ever delete <library>/steamapps/workshop/content/<app>/<item>.
    if item.id == 0 || !crate::has_only_normal_components(&item.folder) {
        return Err("unexpected workshop folder".into());
    }
    let named_right = item.folder.file_name().is_some_and(|n| n.to_string_lossy() == item.id.to_string());
    let Some(app_dir) = item.folder.parent() else {
        return Err("unexpected workshop folder".into());
    };
    let app_ok = app_dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| s.parse::<AppId>().ok())
        .is_some_and(|app| app != 0);
    let Some(content_dir) = app_dir.parent().filter(|p| p.file_name().is_some_and(|n| n == "content")) else {
        return Err("unexpected workshop folder".into());
    };
    let Some(ws_dir) = content_dir.parent().filter(|w| w.file_name().is_some_and(|n| n == "workshop")) else {
        return Err("unexpected workshop folder".into());
    };
    if !named_right || !app_ok {
        return Err("unexpected workshop folder".into());
    }
    // Reject symlinks/reparse points on the workshop root chain before touching disk.
    for ancestor in [ws_dir, content_dir, app_dir] {
        match fs::symlink_metadata(ancestor) {
            Ok(m) if crate::is_symlink_or_reparse(&m) => {
                return Err("workshop folder escapes content directory".into());
            }
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err("unexpected workshop folder".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
    }
    match fs::symlink_metadata(&item.folder) {
        Ok(m) if crate::is_symlink_or_reparse(&m) => {
            return Err("workshop folder escapes content directory".into());
        }
        Ok(m) if m.is_dir() => {
            let canon_ws = ws_dir.canonicalize().map_err(|e| e.to_string())?;
            let canon_parent = app_dir.canonicalize().map_err(|e| e.to_string())?;
            let canon_item = item.folder.canonicalize().map_err(|e| e.to_string())?;
            if !canon_parent.starts_with(&canon_ws)
                || canon_item == canon_parent
                || canon_item.parent() != Some(canon_parent.as_path())
            {
                return Err("workshop folder escapes content directory".into());
            }
            fs::remove_dir_all(&item.folder).map_err(|e| e.to_string())?;
        }
        Ok(_) => return Err("unexpected workshop folder".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    Ok(())
}

/// Build id and branch Steam has installed (from the app manifest).
pub fn installed_build(game: &InstalledGame) -> (u64, String) {
    installed_build_manifest(&manifest_file(game))
}

// Ready's worker must never reuse the path+mtime+length cache if the same
// location was replaced by another mounted library or manifest. This is an
// independent read-only receipt; existing installed_build callers are intact.
const READY_MANIFEST_MAX:u64=4*1024*1024;

fn ready_manifest_folder(game:&InstalledGame)->Option<&str>{
    let folder=game.install_dir.file_name()?.to_str()?;
    (game.app_id!=0 && game.state==InstallState::Installed && game.library.is_absolute()
        && crate::is_valid_folder_name(folder)
        && game.install_dir==game.library.join("steamapps/common").join(folder)).then_some(folder)
}

fn parse_ready_build(game:&InstalledGame,bytes:&[u8])->Option<(u64,String)>{
    fn unique<'a>(obj:&'a vdf::Obj,key:&str)->Option<Option<&'a vdf::Value>>{
        let mut entries=obj.iter().filter(|(name,_)|name.eq_ignore_ascii_case(key));
        let value=entries.next().map(|(_,value)|value);
        entries.next().is_none().then_some(value)
    }
    fn number(obj:&vdf::Obj,key:&str)->Option<Option<u64>>{
        match unique(obj,key)?{
            Some(value)=>Some(Some(value.as_str()?.trim().parse().ok()?)),
            None=>Some(None),
        }
    }
    let folder=ready_manifest_folder(game)?;
    if bytes.len() as u64>READY_MANIFEST_MAX{return None;}
    let text=std::str::from_utf8(bytes).ok()?;
    let doc=vdf::parse(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()?;
    let app=unique(&doc,"AppState")??.as_obj()?;
    if number(app,"appid")??!=u64::from(game.app_id)
        || unique(app,"installdir")??.as_str()?!=folder
        || InstallState::from_flags(number(app,"StateFlags")??)!=InstallState::Installed
        || number(app,"LastUpdated")?.filter(|v|*v>0)!=game.last_updated
        || number(app,"BytesDownloaded")?.filter(|v|*v>0)!=game.last_update_bytes
    {return None;}
    // Match the normal scanner's exact size projection including its depot
    // fallback, without reading any directory or borrowing a different row.
    let _=number(app,"SizeOnDisk")?;
    let _=unique(app,"InstalledDepots")?;
    if crate::manifest_size_on_disk(app)!=game.size_on_disk{return None;}
    let build=number(app,"buildid")??;
    if build==0{return None;}
    let branch=match unique(app,"UserConfig")?{
        Some(value)=>match unique(value.as_obj()?,"BetaKey")?{
            Some(raw)=>raw.as_str()?,
            None=>"",
        },
        None=>"",
    };
    // Same branch rule as installed_build: no preference means public.
    // Do not truncate a real build id or repair a malformed branch.
    if branch.len()>512||branch.chars().any(char::is_control)||branch.trim()!=branch{return None;}
    Some((build,if branch.is_empty(){"public".into()}else{branch.to_owned()}))
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn read_ready_manifest_bytes(game:&InstalledGame)->Option<Vec<u8>>{
    use rustix::fs::{Mode,OFlags,open,openat};
    use std::os::{fd::AsRawFd,unix::fs::MetadataExt};
    let canonical=game.library.canonicalize().ok()?;
    let flags=OFlags::PATH|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC;
    let root=fs::File::from(open(&canonical,flags,Mode::empty()).ok()?);
    let apps=fs::File::from(openat(&root,"steamapps",flags,Mode::empty()).ok()?);
    let name=format!("appmanifest_{}.acf",game.app_id);
    let pin_flags=OFlags::PATH|OFlags::NOFOLLOW|OFlags::CLOEXEC;
    let pinned=fs::File::from(openat(&apps,name.as_str(),pin_flags,Mode::empty()).ok()?);
    let meta=pinned.metadata().ok()?;
    if !meta.is_file()||meta.nlink()!=1||meta.len()>READY_MANIFEST_MAX{return None;}
    let stamp=|m:&fs::Metadata|(m.dev(),m.ino(),m.mode(),m.nlink(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec());
    let identity=|f:&fs::File|f.metadata().ok().map(|m|(m.dev(),m.ino()));
    // Reopen only the pinned ordinary file, never a path following symlink.
    let file=fs::File::open(format!("/proc/self/fd/{}",pinned.as_raw_fd())).ok()?;
    if stamp(&file.metadata().ok()?)!=stamp(&meta){return None;}
    let mut bytes=Vec::new();
    (&file).take(READY_MANIFEST_MAX+1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64!=meta.len()||stamp(&file.metadata().ok()?)!=stamp(&meta)
        || game.library.canonicalize().ok()?!=canonical {return None;}
    let current_root=fs::File::from(open(&canonical,flags,Mode::empty()).ok()?);
    let current_apps=fs::File::from(openat(&current_root,"steamapps",flags,Mode::empty()).ok()?);
    if identity(&root)?!=identity(&current_root)?||identity(&apps)?!=identity(&current_apps)?{return None;}
    let current_entry=fs::File::from(openat(&current_apps,name.as_str(),pin_flags,Mode::empty()).ok()?);
    if stamp(&current_entry.metadata().ok()?)!=stamp(&meta){return None;}
    Some(bytes)
}

#[cfg(not(all(target_os="linux",target_arch="aarch64")))]
fn read_ready_manifest_bytes(game:&InstalledGame)->Option<Vec<u8>>{
    let canonical=game.library.canonicalize().ok()?;
    let relative=PathBuf::from("steamapps").join(format!("appmanifest_{}.acf",game.app_id));
    let path=resolve_inside_no_symlinks(&game.library,&canonical,&relative).ok()?;
    let meta=fs::symlink_metadata(&path).ok()?;
    if !meta.is_file()||crate::is_symlink_or_reparse(&meta)||meta.len()>READY_MANIFEST_MAX{return None;}
    let mut opts=fs::OpenOptions::new();opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Read alone; deny concurrent writes/deletes while this file is pinned,
        // and do not follow the final reparse point.
        opts.share_mode(0x1).custom_flags(0x0020_0000);
    }
    let file=opts.open(&path).ok()?;
    let same=|a:&fs::Metadata,b:&fs::Metadata|{
        let same=a.is_file()&&b.is_file()&&!crate::is_symlink_or_reparse(a)&&!crate::is_symlink_or_reparse(b)
            && a.len()==b.len()&&a.modified().ok().is_some_and(|at|b.modified().ok()==Some(at));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            same&&a.dev()==b.dev()&&a.ino()==b.ino()&&a.ctime()==b.ctime()&&a.ctime_nsec()==b.ctime_nsec()
        }
        #[cfg(not(unix))]
        {same}
    };
    if !same(&file.metadata().ok()?,&meta){return None;}
    let mut bytes=Vec::new();
    (&file).take(READY_MANIFEST_MAX+1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64!=meta.len()||!same(&file.metadata().ok()?,&meta)
        ||game.library.canonicalize().ok()?!=canonical
        ||resolve_inside_no_symlinks(&game.library,&canonical,&relative).ok()?!=path
        ||!same(&fs::symlink_metadata(path).ok()?,&meta){return None;}
    Some(bytes)
}

/// Uncached, bounded, exact manifest observation for the Ready-only background
/// reader. The caller holds/rechecks current account and selected LibraryId;
/// returning a build never grants Play, installation or any write permission.
pub fn installed_build_uncached_for_ready(game:&InstalledGame)->Option<(u64,String)>{
    ready_manifest_folder(game)?;
    parse_ready_build(game,&read_ready_manifest_bytes(game)?)
}

#[cfg(test)]
#[test]
fn w52_ready_manifest_exact_copy_uncached_same_shape_and_unknowns(){
    let root=PathBuf::from(if cfg!(windows){r"C:\fixture"}else{"/fixture"});
    let game=InstalledGame{app_id:42,name:"fixture".into(),install_dir:root.join("steamapps/common/fixture"),library:root,
        size_on_disk:100,last_updated:Some(7),last_update_bytes:Some(5),last_played:None,playtime_minutes:None,
        state:InstallState::Installed};
    let a=r#""AppState"{"appid" "42" "installdir" "fixture" "StateFlags" "4" "SizeOnDisk" "100" "LastUpdated" "7" "BytesDownloaded" "5" "buildid" "4294967297" "UserConfig" {"BetaKey" "alpha"}}"#;
    let b=a.replace("4294967297","4294967298");
    assert_eq!(a.len(),b.len());
    // Same manifest path and scanner stamps/size: parse the actual new bytes,
    // never replay a path+mtime+length cached observation.
    assert_eq!(parse_ready_build(&game,a.as_bytes()),Some((4294967297,"alpha".into())));
    assert_eq!(parse_ready_build(&game,b.as_bytes()),Some((4294967298,"alpha".into())));
    let public=a.replace(r#""BetaKey" "alpha""#,"");
    assert_eq!(parse_ready_build(&game,public.as_bytes()),Some((4294967297,"public".into())));
    for invalid in [
        a.replace(r#""appid" "42""#,r#""appid" "43""#),
        a.replace(r#""installdir" "fixture""#,r#""installdir" "other""#),
        a.replace(r#""StateFlags" "4""#,r#""StateFlags" "2""#),
        a.replace(r#""LastUpdated" "7""#,r#""LastUpdated" "8""#),
        a.replace(r#""buildid" "4294967297""#,r#""buildid" "0""#),
        a.replace(r#""buildid" "4294967297""#,r#""buildid" "1" "BuildID" "2""#),
    ]{assert!(parse_ready_build(&game,invalid.as_bytes()).is_none());}
    assert!(parse_ready_build(&game,&vec![b' ';READY_MANIFEST_MAX as usize+1]).is_none());
    let mut wrong=game.clone();wrong.install_dir=wrong.library.join("steamapps/music/fixture");
    assert!(parse_ready_build(&wrong,a.as_bytes()).is_none());
}

/// Branch Steam has installed for an app given its `install_dir`
/// (`<library>/steamapps/common/<folder>`), defaulting to `"public"`.
pub fn installed_branch_for(app_id: AppId, install_dir: &Path) -> String {
    let Some(steamapps) = install_dir.parent().and_then(Path::parent) else {
        return "public".into();
    };
    installed_build_manifest(&steamapps.join(format!("appmanifest_{app_id}.acf"))).1
}

fn installed_build_manifest(path: &Path) -> (u64, String) {
    static CACHE: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, u64, (u64, String))>>> = std::sync::Mutex::new(None);
    cached_read(&CACHE, path, parse_installed_build)
}

fn parse_installed_build(text: Option<String>) -> (u64, String) {
    let Some(text) = text else { return (0, "public".into()) };
    let Ok(doc) = vdf::parse(&text) else { return (0, "public".into()) };
    let app = doc.obj("AppState");
    let build = app.and_then(|a| a.u64("buildid")).unwrap_or(0);
    let branch = app.and_then(|a| a.path(&["UserConfig"])).and_then(|u| u.str("BetaKey")).filter(|b| !b.is_empty()).unwrap_or("public").to_string();
    (build, branch)
}

#[cfg(test)]
mod cached_read_tests {
    use super::*;

    #[test]
    fn rereads_only_when_the_file_changes() {
        static CACHE: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, u64, String)>>> = std::sync::Mutex::new(None);
        let dir = std::env::temp_dir().join(format!("sir-cached-read-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.acf");
        fs::write(&path, "one").unwrap();
        let read = |calls: &mut u32| cached_read(&CACHE, &path, |t| {
            *calls += 1;
            t.unwrap_or_default()
        });
        let mut calls = 0;
        assert_eq!(read(&mut calls), "one");
        assert_eq!(read(&mut calls), "one");
        assert_eq!(calls, 1, "unchanged file: parsed once");
        fs::write(&path, "two!").unwrap();
        assert_eq!(read(&mut calls), "two!");
        assert_eq!(calls, 2);
        fs::remove_file(&path).unwrap();
        assert_eq!(read(&mut calls), "");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Scoped per-game cleanup targets (never touches saves, shared runtimes, or other games).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupScope {
    /// `<library>/steamapps/shadercache/<app_id>`
    ShaderCache,
    /// `<library>/steamapps/compatdata/<app_id>` (strictly preserving `pfx/drive_c/users`)
    CompatPrefix,
}

impl CleanupScope {
    fn bucket_name(self) -> &'static str {
        match self {
            Self::ShaderCache => "shadercache",
            Self::CompatPrefix => "compatdata",
        }
    }
}

/// One exact path scheduled for scoped cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupTarget {
    pub path: PathBuf,
    pub bytes: u64,
    pub file_count: usize,
    pub is_dir: bool,
    review: Option<std::sync::Arc<CleanupReview>>,
}

/// Preview of a scoped per-game cleanup. Must be explicitly confirmed before any file is touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlan {
    pub app_id: AppId,
    pub scope: CleanupScope,
    pub root: PathBuf,
    pub targets: Vec<CleanupTarget>,
    pub total_bytes: u64,
    pub total_files: usize,
    pub preserved_paths: Vec<PathBuf>,
}

/// Result of executing (or cancelling) a [`CleanupPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub cancelled: bool,
    pub removed_paths: Vec<PathBuf>,
    pub freed_bytes: u64,
    pub removed_files: usize,
}

// Each public row holds the same immutable review; the public summary fields are
// never sufficient authority to remove a freshly enumerated tree.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CleanupId(u64, [u8; 16]);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CleanupKind {
    File,
    Directory,
    Link,
}

#[derive(Clone, PartialEq, Eq)]
struct CleanupStamp {
    id: CleanupId,
    kind: CleanupKind,
    // No contribution from a directory entry or from a link's referent.
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    created: u64,
    link: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq)]
struct CleanupEntry {
    path: PathBuf,
    stamp: CleanupStamp,
    children: Vec<CleanupEntry>,
}

#[derive(PartialEq, Eq)]
struct CleanupReview {
    app_id: AppId,
    scope: CleanupScope,
    root: PathBuf,
    canonical: PathBuf,
    roots: [CleanupId; 3],
    retained: std::collections::BTreeMap<PathBuf, CleanupId>,
    preserved: std::collections::BTreeMap<PathBuf, (CleanupId, CleanupKind, Option<PathBuf>)>,
    targets: Vec<CleanupEntry>,
}

impl std::fmt::Debug for CleanupReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Do not expose the private inventory (names or link destinations) to a Debug log.
        f.debug_struct("CleanupReview").finish_non_exhaustive()
    }
}

fn cleanup_changed() -> String {
    "The cleanup contents changed. Open a new preview before confirming.".into()
}

fn cleanup_io(e: impl std::fmt::Display) -> String {
    format!("Could not safely inspect or clean the selected contents: {e}")
}

struct CleanupObject {
    meta: fs::Metadata,
    #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
    handle: fs::File,
}

impl CleanupObject {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn from_handle(handle: fs::File) -> Result<Self, String> {
        let meta = handle.metadata().map_err(cleanup_io)?;
        Ok(Self { meta, handle })
    }

    #[cfg(windows)]
    fn open(path: &Path) -> Result<Self, String> {
        Self::open_windows(path, false, false)
    }

    #[cfg(windows)]
    fn open_windows(path: &Path, for_delete: bool, verification: bool) -> Result<Self, String> {
        use std::os::windows::fs::OpenOptionsExt;
        // Preview stays metadata-only. Only the explicitly approved target
        // acquires DELETE; the very same handle verifies and marks it. Keep
        // every mutation handle and ancestor without share-delete. A separate
        // metadata read of a pinned DELETE handle must share its existing
        // access, but cannot loosen the pinned handle's own sharing denial.
        let handle = fs::OpenOptions::new()
            .access_mode(0x80 | if for_delete { 0x0001_0000 } else { 0 })
            .share_mode(if verification { 0x7 } else if for_delete { 0x1 } else { 0x3 })
            .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(path)
            .map_err(cleanup_io)?;
        let meta = handle.metadata().map_err(cleanup_io)?;
        Ok(Self { meta, handle })
    }

    #[cfg(windows)]
    fn delete_verified_handle(&self) -> Result<(), String> {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct FileDispositionInfo { delete_file: u8 }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetFileInformationByHandle(
                file: *mut c_void, class: i32, info: *const c_void, size: u32,
            ) -> i32;
        }
        let info = FileDispositionInfo { delete_file: 1 };
        // SAFETY: live DELETE-capable file/reparse/directory handle, exact
        // one-byte FILE_DISPOSITION_INFO ABI. The OS rejects a nonempty
        // directory, active sharing conflict, or unsupported disposition.
        // Never retry with a path-based removal when it rejects.
        let ok = unsafe { SetFileInformationByHandle(self.handle.as_raw_handle(), 4,
            std::ptr::from_ref(&info).cast(), std::mem::size_of::<FileDispositionInfo>() as u32) };
        if ok == 0 { return Err(cleanup_io(std::io::Error::last_os_error())); }
        Ok(())
    }

    #[cfg(not(any(windows, all(target_os = "linux", target_arch = "aarch64"))))]
    fn open(path: &Path) -> Result<Self, String> {
        Ok(Self { meta: fs::symlink_metadata(path).map_err(cleanup_io)? })
    }

    fn identity(&self) -> Result<CleanupId, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mut file = [0; 16];
            file[..8].copy_from_slice(&self.meta.ino().to_le_bytes());
            Ok(CleanupId(self.meta.dev(), file))
        }
        #[cfg(windows)]
        {
            use std::ffi::c_void;
            use std::os::windows::io::AsRawHandle;

            #[repr(C)]
            struct FileIdInfo {
                volume: u64,
                file: [u8; 16],
            }
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetFileInformationByHandleEx(
                    file: *mut c_void,
                    class: i32,
                    info: *mut c_void,
                    size: u32,
                ) -> i32;
            }
            let mut info = FileIdInfo { volume: 0, file: [0; 16] };
            // SAFETY: a live file handle and a writable, ABI-sized FILE_ID_INFO.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    self.handle.as_raw_handle(),
                    18, // FileIdInfo
                    std::ptr::from_mut(&mut info).cast(),
                    std::mem::size_of::<FileIdInfo>() as u32,
                )
            };
            if ok == 0 {
                return Err(cleanup_io(std::io::Error::last_os_error()));
            }
            if info.file == [0; 16] {
                return Err("Could not verify a stable cleanup object identity.".into());
            }
            Ok(CleanupId(info.volume, info.file))
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err("Cleanup object identity is unavailable on this platform.".into())
        }
    }

    fn kind(&self) -> Result<CleanupKind, String> {
        if crate::is_symlink_or_reparse(&self.meta) {
            Ok(CleanupKind::Link)
        } else if self.meta.is_dir() {
            Ok(CleanupKind::Directory)
        } else if self.meta.is_file() {
            Ok(CleanupKind::File)
        } else {
            Err("Cleanup entry is not a regular file, directory or link.".into())
        }
    }

    fn stamp(&self, path: &Path) -> Result<CleanupStamp, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;

        let kind = self.kind()?;
        let link = if kind == CleanupKind::Link {
            // Read the link value itself; never read the referent's metadata or children.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                use std::os::unix::ffi::OsStringExt;
                // Linux empty-path readlinkat reads this exact O_PATH link,
                // not a replacement of its reviewed name or its referent.
                let value = rustix::fs::readlinkat(&self.handle, "", Vec::<u8>::new()).map_err(cleanup_io)?;
                Some(PathBuf::from(std::ffi::OsString::from_vec(value.into_bytes())))
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { Some(fs::read_link(path).map_err(cleanup_io)?) }
        } else {
            None
        };
        Ok(CleanupStamp {
            id: self.identity()?,
            kind,
            bytes: if kind == CleanupKind::File { self.meta.len() } else { 0 },
            modified: self.meta.modified().map_err(cleanup_io)?,
            #[cfg(unix)]
            changed: (self.meta.ctime(), self.meta.ctime_nsec()),
            #[cfg(windows)]
            created: self.meta.creation_time(),
            link,
        })
    }
}

struct CleanupDirectory {
    logical: PathBuf,
    path: PathBuf,
    object: CleanupObject,
}

impl CleanupDirectory {
    fn new(logical: PathBuf, path: PathBuf, object: CleanupObject) -> Result<Self, String> {
        if object.kind()? != CleanupKind::Directory {
            return Err(cleanup_changed());
        }
        Ok(Self { logical, path, object })
    }

    fn open_named(path: &Path) -> Result<CleanupObject, String> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
            CleanupObject::from_handle(openat2(
                CWD, path,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::NO_SYMLINKS,
            ).map_err(cleanup_io)?.into())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            CleanupObject::open(path)
        }
    }

    fn anchor(logical: &Path, canonical: PathBuf) -> Result<Self, String> {
        let object = Self::open_named(&canonical)?;
        Self::new(logical.to_path_buf(), canonical, object)
    }

    fn verify_named(&self) -> Result<(), String> {
        // A pinned directory must still be reachable at its reviewed path.
        // Linux's descriptor-relative operations alone would otherwise operate
        // on its old inode even after an ancestor was renamed out of scope.
        #[cfg(windows)]
        let live = CleanupObject::open_windows(&self.path, false, true)?;
        #[cfg(not(windows))]
        let live = Self::open_named(&self.path)?;
        if live.kind()? != CleanupKind::Directory || live.identity()? != self.object.identity()? {
            return Err(cleanup_changed());
        }
        Ok(())
    }

    fn io_path(&self) -> PathBuf {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.object.handle.as_raw_fd()))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            self.path.clone()
        }
    }

    fn child(&self, name: &std::ffi::OsStr) -> Result<(PathBuf, CleanupObject), String> {
        self.child_mode(name, false)
    }

    #[cfg(windows)]
    fn child_for_delete(&self, name: &std::ffi::OsStr) -> Result<(PathBuf, CleanupObject), String> {
        self.child_mode(name, true)
    }

    fn child_mode(&self, name: &std::ffi::OsStr, _for_delete: bool) -> Result<(PathBuf, CleanupObject), String> {
        let mut parts = Path::new(name).components();
        if !matches!((parts.next(), parts.next()), (Some(Component::Normal(n)), None) if n == name) {
            return Err(cleanup_changed());
        }
        self.verify_named()?;
        let path = self.io_path().join(name);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let object = {
            use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
            CleanupObject::from_handle(openat2(
                &self.object.handle, name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
            ).map_err(cleanup_io)?.into())?
        };
        #[cfg(windows)]
        let object = CleanupObject::open_windows(&path, _for_delete, false)?;
        #[cfg(not(any(windows, all(target_os = "linux", target_arch = "aarch64"))))]
        let object = CleanupObject::open(&path)?;
        if object.identity()?.0 != self.object.identity()?.0 {
            return Err(cleanup_changed());
        }
        Ok((path, object))
    }

    fn dir(&self, name: &std::ffi::OsStr) -> Result<Self, String> {
        let (_, object) = self.child(name)?;
        Self::new(self.logical.join(name), self.path.join(name), object)
    }

    fn names(&self) -> Result<Vec<std::ffi::OsString>, String> {
        self.verify_named()?;
        let mut names = fs::read_dir(self.io_path())
            .map_err(cleanup_io)?
            .map(|e| e.map(|e| e.file_name()).map_err(cleanup_io))
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        Ok(names)
    }
}

fn capture_cleanup_entry(
    parent: &CleanupDirectory,
    name: &std::ffi::OsStr,
    nested: bool,
    depth: usize,
) -> Result<CleanupEntry, String> {
    if depth > 128 {
        return Err("Cleanup tree is too deeply nested to review safely.".into());
    }
    let (path, object) = parent.child(name)?;
    let stamp = object.stamp(&path)?;
    if stamp.kind == CleanupKind::Link && !nested {
        return Err("Refusing a link as a cleanup target.".into());
    }
    let logical = parent.logical.join(name);
    let mut children = Vec::new();
    if stamp.kind == CleanupKind::Directory {
        let dir = CleanupDirectory::new(logical.clone(), parent.path.join(name), object)?;
        for name in dir.names()? {
            children.push(capture_cleanup_entry(&dir, &name, true, depth + 1)?);
        }
    }
    let (path, live) = parent.child(name)?;
    if live.stamp(&path)? != stamp {
        return Err(cleanup_changed());
    }
    Ok(CleanupEntry { path: logical, stamp, children })
}

impl CleanupEntry {
    fn totals(&self) -> (u64, usize) {
        self.children.iter().fold(
            (self.stamp.bytes, (self.stamp.kind != CleanupKind::Directory) as usize),
            |(bytes, files), child| {
                let (b, f) = child.totals();
                (bytes.saturating_add(b), files.saturating_add(f))
            },
        )
    }
}

fn validate_cleanup_root(root: &Path, scope: CleanupScope, app_id: AppId) -> Result<PathBuf, String> {
    if app_id == 0 {
        return Err("refusing cleanup: invalid app id 0".into());
    }
    ensure_safe_input_path(root, "cleanup root")?;
    let expected_app = app_id.to_string();
    let expected_bucket = scope.bucket_name();
    let app_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(bucket_dir) = root.parent() else {
        return Err(format!("refusing cleanup: unexpected root {}", root.display()));
    };
    let bucket_name = bucket_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(steamapps_dir) = bucket_dir.parent() else {
        return Err(format!("refusing cleanup: unexpected bucket {}", bucket_dir.display()));
    };
    let steamapps_name = steamapps_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if app_name != expected_app || bucket_name != expected_bucket || steamapps_name != "steamapps" {
        return Err(format!(
            "refusing cleanup: {} is not under steamapps/{expected_bucket}/{expected_app}",
            root.display()
        ));
    }
    let canon_steamapps = ensure_real_dir(steamapps_dir, "steamapps")?;
    let canon_bucket = ensure_real_dir(bucket_dir, expected_bucket)?;
    if canon_bucket.parent() != Some(canon_steamapps.as_path()) {
        return Err(format!("refusing cleanup: {expected_bucket} escapes steamapps"));
    }
    let canon_root = ensure_real_dir(root, "cleanup target")?;
    if canon_root.parent() != Some(canon_bucket.as_path()) {
        return Err(format!("refusing cleanup: {} escapes {expected_bucket}", root.display()));
    }
    Ok(canon_root)
}

fn open_cleanup_roots(
    root: &Path,
    scope: CleanupScope,
    app_id: AppId,
) -> Result<(PathBuf, [CleanupDirectory; 3]), String> {
    open_cleanup_roots_mode(root, scope, app_id, false)
}

fn open_cleanup_roots_mode(
    root: &Path, scope: CleanupScope, app_id: AppId, _delete_app: bool,
) -> Result<(PathBuf, [CleanupDirectory; 3]), String> {
    let canonical = validate_cleanup_root(root, scope, app_id)?;
    let bucket = root.parent().ok_or_else(cleanup_changed)?;
    let steamapps = bucket.parent().ok_or_else(cleanup_changed)?;
    let canonical_apps = canonical.parent().and_then(Path::parent).ok_or_else(cleanup_changed)?;
    let apps = CleanupDirectory::anchor(steamapps, canonical_apps.to_path_buf())?;
    let bucket = apps.dir(bucket.file_name().ok_or_else(cleanup_changed)?)?;
    let name = root.file_name().ok_or_else(cleanup_changed)?;
    #[cfg(windows)]
    let app = if _delete_app {
        let (_, object) = bucket.child_for_delete(name)?;
        CleanupDirectory::new(root.to_path_buf(), bucket.path.join(name), object)?
    } else { bucket.dir(name)? };
    #[cfg(not(windows))]
    let app = bucket.dir(name)?;
    Ok((canonical, [apps, bucket, app]))
}

fn cleanup_root_ids(roots: &[CleanupDirectory; 3]) -> Result<[CleanupId; 3], String> {
    Ok([
        roots[0].object.identity()?,
        roots[1].object.identity()?,
        roots[2].object.identity()?,
    ])
}

fn collect_cleanup_tier(
    dir: &CleanupDirectory,
    depth: usize,
    review: &mut CleanupReview,
) -> Result<(), String> {
    let reserved = match depth {
        0 => "pfx",
        1 => "drive_c",
        _ => "users",
    };
    for name in dir.names()? {
        if review.scope == CleanupScope::CompatPrefix
            && name.to_str().is_some_and(|s| s.eq_ignore_ascii_case(reserved))
        {
            if depth == 2 {
                let (path, object) = dir.child(&name)?;
                let stamp = object.stamp(&path)?;
                // Preserve this entry without enumerating or opening anything below it.
                review.preserved.insert(dir.logical.join(&name), (stamp.id, stamp.kind, stamp.link));
            } else {
                if name != reserved {
                    // A case-folded alias must not be removed as an ordinary tree.
                    return Err("Refusing cleanup: unexpected spelling of a protected prefix directory.".into());
                }
                let child = dir.dir(&name)?;
                review.retained.insert(child.logical.clone(), child.object.identity()?);
                collect_cleanup_tier(&child, depth + 1, review)?;
            }
        } else {
            review.targets.push(capture_cleanup_entry(dir, &name, false, 0)?);
        }
    }
    Ok(())
}

fn capture_cleanup_review(root: &Path, scope: CleanupScope, app_id: AppId) -> Result<CleanupReview, String> {
    let (canonical, roots) = open_cleanup_roots(root, scope, app_id)?;
    let mut review = CleanupReview {
        app_id,
        scope,
        root: root.to_path_buf(),
        canonical,
        roots: cleanup_root_ids(&roots)?,
        retained: Default::default(),
        preserved: Default::default(),
        targets: Vec::new(),
    };
    collect_cleanup_tier(&roots[2], 0, &mut review)?;
    review.targets.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(review)
}

impl CleanupReview {
    fn matches_summary(&self, plan: &CleanupPlan, proof: &std::sync::Arc<Self>) -> bool {
        if self.app_id != plan.app_id || self.scope != plan.scope || self.root != plan.root
            || self.preserved.keys().ne(plan.preserved_paths.iter())
            || self.targets.len() != plan.targets.len()
        {
            return false;
        }
        let mut totals = (0u64, 0usize);
        for (entry, shown) in self.targets.iter().zip(&plan.targets) {
            let (bytes, files) = entry.totals();
            if !shown.review.as_ref().is_some_and(|r| std::sync::Arc::ptr_eq(r, proof))
                || shown.path != entry.path
                || shown.is_dir != (entry.stamp.kind == CleanupKind::Directory)
                || shown.bytes != bytes || shown.file_count != files
            {
                return false;
            }
            totals.0 = totals.0.saturating_add(bytes);
            totals.1 = totals.1.saturating_add(files);
        }
        totals == (plan.total_bytes, plan.total_files)
    }
}

/// Build a read-only preview plan for scoped shader-cache or compat-prefix cleanup.
/// Reads metadata only; never modifies a file or traverses a preserved users directory.
pub fn plan_cleanup(game: &InstalledGame, scope: CleanupScope) -> Result<CleanupPlan, String> {
    if game.app_id == 0 {
        return Err("refusing cleanup: invalid app id 0".into());
    }
    if game.state == InstallState::Downloading {
        return Err("Wait for the download to finish before modifying this game.".into());
    }
    ensure_not_soundtrack(game, false, "cleanup")?;
    ensure_safe_input_path(&game.library, "source library")?;
    ensure_safe_input_path(&game.install_dir, "install folder")?;

    let root = game.library.join("steamapps").join(scope.bucket_name()).join(game.app_id.to_string());
    let mut plan = CleanupPlan {
        app_id: game.app_id,
        scope,
        root: root.clone(),
        targets: Vec::new(),
        total_bytes: 0,
        total_files: 0,
        preserved_paths: Vec::new(),
    };
    match fs::symlink_metadata(&root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(plan),
        Err(e) => return Err(cleanup_io(e)),
        Ok(_) => {}
    }
    let review = std::sync::Arc::new(capture_cleanup_review(&root, scope, game.app_id)?);
    plan.preserved_paths = review.preserved.keys().cloned().collect();
    for entry in &review.targets {
        let (bytes, file_count) = entry.totals();
        plan.targets.push(CleanupTarget {
            path: entry.path.clone(),
            bytes,
            file_count,
            is_dir: entry.stamp.kind == CleanupKind::Directory,
            review: Some(review.clone()),
        });
        plan.total_bytes = plan.total_bytes.saturating_add(bytes);
        plan.total_files = plan.total_files.saturating_add(file_count);
    }
    Ok(plan)
}

fn cleanup_entry_name(entry: &CleanupEntry) -> Result<&std::ffi::OsStr, String> {
    entry.path.file_name().ok_or_else(cleanup_changed)
}

#[cfg(windows)]
fn cleanup_disposition_completed(parent: &CleanupDirectory, name: &std::ffi::OsStr) -> Result<(), String> {
    parent.verify_named()?;
    // FileDispositionInfo marks delete-on-close. Do not turn a still
    // delete-pending name (sharing/access error), or a replacement, into a
    // completed-removal receipt. Never attempt to delete the name here.
    if !fs::symlink_metadata(parent.io_path().join(name)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Err(cleanup_changed());
    }
    Ok(())
}

// Delete only the previewed member names. Do not enumerate a live tree to
// discover new objects to remove. A checked object's name must never become
// a new authority after dropping its handle.
#[cfg(windows)]
fn remove_previewed_entry(parent: &CleanupDirectory, entry: &CleanupEntry) -> Result<(), String> {
    let name = cleanup_entry_name(entry)?;
    if entry.path.parent() != Some(parent.logical.as_path()) { return Err(cleanup_changed()); }
    let (path, object) = parent.child_for_delete(name)?;
    if object.stamp(&path)? != entry.stamp { return Err(cleanup_changed()); }
    if entry.stamp.kind == CleanupKind::Directory {
        let dir = CleanupDirectory::new(entry.path.clone(), parent.path.join(name), object)?;
        let expected_names = entry.children.iter().map(cleanup_entry_name).collect::<Result<Vec<_>, _>>()?;
        if dir.names()?.iter().map(|n| n.as_os_str()).ne(expected_names) { return Err(cleanup_changed()); }
        for child in &entry.children { remove_previewed_entry(&dir, child)?; }
        // Directory timestamps changed through reviewed child removal. Keep
        // the original DELETE handle, not a reopened path, through the mark.
        parent.verify_named()?;
        if dir.object.identity()? != entry.stamp.id || !dir.names()?.is_empty() { return Err(cleanup_changed()); }
        dir.object.delete_verified_handle()?;
        drop(dir);
    } else {
        parent.verify_named()?;
        object.delete_verified_handle()?;
        drop(object);
    }
    cleanup_disposition_completed(parent, name)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn cleanup_relocated_stamp(before: &CleanupStamp, after: &CleanupStamp) -> bool {
    // A successful rename changes ctime, not the identity, kind, size,
    // modification time or link target. No other change is authorized.
    before.id == after.id && before.kind == after.kind && before.bytes == after.bytes
        && before.modified == after.modified && before.link == after.link
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn cleanup_recover_or_preserve(reason: String, location: &Path,
    restore: impl FnOnce() -> Result<(), String>) -> String {
    if restore().is_ok() { reason }
    else { format!("{reason} Recovery retained at: {}", location.display()) }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct CleanupStage {
    dir: CleanupDirectory,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl CleanupStage {
    fn create(bucket: &CleanupDirectory, app_id: AppId) -> Result<Self, String> {
        use rustix::fs::{Mode, mkdirat};
        use std::hash::{BuildHasher, RandomState};
        // Separate randomly keyed hash generators plus the process serial.
        // The exclusive mkdir is the authority, never a guessed/reused name.
        // This sibling of the numeric app root is never a cleanup target
        // when a later preview opens just that exact app root.
        let tag = next_temp_tag();
        let name = format!(".aurora-cleanup-{app_id}-{tag}-{:016x}{:016x}",
            RandomState::new().hash_one(&tag), RandomState::new().hash_one(&tag));
        bucket.verify_named()?;
        mkdirat(&bucket.object.handle, name.as_str(), Mode::from_bits_truncate(0o700)).map_err(cleanup_io)?;
        let recovery = bucket.logical.join(&name);
        let dir = bucket.dir(std::ffi::OsStr::new(&name)).map_err(|reason|
            format!("{reason} Recovery retained at: {}", recovery.display()))?;
        let this = Self { dir };
        this.guard().map_err(|reason| format!("{reason} Recovery retained at: {}", recovery.display()))?;
        if !this.dir.names().map_err(|reason| format!("{reason} Recovery retained at: {}", recovery.display()))?.is_empty() {
            return Err(format!("{} Recovery retained at: {}", cleanup_changed(), recovery.display()));
        }
        Ok(this)
    }

    fn guard(&self) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        unsafe extern "C" { fn geteuid() -> u32; }
        self.dir.verify_named()?;
        let meta = self.dir.object.handle.metadata().map_err(cleanup_io)?;
        // SAFETY: Linux geteuid has no parameters and returns the effective
        // uid_t; observational, no state or permission changes.
        if !meta.is_dir() || meta.mode() & 0o777 != 0o700 || meta.uid() != unsafe { geteuid() } {
            return Err(cleanup_changed());
        }
        Ok(())
    }

    fn recover(&self, slot: &std::ffi::OsStr, id: CleanupId,
        parent: &CleanupDirectory, name: &std::ffi::OsStr) -> Result<(), String> {
        use rustix::fs::{RenameFlags, renameat_with};
        self.guard()?;
        parent.verify_named()?;
        let (_, live) = self.dir.child(slot)?;
        if live.identity()? != id { return Err(cleanup_changed()); }
        // Never overwrite an original path newly occupied during the move;
        // preserve the quarantined object on its original medium instead.
        renameat_with(&self.dir.object.handle, slot, &parent.object.handle, name,
            RenameFlags::NOREPLACE).map_err(cleanup_io)?;
        parent.verify_named()?;
        let (_, restored) = parent.child(name)?;
        if restored.identity()? != id { return Err(cleanup_changed()); }
        self.guard()?;
        if !fs::symlink_metadata(self.dir.io_path().join(slot)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Err(cleanup_changed());
        }
        Ok(())
    }

    fn slot_path(&self, slot: &std::ffi::OsStr) -> PathBuf {
        self.dir.logical.join(slot)
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn remove_previewed_entry(parent: &CleanupDirectory, entry: &CleanupEntry, stage: &CleanupStage) -> Result<(), String> {
    let name = cleanup_entry_name(entry)?;
    if entry.path.parent() != Some(parent.logical.as_path()) { return Err(cleanup_changed()); }
    let (path, original) = parent.child(name)?;
    if original.stamp(&path)? != entry.stamp { return Err(cleanup_changed()); }
    remove_checked_cleanup_entry(parent, entry, original, stage)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn remove_checked_cleanup_entry(parent: &CleanupDirectory, entry: &CleanupEntry, original: CleanupObject,
    stage: &CleanupStage) -> Result<(), String> {
    use rustix::fs::{AtFlags, RenameFlags, renameat_with, unlinkat};
    let name = cleanup_entry_name(entry)?;
    if entry.path.parent() != Some(parent.logical.as_path()) || original.identity()? != entry.stamp.id {
        return Err(cleanup_changed());
    }
    // Move the original *name* without replacement into a private,
    // same-volume descriptor-anchored directory, then prove what actually
    // moved against the still-held original handle before removing anything.
    // Linux has no inode-conditional unlinkat. This isolation closes the
    // original name swap; it does not claim atomicity against malicious same
    // UID interference inside the private directory.
    let slot = format!("entry-{}", next_temp_tag());
    let slot = std::ffi::OsStr::new(&slot);
    let recovery = stage.slot_path(slot);
    stage.guard()?;
    parent.verify_named()?;
    renameat_with(&parent.object.handle, name, &stage.dir.object.handle, slot,
        RenameFlags::NOREPLACE).map_err(cleanup_io)?;
    let (moved_path, moved) = stage.dir.child(slot)
        .map_err(|reason| format!("{reason} Recovery retained at: {}", recovery.display()))?;
    let moved_id = moved.identity()
        .map_err(|reason| format!("{reason} Recovery retained at: {}", recovery.display()))?;
    let result = (|| {
        stage.guard()?;
        parent.verify_named()?;
        if moved_id != original.identity()? { return Err(cleanup_changed()); }
        let relocated = moved.stamp(&moved_path)?;
        if !cleanup_relocated_stamp(&entry.stamp, &relocated) { return Err(cleanup_changed()); }
        let flags = if entry.stamp.kind == CleanupKind::Directory {
            let dir = CleanupDirectory::new(entry.path.clone(), stage.dir.path.join(slot), moved)?;
            let expected_names = entry.children.iter().map(cleanup_entry_name).collect::<Result<Vec<_>, _>>()?;
            if dir.names()?.iter().map(|n| n.as_os_str()).ne(expected_names) { return Err(cleanup_changed()); }
            for child in &entry.children { remove_previewed_entry(&dir, child, stage)?; }
            if !dir.names()?.is_empty() { return Err(cleanup_changed()); }
            AtFlags::REMOVEDIR
        } else { AtFlags::empty() };
        stage.guard()?;
        parent.verify_named()?;
        // A later replacement at the original name is not inspected or
        // removed. Report failure and keep the original if restoration would
        // overwrite it. The original object remains pinned across unlinkat.
        if !fs::symlink_metadata(parent.io_path().join(name)).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Err(cleanup_changed());
        }
        let (live_path, live) = stage.dir.child(slot)?;
        if live.identity()? != moved_id || live.kind()? != entry.stamp.kind
            || (entry.stamp.kind != CleanupKind::Directory && live.stamp(&live_path)? != relocated) {
            return Err(cleanup_changed());
        }
        unlinkat(&stage.dir.object.handle, slot, flags).map_err(cleanup_io)
    })();
    if let Err(reason) = result {
        return Err(cleanup_recover_or_preserve(reason, &recovery,
            || stage.recover(slot, moved_id, parent, name)));
    }
    Ok(())
}

#[cfg(not(any(windows, all(target_os = "linux", target_arch = "aarch64"))))]
fn remove_previewed_entry(_parent: &CleanupDirectory, _entry: &CleanupEntry) -> Result<(), String> {
    Err("Safe cleanup object disposal is unavailable on this platform.".into())
}

/// Execute a previously previewed plan. Cancellation neither scans nor deletes.
/// Every target and preserved boundary is revalidated before the first mutation.
/// This is not a filesystem transaction; a concurrent mutation or I/O failure
/// once removal has begun can stop remaining work, and never yields a success receipt.
pub fn execute_cleanup(plan: &CleanupPlan, confirmed: bool) -> Result<CleanupReport, String> {
    if !confirmed {
        return Ok(CleanupReport { cancelled: true, ..Default::default() });
    }
    let Some(first) = plan.targets.first() else {
        return Ok(CleanupReport::default());
    };
    let proof = first.review.as_ref().ok_or_else(cleanup_changed)?;
    if !proof.matches_summary(plan, proof)
        || &capture_cleanup_review(&plan.root, plan.scope, plan.app_id).map_err(|_| cleanup_changed())? != proof.as_ref()
    {
        return Err(cleanup_changed());
    }

    // One exclusive same-volume isolation directory for an entire native
    // cleanup. Never remove this directory by its public name: doing that
    // would reintroduce the original check/drop/name race. Leaving an empty
    // non-numeric sibling is intentional; never sweep it in later previews.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let stage = {
        let (canonical, roots) = open_cleanup_roots(&plan.root, plan.scope, plan.app_id)?;
        if canonical != proof.canonical || cleanup_root_ids(&roots)? != proof.roots { return Err(cleanup_changed()); }
        CleanupStage::create(&roots[1], plan.app_id)?
    };

    let mut report = CleanupReport::default();
    for target in &proof.targets {
        let (canonical, roots) = open_cleanup_roots(&plan.root, plan.scope, plan.app_id)?;
        if canonical != proof.canonical || cleanup_root_ids(&roots)? != proof.roots {
            return Err(cleanup_changed());
        }
        let rel_parent = target.path.parent().ok_or_else(cleanup_changed)?
            .strip_prefix(&proof.root).map_err(|_| cleanup_changed())?;
        let mut chain = Vec::new();
        for component in rel_parent.components() {
            let Component::Normal(name) = component else { return Err(cleanup_changed()) };
            let child = chain.last().unwrap_or(&roots[2]).dir(name)?;
            if proof.retained.get(&child.logical) != Some(&child.object.identity()?) {
                return Err(cleanup_changed());
            }
            chain.push(child);
        }
        let parent = chain.last().unwrap_or(&roots[2]);
        let name = cleanup_entry_name(target)?;
        if &capture_cleanup_entry(parent, name, false, 0).map_err(|_| cleanup_changed())? != target {
            return Err(cleanup_changed());
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        remove_previewed_entry(parent, target, &stage)?;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        remove_previewed_entry(parent, target)?;
        let (bytes, files) = target.totals();
        report.removed_paths.push(target.path.clone());
        report.freed_bytes = report.freed_bytes.saturating_add(bytes);
        report.removed_files = report.removed_files.saturating_add(files);
    }

    // Optional empty app root follows the same exact-object disposal;
    // never drop a validated root and remove a freshly resolved replacement.
    if proof.preserved.is_empty() {
        if let Ok((canonical, roots)) = open_cleanup_roots_mode(&plan.root, plan.scope, plan.app_id, true) {
            if canonical == proof.canonical && cleanup_root_ids(&roots)? == proof.roots
                && roots[2].names().is_ok_and(|entries| entries.is_empty())
            {
                #[cfg(windows)]
                {
                    let [_apps, bucket, app] = roots;
                    app.object.delete_verified_handle()?;
                    drop(app);
                    cleanup_disposition_completed(&bucket, plan.root.file_name().ok_or_else(cleanup_changed)?)?;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let entry = CleanupEntry { path: plan.root.clone(),
                        stamp: roots[2].object.stamp(&roots[2].path)?, children: Vec::new() };
                    if entry.stamp.id != proof.roots[2] { return Err(cleanup_changed()); }
                    // Hold the original empty app root descriptor throughout
                    // its own relocation and post-move identity checks.
                    remove_previewed_entry(&roots[1], &entry, &stage)?;
                }
            }
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        stage.guard().map_err(|reason| format!("{reason} Recovery retained at: {}", stage.dir.logical.display()))?;
        if !stage.dir.names().map_err(|reason| format!("{reason} Recovery retained at: {}", stage.dir.logical.display()))?.is_empty() {
            return Err(format!("{} Recovery retained at: {}", cleanup_changed(), stage.dir.logical.display()));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod scoped_cleanup_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "sir-scoped-cleanup-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_game(lib: &Path, app_id: AppId) -> InstalledGame {
        InstalledGame {
            app_id,
            name: "Sample Game".into(),
            library: lib.to_path_buf(),
            install_dir: lib.join("steamapps").join("common").join("Sample Game"),
            size_on_disk: 1024,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn shader_cache_cleanup_lists_exact_paths_defaults_to_cancel_and_isolates_others() {
        let tmp = TestDir::new("shader");
        let lib = tmp.path().join("SteamLibrary");
        let apps = lib.join("steamapps");
        let game = sample_game(&lib, 620);

        let target_cache = apps.join("shadercache").join("620");
        let other_cache = apps.join("shadercache").join("730");
        let compat_save = apps.join("compatdata").join("620").join("pfx").join("drive_c").join("users").join("steamuser").join("save.sav");
        let shared_proton = apps.join("common").join("Proton 11.0").join("proton");
        let game_exe = game.install_dir.join("game.exe");
        let userdata_save = lib.join("userdata").join("7").join("620").join("remote").join("slot1.sav");

        fs::create_dir_all(target_cache.join("fozpipelinesv6")).unwrap();
        fs::create_dir_all(&other_cache).unwrap();
        fs::create_dir_all(compat_save.parent().unwrap()).unwrap();
        fs::create_dir_all(shared_proton.parent().unwrap()).unwrap();
        fs::create_dir_all(&game.install_dir).unwrap();
        fs::create_dir_all(userdata_save.parent().unwrap()).unwrap();

        fs::write(target_cache.join("fozpipelinesv6").join("cache.foz"), vec![1u8; 4096]).unwrap();
        fs::write(target_cache.join("dxvk.cache"), vec![2u8; 512]).unwrap();
        fs::write(other_cache.join("other.foz"), b"other-game-cache").unwrap();
        fs::write(&compat_save, b"prefix-save").unwrap();
        fs::write(&shared_proton, b"proton-runtime").unwrap();
        fs::write(&game_exe, b"game-binary").unwrap();
        fs::write(&userdata_save, b"cloud-save").unwrap();

        let plan = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        assert_eq!(plan.root, target_cache);
        assert_eq!(plan.total_bytes, 4096 + 512);
        assert_eq!(plan.total_files, 2);
        assert_eq!(plan.targets.len(), 2);
        assert!(plan.targets.iter().any(|t| t.path == target_cache.join("dxvk.cache") && t.bytes == 512));
        assert!(plan.targets.iter().any(|t| t.path == target_cache.join("fozpipelinesv6") && t.bytes == 4096));

        // Cancel touches zero files.
        let cancelled = execute_cleanup(&plan, false).unwrap();
        assert!(cancelled.cancelled);
        assert!(cancelled.removed_paths.is_empty());
        assert_eq!(cancelled.freed_bytes, 0);
        assert!(target_cache.join("dxvk.cache").exists());
        assert!(target_cache.join("fozpipelinesv6").join("cache.foz").exists());

        // Confirmed cleanup removes only app 620's shader cache.
        let done = execute_cleanup(&plan, true).unwrap();
        assert!(!done.cancelled);
        assert_eq!(done.freed_bytes, 4096 + 512);
        assert_eq!(done.removed_files, 2);
        assert!(!target_cache.exists());

        // Saves, shared runtimes, game files, and other games are untouched.
        assert_eq!(fs::read(other_cache.join("other.foz")).unwrap(), b"other-game-cache");
        assert_eq!(fs::read(&compat_save).unwrap(), b"prefix-save");
        assert_eq!(fs::read(&shared_proton).unwrap(), b"proton-runtime");
        assert_eq!(fs::read(&game_exe).unwrap(), b"game-binary");
        assert_eq!(fs::read(&userdata_save).unwrap(), b"cloud-save");
    }

    #[test]
    fn compat_prefix_cleanup_preserves_user_saves_shared_runtimes_and_other_games() {
        let tmp = TestDir::new("compat");
        let lib = tmp.path().join("SteamLibrary");
        let apps = lib.join("steamapps");
        let game = sample_game(&lib, 620);

        let prefix = apps.join("compatdata").join("620");
        let users_dir = prefix.join("pfx").join("drive_c").join("users");
        let save_file = users_dir.join("steamuser").join("Documents").join("save.dat");
        let windows_dll = prefix.join("pfx").join("drive_c").join("windows").join("system32").join("fake.dll");
        let system_reg = prefix.join("pfx").join("system.reg");
        let version_file = prefix.join("version");
        let other_prefix = apps.join("compatdata").join("730").join("pfx").join("system.reg");
        let shared_runtime = apps.join("common").join("SteamLinuxRuntime_sniper").join("run");

        fs::create_dir_all(save_file.parent().unwrap()).unwrap();
        fs::create_dir_all(windows_dll.parent().unwrap()).unwrap();
        fs::create_dir_all(other_prefix.parent().unwrap()).unwrap();
        fs::create_dir_all(shared_runtime.parent().unwrap()).unwrap();
        fs::create_dir_all(&game.install_dir).unwrap();

        fs::write(&save_file, b"precious-save").unwrap();
        fs::write(&windows_dll, vec![3u8; 2048]).unwrap();
        fs::write(&system_reg, vec![4u8; 256]).unwrap();
        fs::write(&version_file, b"11.0-1").unwrap();
        fs::write(&other_prefix, b"other-prefix").unwrap();
        fs::write(&shared_runtime, b"sniper-runtime").unwrap();

        let plan = plan_cleanup(&game, CleanupScope::CompatPrefix).unwrap();
        assert_eq!(plan.root, prefix);
        assert_eq!(plan.preserved_paths, vec![users_dir.clone()]);
        assert_eq!(plan.total_bytes, 2048 + 256 + 6);
        assert!(!plan.targets.iter().any(|t| t.path.starts_with(&users_dir)));

        // Cancel leaves everything intact.
        let cancelled = execute_cleanup(&plan, false).unwrap();
        assert!(cancelled.cancelled);
        assert!(system_reg.exists() && windows_dll.exists() && version_file.exists());

        // Confirm cleans prefix state while preserving user saves, other games, and shared runtimes.
        let done = execute_cleanup(&plan, true).unwrap();
        assert!(!done.cancelled);
        assert_eq!(done.freed_bytes, 2048 + 256 + 6);
        assert!(!system_reg.exists());
        assert!(!windows_dll.exists());
        assert!(!version_file.exists());
        assert_eq!(fs::read(&save_file).unwrap(), b"precious-save");
        assert_eq!(fs::read(&other_prefix).unwrap(), b"other-prefix");
        assert_eq!(fs::read(&shared_runtime).unwrap(), b"sniper-runtime");

        // Defense in depth: a forged plan targeting pfx/drive_c/users is refused.
        let forged = CleanupPlan {
            app_id: 620,
            scope: CleanupScope::CompatPrefix,
            root: prefix.clone(),
            targets: vec![CleanupTarget { path: users_dir, bytes: 13, file_count: 1, is_dir: true, review: None }],
            total_bytes: 13,
            total_files: 1,
            preserved_paths: vec![],
        };
        assert!(execute_cleanup(&forged, true).is_err());
        assert_eq!(fs::read(&save_file).unwrap(), b"precious-save");
    }

    #[test]
    fn cleanup_rejects_downloading_state_zero_app_id_and_invalid_roots() {
        let tmp = TestDir::new("reject");
        let lib = tmp.path().join("SteamLibrary");
        let mut game = sample_game(&lib, 620);
        game.state = InstallState::Downloading;
        assert!(plan_cleanup(&game, CleanupScope::ShaderCache).is_err());

        let zero = sample_game(&lib, 0);
        assert!(plan_cleanup(&zero, CleanupScope::CompatPrefix).is_err());

        let forged = CleanupPlan {
            app_id: 620,
            scope: CleanupScope::ShaderCache,
            root: lib.join("steamapps").join("common").join("620"),
            targets: vec![CleanupTarget {
                path: lib.join("steamapps").join("common").join("620").join("file"),
                bytes: 1,
                file_count: 1,
                is_dir: false,
                review: None,
            }],
            total_bytes: 1,
            total_files: 1,
            preserved_paths: vec![],
        };
        assert!(execute_cleanup(&forged, true).is_err());
    }

    fn changed_cleanup_fixture(label: &str) -> (TestDir, InstalledGame, PathBuf) {
        let tmp = TestDir::new(label);
        let game = sample_game(&tmp.path().join("SteamLibrary"), 620);
        let root = game.library.join("steamapps").join("shadercache").join("620");
        fs::create_dir_all(root.join("z-cache")).unwrap();
        fs::create_dir_all(&game.install_dir).unwrap();
        fs::write(root.join("a-first"), b"first").unwrap();
        fs::write(root.join("z-cache").join("old"), b"data").unwrap();
        (tmp, game, root)
    }

    #[test]
    fn w52_cleanup_relocation_stamp_and_failed_restore_never_fake_success() {
        let stamp = CleanupStamp {
            id: CleanupId(4, [12; 16]), kind: CleanupKind::File, bytes: 42,
            modified: UNIX_EPOCH + std::time::Duration::from_secs(5),
            #[cfg(unix)]
            changed: (6,7),
            #[cfg(windows)]
            created: 99,
            link: None,
        };
        let mut moved = stamp.clone();
        #[cfg(unix)]
        { moved.changed = (8,9); }
        assert!(cleanup_relocated_stamp(&stamp, &moved));
        let mut wrong = moved.clone(); wrong.id = CleanupId(4,[13;16]);
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let mut wrong = moved.clone(); wrong.id = CleanupId(5,[12;16]);
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let mut wrong = moved.clone(); wrong.kind = CleanupKind::Directory;
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let mut wrong = moved.clone(); wrong.bytes = 43;
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let mut wrong = moved.clone(); wrong.modified = UNIX_EPOCH;
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let mut wrong = moved.clone(); wrong.link = Some(PathBuf::from("other"));
        assert!(!cleanup_relocated_stamp(&stamp, &wrong));
        let location = Path::new("synthetic-recovery-location");
        assert_eq!(cleanup_recover_or_preserve("changed".into(), location, || Ok(())), "changed");
        let retained = cleanup_recover_or_preserve("changed".into(), location, || Err("occupied".into()));
        assert!(retained.contains("changed") && retained.contains("synthetic-recovery-location"));
    }

    // Exclusive newly created private synthetic location only. No pre-delete,
    // no recursive cleanup even on failed assertion. Tiny fixtures are
    // deliberately retained under the test worker's temporary root.
    #[cfg(any(windows, all(target_os = "linux", target_arch = "aarch64")))]
    fn w52_cleanup_race_root() -> PathBuf {
        use std::hash::{BuildHasher, RandomState};
        let root = std::env::temp_dir().join(format!("aurora-w52-cleanup-{}-{:016x}{:016x}",
            next_temp_tag(), RandomState::new().hash_one(0u8), RandomState::new().hash_one(1u8)));
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&root).unwrap();
        fs::canonicalize(root).unwrap()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_cleanup_swap_after_last_check_moves_neither_object_to_deletion() {
        let root = w52_cleanup_race_root();
        let parent = CleanupDirectory::anchor(&root, root.clone()).unwrap();
        let name = std::ffi::OsStr::new("selected");
        let live = root.join(name);
        let retired = root.join("original-kept");
        fs::write(&live, b"original").unwrap();
        let entry = capture_cleanup_entry(&parent, name, false, 0).unwrap();
        let (path, held) = parent.child(name).unwrap();
        assert!(held.stamp(&path).unwrap() == entry.stamp);
        let stage = CleanupStage::create(&parent, 42).unwrap();
        // Deterministic substitution in the exact gap that previously dropped
        // the checked handle and deleted by name. Production helper has the
        // reviewed object pinned, but the name now denotes another inode.
        fs::rename(&live, &retired).unwrap();
        fs::write(&live, b"replaced").unwrap();
        assert!(remove_checked_cleanup_entry(&parent, &entry, held, &stage).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"replaced");
        assert_eq!(fs::read(&retired).unwrap(), b"original");
        assert!(stage.dir.names().unwrap().is_empty());
        // If the original destination has been reoccupied, restoration
        // must preserve both objects, never overwrite the new incumbent.
        let slot = std::ffi::OsStr::new("simulated-retained");
        use rustix::fs::{RenameFlags, renameat_with};
        renameat_with(&parent.object.handle, name, &stage.dir.object.handle, slot, RenameFlags::NOREPLACE).unwrap();
        let (_, moved) = stage.dir.child(slot).unwrap();
        fs::write(&live, b"new-incumbent").unwrap();
        assert!(stage.recover(slot, moved.identity().unwrap(), &parent, name).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"new-incumbent");
        assert_eq!(fs::read(stage.dir.io_path().join(slot)).unwrap(), b"replaced");
        assert_eq!(fs::read(&retired).unwrap(), b"original");
    }

    #[cfg(windows)]
    #[test]
    fn w52_cleanup_delete_handle_prevents_last_check_filename_swap() {
        let root = w52_cleanup_race_root();
        let parent = CleanupDirectory::anchor(&root, root.clone()).unwrap();
        let name = std::ffi::OsStr::new("selected");
        let path = root.join(name);
        let replacement = root.join("keep");
        fs::write(&path, b"reviewed").unwrap();
        fs::write(&replacement, b"unrelated").unwrap();
        let entry = capture_cleanup_entry(&parent, name, false, 0).unwrap();
        let (resolved, held) = parent.child_for_delete(name).unwrap();
        assert!(held.stamp(&resolved).unwrap() == entry.stamp);
        assert!(fs::rename(&path, root.join("old")).is_err(), "held DELETE handle denies rename sharing");
        assert!(fs::rename(&replacement, &path).is_err(), "replacement cannot take its name");
        held.delete_verified_handle().unwrap();
        drop(held);
        assert!(cleanup_disposition_completed(&parent, name).is_ok());
        assert!(!path.exists());
        fs::write(&path, b"new-after-disposition").unwrap();
        assert!(cleanup_disposition_completed(&parent, name).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new-after-disposition");
        assert_eq!(fs::read(&replacement).unwrap(), b"unrelated");
    }

    #[test]
    fn cleanup_rejects_same_size_rename_before_removing_any_target() {
        let (_tmp, game, root) = changed_cleanup_fixture("rename");
        let plan = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        let old = root.join("z-cache").join("old");
        let renamed = root.join("z-cache").join("new");
        fs::rename(&old, &renamed).unwrap();
        let fresh = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        assert_eq!((fresh.total_bytes, fresh.total_files), (plan.total_bytes, plan.total_files));
        assert_eq!(execute_cleanup(&plan, true).unwrap_err(), cleanup_changed());
        assert_eq!(fs::read(root.join("a-first")).unwrap(), b"first");
        assert_eq!(fs::read(renamed).unwrap(), b"data");
    }

    #[test]
    fn cleanup_rejects_added_members_and_cancel_has_no_release_receipt() {
        let (_tmp, game, root) = changed_cleanup_fixture("added");
        let plan = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        let added = root.join("z-cache").join("after-preview");
        fs::write(&added, b"new").unwrap();
        let cancelled = execute_cleanup(&plan, false).unwrap();
        assert!(cancelled.cancelled && cancelled.removed_paths.is_empty());
        assert_eq!((cancelled.freed_bytes, cancelled.removed_files), (0, 0));
        assert_eq!(execute_cleanup(&plan, true).unwrap_err(), cleanup_changed());
        assert_eq!(fs::read(root.join("a-first")).unwrap(), b"first");
        assert_eq!(fs::read(added).unwrap(), b"new");
    }

    #[test]
    fn cleanup_rejects_same_path_same_size_identity_replacement() {
        let (tmp, game, root) = changed_cleanup_fixture("replacement");
        let plan = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        let old = root.join("z-cache").join("old");
        let retired = tmp.path().join("original-inode");
        // Keep the original object allocated, so identity cannot be reused.
        fs::rename(&old, &retired).unwrap();
        fs::write(&old, b"data").unwrap();
        assert_eq!(execute_cleanup(&plan, true).unwrap_err(), cleanup_changed());
        assert_eq!(fs::read(root.join("a-first")).unwrap(), b"first");
        assert_eq!(fs::read(old).unwrap(), b"data");
        assert_eq!(fs::read(retired).unwrap(), b"data");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_rejects_link_substitution_without_following_it() {
        let (tmp, game, root) = changed_cleanup_fixture("link");
        let plan = plan_cleanup(&game, CleanupScope::ShaderCache).unwrap();
        let original = root.join("z-cache").join("old");
        let outside = tmp.path().join("keep");
        fs::rename(&original, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &original).unwrap();
        assert_eq!(execute_cleanup(&plan, true).unwrap_err(), cleanup_changed());
        assert!(fs::symlink_metadata(original).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(root.join("a-first")).unwrap(), b"first");
        assert_eq!(fs::read(outside).unwrap(), b"data");
    }

    #[test]
    fn delete_workshop_files_prunes_only_target_and_rejects_invalid_paths() {
        let tmp = TestDir::new("ws-delete");
        let ws = tmp.path().join("SteamLibrary").join("steamapps").join("workshop");
        let item_dir = ws.join("content").join("620").join("9001");
        let sibling_dir = ws.join("content").join("620").join("9002");
        fs::create_dir_all(&item_dir).unwrap();
        fs::create_dir_all(&sibling_dir).unwrap();
        fs::write(item_dir.join("mod.pak"), b"remove-me").unwrap();
        fs::write(sibling_dir.join("keep.pak"), b"keep-me").unwrap();

        let item = WorkshopItem { id: 9001, size: 9, updated: 100, folder: item_dir.clone() };
        delete_workshop_files(&item).unwrap();
        assert!(!item_dir.exists());
        assert_eq!(fs::read(sibling_dir.join("keep.pak")).unwrap(), b"keep-me");

        // Deleting an already-absent folder is a safe no-op.
        delete_workshop_files(&item).unwrap();

        // Wrong id / zero app id / non-workshop path are all refused.
        let wrong_id = WorkshopItem { id: 9003, size: 0, updated: 0, folder: sibling_dir.clone() };
        assert!(delete_workshop_files(&wrong_id).is_err());
        let zero_app = WorkshopItem {
            id: 9002,
            size: 0,
            updated: 0,
            folder: ws.join("content").join("0").join("9002"),
        };
        assert!(delete_workshop_files(&zero_app).is_err());
        let outside = WorkshopItem { id: 9002, size: 0, updated: 0, folder: tmp.path().join("9002") };
        assert!(delete_workshop_files(&outside).is_err());
        assert_eq!(fs::read(sibling_dir.join("keep.pak")).unwrap(), b"keep-me");
    }

    #[cfg(unix)]
    #[test]
    fn delete_workshop_files_refuses_symlink_escape() {
        let tmp = TestDir::new("ws-symlink-escape");
        let outside = tmp.path().join("victim");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), b"do-not-delete").unwrap();

        let ws = tmp.path().join("SteamLibrary").join("steamapps").join("workshop");
        let app_dir = ws.join("content").join("620");
        fs::create_dir_all(&app_dir).unwrap();
        let sym_item = app_dir.join("9001");
        std::os::unix::fs::symlink(&outside, &sym_item).unwrap();

        let item = WorkshopItem { id: 9001, size: 0, updated: 0, folder: sym_item.clone() };
        assert!(delete_workshop_files(&item).is_err());
        assert_eq!(fs::read(outside.join("precious.txt")).unwrap(), b"do-not-delete");

        // Also refuse when `content/<app>` itself is a symlink escaping outside `workshop`.
        let ws2 = tmp.path().join("SteamLibrary2").join("steamapps").join("workshop");
        fs::create_dir_all(ws2.join("content")).unwrap();
        let outside_app = tmp.path().join("outside_app");
        fs::create_dir_all(outside_app.join("9002")).unwrap();
        fs::write(outside_app.join("9002").join("keep.txt"), b"safe").unwrap();
        std::os::unix::fs::symlink(&outside_app, ws2.join("content").join("620")).unwrap();

        let escaped = WorkshopItem {
            id: 9002,
            size: 0,
            updated: 0,
            folder: ws2.join("content").join("620").join("9002"),
        };
        assert!(delete_workshop_files(&escaped).is_err());
        assert_eq!(fs::read(outside_app.join("9002").join("keep.txt")).unwrap(), b"safe");
    }
}

#[cfg(test)]
mod wave24_scoped_tests {
    use super::*;
    fn game()->InstalledGame{
        let library=std::env::temp_dir().join("synthetic-only-wave24");
        InstalledGame{app_id:42,name:"fixture".into(),install_dir:library.join("steamapps/common/game"),
            library,size_on_disk:10,last_updated:Some(3),last_update_bytes:None,last_played:None,
            playtime_minutes:None,state:InstallState::Installed}
    }
    fn report()->VerifyReport{
        VerifyReport{files:4,ok:1,missing:vec!["gfx/new".into(),"profiles/player.dat".into()],
            corrupt:vec!["bin/local-mod".into()],..Default::default()}
    }
    #[test]
    fn exact_list_keeps_existing_and_protected_files_even_if_sizes_match(){
        use RepairFileState::*;
        let p=ScopedRepairPlan::from_audit(9,&game(),1u8,&report()).unwrap();
        assert_eq!(p.files(),[("bin/local-mod".into(),DamagedKeepOriginal),("gfx/new".into(),Missing),("profiles/player.dat".into(),Protected)]);
        assert!(p.matches_copy(9,&game(),&1));
        assert!(!p.files().iter().any(|(s,_)|s=="local-save-with-unknown-name"));
        // No writer or overwrite capability is present in this plan.
        assert!(!p.explicitly_confirmed(false,&p));
    }
    #[test]
    fn fresh_confirm_rejects_same_count_changed_scope_volume_identity_owner_or_files(){
        let g=game(); let p=ScopedRepairPlan::from_audit(9,&g,1u8,&report()).unwrap();
        assert!(p.explicitly_confirmed(true,&p));
        let mut r=report();r.missing[0]="gfx/other".into();
        assert!(!p.explicitly_confirmed(true,&ScopedRepairPlan::from_audit(9,&g,1,&r).unwrap()));
        for (o,v) in [(8,1),(9,2)] {
            assert!(!p.explicitly_confirmed(true,&ScopedRepairPlan::from_audit(o,&g,v,&report()).unwrap()));
        }
        let mut other=p.clone();other.witness=Some([(1,2,3,4);2]);
        assert!(!p.explicitly_confirmed(true,&other));
        let mut g=g;g.last_updated=Some(4);assert!(!p.matches_copy(9,&g,&1));
    }
    #[test]
    fn ambiguous_reports_and_untrusted_targets_are_refused(){
        let g=game();assert!(ScopedRepairPlan::from_audit(0,&g,1,&report()).is_none());
        for r in [VerifyReport{cancelled:true,..report()},VerifyReport{unchecked_depots:vec![88],..report()},
            VerifyReport{files:5,..report()},VerifyReport{missing:vec!["GFX/A".into(),"gfx/a".into()],..report()},
            VerifyReport{missing:vec!["../save".into(),"real".into()],..report()}]{
            assert!(ScopedRepairPlan::from_audit(9,&g,1,&r).is_none());
        }
        let mut bad=g.clone();bad.install_dir=bad.library.join("userdata");
        assert!(ScopedRepairPlan::from_audit(9,&bad,1,&report()).is_none());
        bad=g;bad.state=InstallState::Downloading;assert!(ScopedRepairPlan::from_audit(9,&bad,1,&report()).is_none());
    }
    #[test]
    fn synthetic_retirement_only_stages_the_two_selected_names_in_order(){
        use RetireStep::*;let mut trace=vec![];
        retire_steps(|s|{trace.push(s);Ok(())},Path::new("retained")).unwrap();
        assert_eq!(trace,[StageManifest,CheckGame,StageGame,CheckBoth]);
    }
    #[test]
    fn refusal_restores_original_names_without_touching_any_other_copy(){
        use RetireStep::*;
        for (fail,expected) in [
            (StageManifest,vec![StageManifest]),(CheckGame,vec![StageManifest,CheckGame,ReturnManifest]),
            (StageGame,vec![StageManifest,CheckGame,StageGame,ReturnManifest]),
            (CheckBoth,vec![StageManifest,CheckGame,StageGame,CheckBoth,ReturnGame,ReturnManifest])]{
            let mut trace=vec![];
            assert!(retire_steps(|s|{trace.push(s);if s==fail{Err("blocked".into())}else{Ok(())}},Path::new("recovery")).is_err());
            assert_eq!(trace,expected);
        }
    }
    #[test]
    fn occupied_rollback_target_reports_the_retained_copy(){
        use RetireStep::*;let mut trace=vec![];
        let e=retire_steps(|s|{trace.push(s);if matches!(s,CheckBoth|ReturnGame){Err("no replacement".into())}else{Ok(())}},
            Path::new("retained-copy")).unwrap_err();
        assert!(e.contains("retained-copy"));assert_eq!(trace.last(),Some(&ReturnManifest));
    }
}
