//! A pending item is an intent to send one version, not authority over
//! whatever a shared save directory happens to contain on the next login.
use super::{Plan, Storage, Target, hash_local, hex, load_snapshot};
use crate::offline;
use model::AppId;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) const PAUSED: &str = "Cloud upload paused. The account or save version could not be confirmed. Review the files in Steam Cloud settings.";
pub(crate) const QUEUE_ERROR: &str = "Could not verify the pending cloud save record. Automatic upload was stopped.";
pub(crate) const LOCAL_ONLY: &str = "There is no cloud copy of this file. No files were deleted. Review the local save before uploading.";

pub(super) fn pause(mut report: model::CloudReport, reason: &str) -> model::CloudReport {
    // A partial scan cannot be the basis of a user choice. Reuse the
    // existing session-side hold so retries stop after one useful notice.
    report.review_changed = true;
    report.conflicts.clear();
    report.errors.push((String::new(), reason.into()));
    report
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileVersion {
    sha: String,
    bytes: u64,
    base: Option<String>,
    // A pre-existing, unchanged file in a shared folder is not evidence
    // that this account created it. It must not become a new upload.
    authorized: bool,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    version: u8,
    owner: u64,
    app: AppId,
    scope: String,
    // A digest of the pair (cloud name, resolved local path). No file
    // names, save bytes, login credentials or raw filesystem roots here.
    files: BTreeMap<String, FileVersion>,
}

fn digest(parts: &[&[u8]]) -> String {
    let mut h = Sha1::new();
    for part in parts {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    }
    hex(&h.finalize())
}

fn key(name: &str, path: &Path) -> String {
    digest(&[name.as_bytes(), path.as_os_str().as_encoded_bytes()])
}

pub(super) fn scope(t: &Target, storage: &Storage) -> Result<String, &'static str> {
    let mut parts = vec![t.steam_id.to_le_bytes().to_vec(), t.app_id.to_le_bytes().to_vec()];
    for (path, meta) in &storage.0 {
        parts.push(path.as_os_str().as_encoded_bytes().to_vec());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            parts.push(meta.dev().to_le_bytes().to_vec());
            parts.push(meta.ino().to_le_bytes().to_vec());
        }
        #[cfg(not(unix))]
        let _ = meta;
    }
    parts.push(vec![u8::from(t.steam_root.is_some()), u8::from(t.prefix_user.is_some())]);
    parts.push(serde_json::to_vec(&t.config.as_ref().map(|c| &c.save_files)).map_err(|_| PAUSED)?);
    Ok(digest(&parts.iter().map(Vec::as_slice).collect::<Vec<_>>()))
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Proof {
    pub(crate) fn belongs(&self, owner: u64, app: AppId) -> bool {
        owner != 0 && app != 0 && self.version == 1 && self.owner == owner && self.app == app
            && valid_sha(&self.scope) && self.files.iter().all(|(key, f)| {
                valid_sha(key) && valid_sha(&f.sha) && f.base.as_deref().is_none_or(valid_sha)
            })
    }

    // A quota-only title can finish offline without creating any API
    // files. An empty proof is specific to this login, title and volume.
    pub(super) fn confirms_empty(&self, owner: u64, app: AppId, scope: &str) -> bool {
        self.files.is_empty() && self.belongs(owner, app) && self.scope == scope
    }

    // A surviving slot cannot stand in for a missing pending save. Only use
    // paths from the local scan, before remote-only destinations are added.
    pub(super) fn pending_slots_present(&self, local: &BTreeMap<String, std::path::PathBuf>) -> bool {
        let mut required: std::collections::BTreeSet<_> = self.files.iter()
            .filter_map(|(k, v)| v.authorized.then_some(k.as_str())).collect();
        for (name, path) in local {
            if required.is_empty() { break; }
            required.remove(key(name, path).as_str());
        }
        required.is_empty()
    }

    // Equal local/cloud copies do not prove that the queued version
    // arrived. Another user can restore the old bytes on the same volume.
    // Require an exact match for every pending slot not shown for review.
    pub(super) fn unreviewed_slot_matches(
        &self, scope: &str, name: &str, path: &Path, sha: Option<&str>, bytes: u64,
    ) -> bool {
        valid_sha(scope) && self.files.get(&key(name, path)).is_none_or(|file| {
            !file.authorized || (sha == Some(file.sha.as_str()) && bytes == file.bytes)
        })
    }

    fn same_files(&self, observed: &Self) -> bool {
        self.belongs(observed.owner, observed.app) && self.scope == observed.scope
            && self.files.len() == observed.files.len()
            && self.files.iter().all(|(k, v)| observed.files.get(k).is_some_and(|n| n.sha == v.sha && n.bytes == v.bytes))
    }

    fn authorize(&mut self, before: &Self, prior: Option<&Self>) -> Result<(), &'static str> {
        if !self.belongs(before.owner, before.app) || self.scope != before.scope
            || prior.is_some_and(|p| !p.same_files(before))
        {
            return Err(PAUSED);
        }
        for (k, v) in &mut self.files {
            let start = before.files.get(k);
            let changed = start.is_none_or(|old| old.sha != v.sha || old.bytes != v.bytes);
            let previous = prior.and_then(|p| p.files.get(k));
            // A change to another account's pre-existing unverified file
            // is ambiguous. A new slot or this account's verified starting
            // bytes are the permitted baselines for a first local change.
            let known_start = match start {
                Some(old) => old.base.as_ref() == Some(&old.sha) && old.base == v.base,
                None => v.base.is_none(),
            };
            v.authorized = (changed && known_start) || previous.is_some_and(|old| old.authorized);
            // Preserve the last confirmed base across repeated offline runs.
            if let Some(old) = previous {
                v.base.clone_from(&old.base);
            }
        }
        // Deletions cannot authorize a remote delete or retire an old retry.
        if prior.is_some_and(|p| p.files.keys().any(|k| !self.files.contains_key(k))) {
            return Err(PAUSED);
        }
        Ok(())
    }
}

// Save locations may be mounted separately under an unchanged library,
// Proton prefix or Steam userdata root. A newly visible foreign slot must
// not be credited to a run that started with an empty directory there.
// Keep these observations in memory only: first-run folder creation must
// not change the persistent identity of an otherwise valid queue record.
fn watch_folders(t: &Target) -> Result<Storage, &'static str> {
    let mut watched = Vec::new();
    if !cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        return Ok(Storage(watched));
    }
    let mut dirs = std::collections::BTreeSet::from([t.remote_dir()]);
    for rule in t.config.iter().flat_map(|c| &c.save_files) {
        let Some(base) = t.root_dir(&rule.root) else { continue };
        let sub = t.expand(&super::rule_dir(&rule.path));
        if let Some(dir) = super::scan_folder(&base, &sub).map_err(|_| PAUSED)? {
            dirs.insert(dir);
        }
        dirs.insert(base);
    }
    // Absent first-run folders inherit their nearest existing directory.
    // A new submount must never make old saves look newly created.
    for dir in dirs {
        for existing in dir.ancestors() {
            let meta = match std::fs::symlink_metadata(existing) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                other => other.map_err(|_| PAUSED)?,
            };
            if !super::is_symlink_or_reparse(&meta) && meta.is_dir() {
                watched.push((existing.to_owned(), meta));
            }
            break;
        }
    }
    Ok(Storage(watched))
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn save_mount(path: &Path) -> Result<u64, &'static str> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW).open(path).map_err(|_| PAUSED)?;
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).map_err(|_| PAUSED)?;
    info.lines().find_map(|line| line.strip_prefix("mnt_id:"))
        .and_then(|v| v.trim().parse::<u64>().ok()).filter(|v| *v != 0).ok_or(PAUSED)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn new_slot_mount<'a>(
    roots: impl Iterator<Item = &'a Path>, path: &Path, mount: impl Fn(&Path) -> Result<u64, &'static str>,
) -> Result<(), &'static str> {
    let base = roots.filter(|root| path.starts_with(root)).max_by_key(|p| p.components().count()).ok_or(PAUSED)?;
    if mount(base)? == mount(path)? { Ok(()) } else { Err(PAUSED) }
}

fn capture(
    t: &Target, roots: &Storage, folders: &Storage, before: Option<&Proof>,
) -> Result<Proof, &'static str> {
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = before;
    roots.verify().map_err(|_| PAUSED)?;
    folders.verify().map_err(|_| PAUSED)?;
    let mut files = BTreeMap::new();
    let snapshot = load_snapshot(t);
    for (name, path) in t.scan_local().map_err(|_| PAUSED)? {
        let slot = key(&name, &path);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if before.is_some_and(|proof| !proof.files.contains_key(&slot)) {
            new_slot_mount(folders.0.iter().map(|(dir, _)| dir.as_path()), &path, save_mount)?;
        }
        let (sha, bytes) = hash_local(&path).map_err(|_| PAUSED)?;
        let base = snapshot.verified(t, &name);
        if files.insert(slot, FileVersion { sha, bytes, base, authorized: false }).is_some() {
            return Err(PAUSED);
        }
    }
    roots.verify().map_err(|_| PAUSED)?;
    folders.verify().map_err(|_| PAUSED)?;
    Ok(Proof { version: 1, owner: t.steam_id, app: t.app_id, scope: scope(t, roots)?, files })
}

// Keep only this login's start observation in memory. No deferred task
// may bind content after the player switches to a different account.
pub(crate) struct Run {
    target: Target,
    roots: Storage,
    folders: Storage,
    before: Proof,
    prior: Option<Proof>,
}

impl Run {
    pub(crate) async fn begin(target: Target) -> Option<Self> {
        tokio::task::spawn_blocking(move || {
            let prior = offline::pending_proof(target.steam_id, target.app_id, &target.install_dir).ok()?;
            let roots = Storage::capture(&target).ok()?;
            let folders = watch_folders(&target).ok()?;
            let before = capture(&target, &roots, &folders, None).ok()?;
            if prior.as_ref().is_some_and(|p| !p.same_files(&before)) {
                return None;
            }
            Some(Self { target, roots, folders, before, prior })
        }).await.ok().flatten()
    }

    pub(crate) async fn finish(self, owner: u64, app: AppId, dir: &Path) -> Result<(), &'static str> {
        if !self.before.belongs(owner, app) || self.target.install_dir != dir {
            return Err(PAUSED);
        }
        let (prior, after) = tokio::task::spawn_blocking(move || {
            let mut after = capture(&self.target, &self.roots, &self.folders, Some(&self.before))?;
            after.authorize(&self.before, self.prior.as_ref())?;
            Ok::<_, &'static str>((self.prior, after))
        }).await.map_err(|_| PAUSED)??;
        // Queue publication is in the session loop, never in a detached task.
        offline::stage_pending(owner, app, dir, prior.as_ref(), after)
    }
}

// Compare the entire local scan before permitting even one transfer.
// read_for_upload rehashes the immutable bytes handed to the transport.
pub(super) struct Check {
    pending: Option<Proof>,
    present: usize,
}

impl Check {
    pub(super) fn new(t: &Target, storage: &Storage, pending: Option<Proof>) -> Result<Self, &'static str> {
        if let Some(p) = &pending
            && (!p.belongs(t.steam_id, t.app_id) || p.scope != scope(t, storage)?)
        {
            return Err(PAUSED);
        }
        Ok(Self { pending, present: 0 })
    }

    pub(super) fn observe(
        &mut self, name: &str, path: &Path, local: Option<&str>, size: u64, remote: Option<&str>, plan: Plan,
    ) -> Result<(), &'static str> {
        let Some(p) = &self.pending else { return Ok(()) };
        let Some(sha) = local else { return Ok(()) };
        let Some(v) = p.files.get(&key(name, path)) else { return Err(PAUSED) };
        if v.sha != sha || v.bytes != size || (matches!(plan, Plan::Upload)
            && (!v.authorized || v.base.as_deref() != remote))
            || (v.authorized && matches!(plan, Plan::Skip | Plan::Download))
        {
            return Err(PAUSED);
        }
        self.present += 1;
        Ok(())
    }

    pub(super) fn complete(&self) -> bool {
        self.pending.as_ref().is_none_or(|p| self.present == p.files.len())
    }
}

#[cfg(test)]
mod cloud_ownership {
    use super::*;
    const A: u64 = (1 << 32) + 71;
    const B: u64 = (2 << 32) + 71;

    fn sample(sha: &str) -> Proof {
        Proof {
            version: 1, owner: A, app: 9, scope: "c".repeat(40),
            files: BTreeMap::from([(key("slot", Path::new("shared")), FileVersion {
                sha: sha.repeat(40), bytes: 7, base: Some("f".repeat(40)), authorized: false,
            })]),
        }
    }

    fn test_plan(proof: Proof, sha: &str, remote: &str) -> bool {
        let mut check = Check { pending: Some(proof), present: 0 };
        check.observe("slot", Path::new("shared"), Some(&sha.repeat(40)), 7, Some(&remote.repeat(40)), Plan::Upload).is_ok()
            && check.complete()
    }

    #[test]
    fn account_and_shared_file_version_are_both_required() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        assert!(queued.belongs(A, 9));
        assert!(!queued.belongs(B, 9));
        assert!(!queued.belongs(A, 10));
        assert!(test_plan(queued.clone(), "a", "f"));
        assert!(!test_plan(queued.clone(), "b", "f"));
        assert!(!test_plan(queued.clone(), "a", "c"));
        let old = queued.clone();
        assert!(queued.authorize(&sample("b"), Some(&old)).is_err());
    }

    #[test]
    fn a_shared_file_cannot_be_claimed_by_opening_and_closing_another_game_session() {
        let mut unchanged = sample("b");
        unchanged.authorize(&sample("b"), None).unwrap();
        assert!(!test_plan(unchanged, "b", "f"));
        let mut a = sample("a");
        a.authorize(&sample("f"), None).unwrap();
        let mut next = sample("a");
        next.authorize(&sample("a"), Some(&a)).unwrap();
        assert!(test_plan(next, "a", "f"));
    }

    #[test]
    fn empty_queue_proof_must_match_the_account_game_and_volume() {
        let mut queued = sample("a");
        let scope = queued.scope.clone();
        assert!(!queued.confirms_empty(A, 9, &scope));
        queued.files.clear();
        assert!(queued.confirms_empty(A, 9, &scope));
        assert!(!queued.confirms_empty(B, 9, &scope));
        assert!(!queued.confirms_empty(A, 10, &scope));
        assert!(!queued.confirms_empty(A, 9, &"d".repeat(40)));
    }

    #[test]
    fn partial_local_scan_cannot_retire_a_missing_pending_slot() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let second = queued.files.values().next().unwrap().clone();
        queued.files.insert(key("slot2", Path::new("card/save")), second);
        let mut scan = BTreeMap::from([("slot".into(), "shared".into())]);
        assert!(!queued.pending_slots_present(&scan));
        scan.insert("slot2".into(), "other/save".into());
        assert!(!queued.pending_slots_present(&scan));
        scan.insert("slot2".into(), "card/save".into());
        assert!(queued.pending_slots_present(&scan));
    }

    #[test]
    fn equal_cloud_and_replacement_card_cannot_retire_a_different_queued_save() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let replacement = "d".repeat(40);
        let matches = |scope: &str, sha: &str, bytes| {
            queued.unreviewed_slot_matches(scope, "slot", Path::new("shared"), Some(sha), bytes)
        };
        assert!(!matches(&replacement, &"b".repeat(40), 7));
        assert!(!matches(&replacement, &"a".repeat(40), 8));
        assert!(matches(&replacement, &"a".repeat(40), 7));
        assert!(!matches(&queued.scope, &"b".repeat(40), 7));
        assert!(!matches(&queued.scope, &"a".repeat(40), 8));
        assert!(matches(&queued.scope, &"a".repeat(40), 7));
        assert!(!matches("", &"a".repeat(40), 7));
    }

    #[test]
    fn new_slot_must_stay_on_the_original_save_mount() {
        let roots = [Path::new("root"), Path::new("root/saves")];
        let file = Path::new("root/saves/slot/new.sav");
        let check = |id| new_slot_mount(roots.into_iter(), file, |path| {
            if path == file { id } else if path == roots[1] { Ok(7) } else { Ok(3) }
        });
        assert_eq!(check(Ok(7)), Ok(()));
        assert_eq!(check(Ok(3)), Err(PAUSED));
        assert_eq!(check(Err(PAUSED)), Err(PAUSED));
        assert_eq!(new_slot_mount(roots.into_iter(), Path::new("other/file"), |_| Ok(7)), Err(PAUSED));
    }

    #[test]
    fn same_drive_account_switch_cannot_settle_a_different_pending_version() {
        let mut queued = sample("a");
        queued.authorize(&sample("f"), None).unwrap();
        let path = Path::new("shared");
        let matches = |sha: &str| {
            queued.unreviewed_slot_matches(&queued.scope, "slot", path, Some(sha), 7)
        };
        assert!(!matches(&"f".repeat(40)));
        assert!(matches(&"a".repeat(40)));
        let before = sample("b");
        let mut unchanged = before.clone();
        unchanged.authorize(&before, None).unwrap();
        assert!(unchanged.unreviewed_slot_matches(&queued.scope, "slot", path, Some(&"c".repeat(40)), 7));
    }

    #[test]
    fn no_extra_missing_or_retargeted_save_is_permitted() {
        let mut p = sample("a");
        p.authorize(&sample("f"), None).unwrap();
        let mut check = Check { pending: Some(p), present: 0 };
        assert!(!check.complete());
        let sha = "a".repeat(40);
        assert!(check.observe("another", Path::new("shared"), Some(&sha), 7, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("other"), Some(&sha), 7, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("shared"), Some(&sha), 8, None, Plan::Same).is_err());
        assert!(check.observe("slot", Path::new("shared"), Some(&sha), 7, None, Plan::Skip).is_err());
    }

    #[test]
    fn a_new_slot_and_a_confirmed_base_do_not_need_user_intervention() {
        let mut empty = sample("a");
        empty.files.clear();
        let mut new = sample("a");
        new.files.values_mut().next().unwrap().base = None;
        new.authorize(&empty, None).unwrap();
        let mut check = Check { pending: Some(new), present: 0 };
        assert!(check.observe("slot", Path::new("shared"), Some(&"a".repeat(40)), 7, None, Plan::Upload).is_ok());
        assert!(check.complete());
        let mut old = sample("a");
        old.authorize(&sample("f"), None).unwrap();
        assert!(test_plan(old, "a", "f"));
        let mut unknown = sample("a");
        unknown.authorize(&sample("b"), None).unwrap();
        assert!(!test_plan(unknown, "a", "f"));
        let mut missing = sample("a");
        missing.authorize(&empty, None).unwrap();
        assert!(!test_plan(missing, "a", "f"));
    }
}
