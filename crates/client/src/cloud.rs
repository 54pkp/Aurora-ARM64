//! Steam Cloud: keeps a game's saves the same on every PC, like Steam does.
//!
//! Two kinds of games:
//! - games that save through Steam's API keep files in
//!   `<Steam>/userdata/<account>/<app>/remote/`;
//! - Auto-Cloud games save into their own folders, which their app info
//!   lists (e.g. `%WinMyDocuments%My Games/Foo/*.sav`).
//!
//! Before a game starts, newer cloud files are downloaded; after it closes,
//! changed files are uploaded. A small record of the last sync tells
//! "changed here", "changed in the cloud" and "changed in both" (a conflict
//! the player decides) apart. Local files are backed up before replacing.

use model::{AppId, CloudConfig, CloudConflict, CloudReport};
use net::Connection;
use proto::*;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod review;
pub(crate) mod ownership;
pub(crate) use review::Review;
pub use review::{
    BackupEntry, BackupReceipt, ConflictChoice, RestoreOutcome, restore_from_backup,
};

/// Frontends can bind only to a live policy for one authenticated client/login.
/// A clone contains no path, filename, save bytes, or authorization to transfer.
#[derive(Clone)]
pub struct CloudRuntimeView(pub(crate) std::sync::Weak<std::sync::Mutex<CloudRuntimeSummary>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudRunResult { Checked, Transferred, Conflicts, Failed, Changed }
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackupInventory { #[default] Unchecked, Scanning, Verified(usize), Unavailable }

#[derive(Clone, Debug, Default)]
pub struct CloudRuntimeSummary {
    pub owner: model::SteamId,
    pub online: bool,
    pub active: std::collections::BTreeSet<AppId>,
    pub conflicts: std::collections::BTreeSet<AppId>,
    // None is not zero: wait for the account-tagged queue confirmation.
    pub pending: Option<std::collections::BTreeSet<AppId>>,
    pub last: Option<(AppId, u64, CloudRunResult)>,
    // A later no-op check is not the last successful transfer.
    pub last_transfer: Option<(AppId, u64)>,
    pub backups: BackupInventory,
    pub backup_apps: std::collections::BTreeSet<AppId>,
    pub(crate) awaiting_queue_owner: bool,
}

impl CloudRuntimeView {
    pub fn snapshot(&self) -> Option<CloudRuntimeSummary> {
        let cell = self.0.upgrade()?;
        let summary = cell.lock().ok()?;
        (summary.owner != 0).then(|| summary.clone())
    }

    pub fn same_login(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }

    /// Observe only events admitted by this client's login gate. File data and
    /// errors stay in State; they are never copied into process-wide UI state.
    pub(crate) fn observe(&self, before: &crate::State, event: &crate::Event) {
        let Some(cell) = self.0.upgrade() else { return };
        let Ok(mut s) = cell.lock() else { return };
        use crate::{Event, Link};
        if let Event::LoggedIn { steam_id, account } = event {
            if *steam_id != 0 && s.owner == *steam_id && account != "demo" {
                s.online = before.online();
                s.active.clear();
                s.conflicts.clear();
                s.pending = None;
                s.last = None;
                s.last_transfer = None;
                s.awaiting_queue_owner = false;
            }
            return
        }
        if before.steam_id != s.owner || s.owner == 0 ||
            before.phase != crate::state::Phase::LoggedIn || before.account == "demo" { return }
        match event {
            Event::Link(link) => {
                s.online = *link == Link::Online;
                if !s.online { s.active.clear(); s.conflicts.clear(); }
            }
            Event::CloudPending(_) => { s.pending = None; s.awaiting_queue_owner = true; }
            Event::CloudPendingOwned { owner, apps } if *owner == s.owner => {
                // A successful engine read emits CloudPending first. A failed read
                // emits only an empty ownership event; do not claim "zero pending".
                s.pending = s.awaiting_queue_owner.then(|| apps.iter().copied()
                    .filter(|id| *id != 0 && before.cloud_pending.contains(id)).collect());
                s.awaiting_queue_owner = false;
            }
            Event::CloudSyncing { app_id } if before.online() && *app_id != 0 => {
                s.online = true;
                s.conflicts.remove(app_id);
                s.active.insert(*app_id);
            }
            Event::CloudReport { report, .. } if before.online() && report.app_id != 0 => {
                s.online = true;
                s.active.remove(&report.app_id);
                s.conflicts.remove(&report.app_id);
                let result = if !report.errors.is_empty() { CloudRunResult::Failed }
                    else if report.review_changed { CloudRunResult::Changed }
                    else if !report.conflicts.is_empty() { CloudRunResult::Conflicts }
                    else if report.downloaded != 0 || report.uploaded != 0 { CloudRunResult::Transferred }
                    else { CloudRunResult::Checked };
                if !report.conflicts.is_empty() { s.conflicts.insert(report.app_id); }
                let finished = if report.finished == 0 { now() } else { report.finished };
                if result == CloudRunResult::Transferred { s.last_transfer = Some((report.app_id, finished)); }
                s.last = Some((report.app_id, finished, result));
            }
            _ => {}
        }
    }

    /// Explicit background verification of Aurora's local rollback manifests;
    /// never open live saves, official Steam settings or contact Steam.
    pub fn refresh_backups(&self, done: impl FnOnce() + Send + 'static) {
        let Some(cell) = self.0.upgrade() else { return };
        let owner = {
            let Ok(mut s) = cell.lock() else { return };
            if s.owner == 0 || s.backups == BackupInventory::Scanning { return }
            s.backups = BackupInventory::Scanning;
            s.owner
        };
        let target = self.clone();
        if std::thread::Builder::new().name("cloud-backup-inventory".into()).spawn(move || {
            let result = verified_backups(owner, || target.0.strong_count() != 0);
            if let Some(cell) = target.0.upgrade() && let Ok(mut s) = cell.lock()
                && s.owner == owner {
                s.backup_apps.clear();
                s.backups = match result {
                    Ok((count, ids)) => { s.backup_apps = ids; BackupInventory::Verified(count) }
                    Err(_) => BackupInventory::Unavailable,
                };
            }
            done();
        }).is_err() && let Ok(mut s) = cell.lock() { s.backups = BackupInventory::Unavailable; }
    }
}

#[cfg(test)]
mod runtime_summary_tests {
    use super::*;
    use crate::{Event, Link, State};
    use std::sync::{Arc, Mutex};

    #[test]
    fn queue_needs_same_owner_and_paired_read_and_reports_preserve_real_outcome() {
        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 7, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();
        st.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        st.apply(&Event::Link(Link::Online));
        let pending = Event::CloudPending(vec![11, 0, 11]);
        view.observe(&st, &pending);
        st.apply(&pending);
        view.observe(&st, &Event::CloudPendingOwned { owner: 8, apps: vec![11] });
        assert!(view.snapshot().unwrap().pending.is_none());
        view.observe(&st, &Event::CloudPendingOwned { owner: 7, apps: vec![0, 11, 12] });
        assert_eq!(view.snapshot().unwrap().pending.unwrap(), [11].into_iter().collect());
        // Failed read: an empty owner event without a preceding list.
        view.observe(&st, &Event::CloudPendingOwned { owner: 7, apps: vec![] });
        assert!(view.snapshot().unwrap().pending.is_none());
        view.observe(&st, &Event::CloudSyncing { app_id: 11 });
        assert!(view.snapshot().unwrap().active.contains(&11));
        view.observe(&st, &Event::CloudReport { report: CloudReport {
            app_id: 11, finished: 123, errors: vec![(String::new(), "failure".into())], ..Default::default()
        }, held_launch: None });
        let s = view.snapshot().unwrap();
        assert_eq!(s.last, Some((11, 123, CloudRunResult::Failed)));
        assert!(s.active.is_empty() && s.last_transfer.is_none());
        for (finished, uploaded) in [(124, 1), (130, 0)] {
            view.observe(&st, &Event::CloudReport { report: CloudReport {
                app_id: 11, finished, uploaded, ..Default::default()
            }, held_launch: None });
        }
        assert_eq!(view.snapshot().unwrap().last_transfer, Some((11, 124)));
        assert_eq!(view.snapshot().unwrap().last, Some((11, 130, CloudRunResult::Checked)));
        view.observe(&st, &Event::Link(Link::Offline));
        st.apply(&Event::Link(Link::Offline));
        view.observe(&st, &Event::CloudSyncing { app_id: 11 });
        assert!(view.snapshot().unwrap().active.is_empty());
        drop(cell);
        assert!(view.snapshot().is_none());
    }
}

fn verified_backups(owner: u64, active: impl Fn() -> bool) -> Result<(usize, std::collections::BTreeSet<AppId>), String> {
    if owner == 0 { return Err("No active account".into()) }
    let root = crate::store::local_data_dir().join("cloud-backups");
    let meta = match std::fs::symlink_metadata(&root) {
        Ok(meta) => meta, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, Default::default())),
        Err(e) => return Err(e.to_string()),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_dir() { return Err("Invalid backup root".into()) }
    let mut count = 0;
    let mut ids = std::collections::BTreeSet::new();
    for app in std::fs::read_dir(&root).map_err(|e| e.to_string())? {
        let app = app.map_err(|e| e.to_string())?;
        let Ok(id) = app.file_name().to_string_lossy().parse::<u32>() else { continue };
        let meta = std::fs::symlink_metadata(app.path()).map_err(|e| e.to_string())?;
        if id == 0 || !meta.is_dir() || is_symlink_or_reparse(&meta) { continue }
        for entry in std::fs::read_dir(app.path()).map_err(|e| e.to_string())? {
            if !active() { return Err("Login changed".into()) }
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.file_name().to_string_lossy().starts_with("rollback-") { continue }
            let meta = std::fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
            if !meta.is_dir() || is_symlink_or_reparse(&meta) { continue }
            // Legacy unmanifested copies are not verifiable restore points.
            match std::fs::symlink_metadata(entry.path().join(review::BACKUP_MANIFEST)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()), Ok(_) => {}
            }
            if BackupReceipt::load_scoped(&entry.path(), Some((owner, id)))?.is_some() { count += 1; ids.insert(id); }
        }
    }
    Ok((count, ids))
}

/// What to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Look only: report what would change.
    Check,
    /// Before playing: bring down newer cloud files.
    Download,
    /// After playing: send up changed files.
    Upload,
    /// Both directions.
    Sync,
}

/// Everything a sync needs to know about the game on this PC.
#[derive(Debug, Clone)]
pub struct Target {
    pub app_id: AppId,
    pub steam_id: u64,
    pub install_dir: PathBuf,
    pub steam_root: Option<PathBuf>,
    pub config: Option<CloudConfig>,
    pub cell_id: u32,
    /// Linux, a game run with Proton: its Windows user folder inside the
    /// Proton prefix (`…/pfx/drive_c/users/steamuser`), where its Windows
    /// save locations really are.
    pub prefix_user: Option<PathBuf>,
}

impl Target {
    fn account(&self) -> u32 {
        (self.steam_id & 0xFFFF_FFFF) as u32
    }

    /// Derive the effective OS for rule/rootoverride selection from existing
    /// fields (`prefix_user` indicates a Windows build running under Proton on Linux).
    fn build_os(&self) -> &'static str {
        if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if self.prefix_user.is_some() {
            "windows"
        } else {
            "linux"
        }
    }

    /// Steam's `<Steam>/userdata/<account>` directory (`SteamUserBaseStorage`).
    fn user_base_storage_dir(&self) -> PathBuf {
        let root = self.steam_root.clone().unwrap_or_else(|| crate::store::config_dir().join("steam"));
        root.join("userdata").join(self.account().to_string())
    }

    /// Where API-saved files live.
    fn remote_dir(&self) -> PathBuf {
        self.user_base_storage_dir().join(self.app_id.to_string()).join("remote")
    }

    /// Folder for a Steam root name like "WinMyDocuments" or "%GameInstall%".
    fn root_dir(&self, root: &str) -> Option<PathBuf> {
        let key = root.trim_matches('%').to_lowercase();
        // A Proton game: Windows folders are inside its prefix.
        if let Some(u) = &self.prefix_user {
            match key.as_str() {
                "winmydocuments" => return Some(u.join("Documents")),
                "winappdatalocal" => return Some(u.join("AppData/Local")),
                "winappdataroaming" => return Some(u.join("AppData/Roaming")),
                "winappdatalocallow" => return Some(u.join("AppData/LocalLow")),
                "winsavedgames" => return Some(u.join("Saved Games")),
                "winpictures" => return Some(u.join("Pictures")),
                "winvideos" => return Some(u.join("Videos")),
                "winmusic" => return Some(u.join("Music")),
                "winpublicdocuments" => {
                    return u.parent().map(|users| users.join("Public").join("Documents"));
                }
                "winprogramdata" => {
                    return u
                        .parent()
                        .and_then(|users| users.parent())
                        .map(|drive_c| drive_c.join("ProgramData"));
                }
                _ => {}
            }
        }
        let user = directories::UserDirs::new();
        let base = directories::BaseDirs::new();
        let home = base.as_ref().map(|b| b.home_dir().to_path_buf());
        Some(match key.as_str() {
            "gameinstall" => self.install_dir.clone(),
            "steamclouddocuments" => self.remote_dir(),
            "steamuserbasestorage" => self.user_base_storage_dir(),
            "winmydocuments" if cfg!(target_os = "windows") => user.as_ref()?.document_dir()?.to_path_buf(),
            "winappdatalocal" if cfg!(target_os = "windows") => base.as_ref()?.data_local_dir().to_path_buf(),
            "winappdataroaming" if cfg!(target_os = "windows") => base.as_ref()?.data_dir().to_path_buf(),
            "winappdatalocallow" if cfg!(target_os = "windows") => home?.join("AppData").join("LocalLow"),
            "winsavedgames" if cfg!(target_os = "windows") => home?.join("Saved Games"),
            "winpictures" if cfg!(target_os = "windows") => user.as_ref()?.picture_dir()?.to_path_buf(),
            "winvideos" if cfg!(target_os = "windows") => user.as_ref()?.video_dir()?.to_path_buf(),
            "winmusic" if cfg!(target_os = "windows") => user.as_ref()?.audio_dir()?.to_path_buf(),
            "winprogramdata" if cfg!(target_os = "windows") => {
                std::env::var_os("PROGRAMDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            }
            "winpublicdocuments" if cfg!(target_os = "windows") => {
                std::env::var_os("PUBLIC")
                    .map(|p| PathBuf::from(p).join("Documents"))
                    .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public\Documents"))
            }
            // Steam's Linux roots, for native Linux games.
            "linuxhome" if cfg!(target_os = "linux") => home?,
            "linuxxdgdatahome" if cfg!(target_os = "linux") => base.as_ref()?.data_dir().to_path_buf(),
            "linuxxdgconfighome" if cfg!(target_os = "linux") => base.as_ref()?.config_dir().to_path_buf(),
            "linuxxdgcachehome" if cfg!(target_os = "linux") => base.as_ref()?.cache_dir().to_path_buf(),
            // Steam's macOS roots.
            "machome" if cfg!(target_os = "macos") => home?,
            "macappsupport" if cfg!(target_os = "macos") => base.as_ref()?.data_dir().to_path_buf(),
            "macdocuments" if cfg!(target_os = "macos") => user.as_ref()?.document_dir()?.to_path_buf(),
            "macdesktop" if cfg!(target_os = "macos") => user.as_ref()?.desktop_dir()?.to_path_buf(),
            "maccaches" if cfg!(target_os = "macos") => base.as_ref()?.cache_dir().to_path_buf(),
            _ => return None,
        })
    }

    /// Steam's placeholders in Auto-Cloud paths.
    fn expand(&self, path: &str) -> String {
        path.replace("{64BitSteamID}", &self.steam_id.to_string()).replace("{Steam3AccountID}", &self.account().to_string())
    }

    fn root_override_for(&self, root: &str) -> Option<&model::RootOverride> {
        let cfg = self.config.as_ref()?;
        let target_os = self.build_os();
        let canonical = canonical_root(root);
        cfg.root_overrides.iter().find(|ov| {
            if !canonical_root(&ov.root).eq_ignore_ascii_case(&canonical) {
                return false;
            }
            let cmp = ov.os_compare.trim();
            if cmp == "!=" {
                !ov.os.eq_ignore_ascii_case(target_os)
            } else {
                ov.os.eq_ignore_ascii_case(target_os)
            }
        })
    }

    pub(super) fn rule_local_base_and_sub(&self, rule: &model::SaveRule) -> Option<(PathBuf, String)> {
        let target_os = self.build_os();
        let expanded_rule = rule_dir(&self.expand(&rule.path));
        if let Some(ov) = self.root_override_for(&rule.root) {
            let base = self.root_dir(&ov.use_instead)?;
            let transformed = apply_path_transforms(&expanded_rule, &ov.path_transforms);
            let add = rule_dir(&self.expand(&ov.add_path));
            let sub = join_rule_paths(&add, &transformed);
            return Some((base, sub));
        }
        if !rule.platforms.is_empty()
            && !rule
                .platforms
                .iter()
                .any(|p| p.eq_ignore_ascii_case("all") || p.eq_ignore_ascii_case(target_os))
        {
            return None;
        }
        let base = self.root_dir(&rule.root)?;
        Some((base, expanded_rule))
    }

    fn resolve_cloud_target(&self, name: &str) -> Option<(PathBuf, Vec<String>)> {
        if name.is_empty() || name.contains('\0') {
            return None;
        }
        if let Some(rest) = name.strip_prefix('%') {
            let end = rest.find('%')?;
            let raw_root = &rest[..end];
            let after_root = &rest[end + 1..];
            if raw_root.is_empty() {
                return None;
            }
            let cfg = self.config.as_ref()?;
            if cfg.save_files.is_empty() {
                return None;
            }
            cfg.save_files.iter().find_map(|rule| self.matches_save_rule(raw_root, after_root, rule))
        } else {
            let segs = safe_rel_segments(name)?;
            Some((self.remote_dir(), segs))
        }
    }

    fn matches_save_rule(&self, raw_root: &str, after_root: &str, rule: &model::SaveRule) -> Option<(PathBuf, Vec<String>)> {
        if !canonical_root(raw_root).eq_ignore_ascii_case(&canonical_root(&rule.root)) {
            return None;
        }
        let (base, local_sub) = self.rule_local_base_and_sub(rule)?;
        safe_rel_segments(after_root)?;
        let segs = safe_rel_segments(&self.expand(after_root))?;
        let rule_sub = rule_dir(&self.expand(&rule.path));
        let rule_segs = if rule_sub.is_empty() { Vec::new() } else { safe_rel_segments(&rule_sub)? };
        let file_dir = &segs[..segs.len() - 1];
        let file_name = &segs[segs.len() - 1];
        if file_dir.len() < rule_segs.len() {
            return None;
        }
        if !rule.recursive && file_dir.len() != rule_segs.len() {
            return None;
        }
        if !file_dir[..rule_segs.len()].iter().zip(&rule_segs).all(|(a, b)| a.eq_ignore_ascii_case(b)) {
            return None;
        }
        if !glob(&rule.pattern, file_name) {
            return None;
        }
        let mut out_segs = if local_sub.is_empty() {
            Vec::new()
        } else {
            safe_rel_segments(&local_sub)?
        };
        out_segs.extend_from_slice(&segs[rule_segs.len()..]);
        Some((base, out_segs))
    }

    /// Local file for a cloud name ("%Root%dir/file" or a plain API name),
    /// enforcing active `SaveRule`s and rejecting traversal or symlinks.
    pub fn local_path(&self, name: &str) -> Option<PathBuf> {
        let (base, segs) = self.resolve_cloud_target(name)?;
        resolve_under_root(&base, &segs)
    }

    /// Files on this PC that belong in the cloud: everything in the API
    /// folder plus files matching the Auto-Cloud rules. Cloud name -> path.
    fn scan_local(&self) -> std::io::Result<BTreeMap<String, PathBuf>> {
        let mut out = BTreeMap::new();
        let remote = self.remote_dir();
        for file in walk(&remote, true, true)? {
            if let Ok(rel) = file.strip_prefix(&remote)
                && !rel.to_string_lossy().starts_with('%')
            {
                out.insert(slashes(rel), file);
            }
        }
        for rule in self.config.iter().flat_map(|c| c.save_files.iter()) {
            let Some((base, local_sub)) = self.rule_local_base_and_sub(rule) else { continue };
            let Some(dir) = scan_folder(&base, &local_sub)? else { continue };
            let cloud_sub = rule_dir(&rule.path);
            for file in walk(&dir, rule.recursive, true)? {
                let Some(fname) = file.file_name().and_then(|n| n.to_str()) else { continue };
                if !glob(&rule.pattern, fname) {
                    continue;
                }
                let Ok(rel) = file.strip_prefix(&dir) else { continue };
                let mut name = format!("%{}%", canonical_root(&rule.root));
                if !cloud_sub.is_empty() {
                    name.push_str(&cloud_sub);
                    name.push('/');
                }
                name.push_str(&slashes(rel));
                out.insert(name, file);
            }
        }
        Ok(out)
    }
}

fn apply_path_transforms(path: &str, transforms: &[model::PathTransform]) -> String {
    let mut cur = rule_dir(path);
    for t in transforms {
        let find = rule_dir(&t.find);
        let replace = rule_dir(&t.replace);
        if find.is_empty() {
            continue;
        }
        if cur.eq_ignore_ascii_case(&find) {
            cur = replace;
        } else if cur.len() > find.len()
            && cur.is_char_boundary(find.len())
            && cur[..find.len()].eq_ignore_ascii_case(&find)
            && cur.as_bytes().get(find.len()) == Some(&b'/')
        {
            let rest = &cur[find.len() + 1..];
            cur = join_rule_paths(&replace, rest);
        }
    }
    cur
}

fn join_rule_paths(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (false, true) => a.to_string(),
        (true, false) => b.to_string(),
        (false, false) => format!("{a}/{b}"),
    }
}

/// An Auto-Cloud rule's folder with forward slashes and no slash at either
/// end: `KnightsEnd\Saved\SaveGames\` -> `KnightsEnd/Saved/SaveGames`.
/// (Trimming before converting left a trailing `\`, so files were named
/// `SaveGames//file.sav` in the cloud instead of Steam's `SaveGames/file.sav`.)
fn rule_dir(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_string()
}

// Validate every rule component before walking. A regular leaf directory
// can otherwise hide a redirected ancestor. Never rewrite ".." by omission.
fn scan_folder(base: &Path, sub: &str) -> std::io::Result<Option<PathBuf>> {
    let mut dir = base.to_path_buf();
    if !sub.is_empty() {
        let Some(parts) = safe_rel_segments(sub) else { return Ok(None) };
        for part in parts {
            if !scan_directory(&dir, true)? {
                return Ok(None);
            }
            dir.push(part);
        }
    }
    Ok(Some(dir)) // walk checks the final directory itself.
}

// A first-run folder may not exist. Losing an enumerated entry mid-scan
// means the result is incomplete, even if the rest of the tree was readable.
fn scan_directory(dir: &Path, optional: bool) -> std::io::Result<bool> {
    let meta = match std::fs::symlink_metadata(dir) {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    };
    if is_symlink_or_reparse(&meta) {
        return Ok(false);
    }
    if !meta.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    Ok(true)
}

const SCAN_FAILED: &str = "Could not read local saves. Check the game drive and try syncing again.";

// An installation and the selected roots must already exist. Do not let
// a download recreate a missing mount as an ordinary directory.
struct Storage(Vec<(PathBuf, std::fs::Metadata)>);

impl Storage {
    fn capture(t: &Target) -> std::io::Result<Self> {
        let mut roots = Vec::new();
        for path in std::iter::once(&t.install_dir).chain(&t.steam_root) {
            let meta = std::fs::metadata(path)?;
            if !meta.is_dir() {
                return Err(std::io::ErrorKind::NotADirectory.into());
            }
            roots.push((path.clone(), meta));
        }
        // A Proton prefix may not exist yet before the game's first launch.
        // Anchor to the prefix itself when present, or its nearest existing
        // ancestor directory so the underlying storage volume is still bound.
        if let Some(prefix) = &t.prefix_user {
            let mut bound = false;
            for ancestor in prefix.ancestors() {
                match std::fs::metadata(ancestor) {
                    Ok(meta) if meta.is_dir() => {
                        roots.push((ancestor.to_path_buf(), meta));
                        bound = true;
                        break;
                    }
                    Ok(_) => return Err(std::io::ErrorKind::NotADirectory.into()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
            if !bound {
                return Err(std::io::ErrorKind::NotFound.into());
            }
        }
        Ok(Self(roots))
    }

    fn verify(&self) -> Result<(), String> {
        for (path, original) in &self.0 {
            let current = std::fs::metadata(path).map_err(|_| SCAN_FAILED.to_string())?;
            if !current.is_dir() {
                return Err(SCAN_FAILED.into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
                    return Err(SCAN_FAILED.into());
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if original.creation_time() != current.creation_time() {
                    return Err(SCAN_FAILED.into());
                }
            }
            #[cfg(not(any(unix, windows)))]
            let _ = original;
        }
        Ok(())
    }
}

fn slashes(p: &Path) -> String {
    p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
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

fn is_valid_cloud_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.ends_with('.') || seg.ends_with(' ') {
        return false;
    }
    if seg.contains(['/', '\\', ':', '\0']) || seg.chars().any(|c| (c as u32) < 0x20) {
        return false;
    }
    if seg.eq_ignore_ascii_case("remotecache.vdf") || seg.to_ascii_lowercase().ends_with(".sircloud") || is_windows_reserved(seg) {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!((comps.next(), comps.next()), (Some(Component::Normal(s)), None) if !s.is_empty())
}

fn safe_rel_segments(rel: &str) -> Option<Vec<String>> {
    if rel.is_empty() || rel.contains('\0') {
        return None;
    }
    let norm = rel.replace('\\', "/");
    let mut out = Vec::new();
    for seg in norm.split('/') {
        if !is_valid_cloud_segment(seg) {
            return None;
        }
        out.push(seg.to_string());
    }
    (!out.is_empty()).then_some(out)
}

fn resolve_under_root(base: &Path, segs: &[String]) -> Option<PathBuf> {
    if segs.is_empty() {
        return None;
    }
    match std::fs::symlink_metadata(base) {
        Ok(m) if is_symlink_or_reparse(&m) || !m.is_dir() => return None,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let mut cur = base.to_path_buf();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let is_last = idx + 1 == segs.len();
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) {
                    return None;
                }
                if !is_last && !m.is_dir() {
                    return None;
                }
                if is_last && m.is_dir() {
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for rest in &segs[idx + 1..] {
                    cur.push(rest);
                }
                break;
            }
            Err(_) => return None,
        }
    }
    Some(cur)
}

fn prepare_parent_under_root(base: &Path, segs: &[String]) -> Result<PathBuf, String> {
    if segs.is_empty() {
        return Err("empty cloud path".into());
    }
    std::fs::create_dir_all(base).map_err(|e| e.to_string())?;
    let base_meta = std::fs::symlink_metadata(base).map_err(|e| e.to_string())?;
    if is_symlink_or_reparse(&base_meta) || !base_meta.is_dir() {
        return Err("refusing symlink save root".into());
    }
    let mut cur = base.to_path_buf();
    for seg in &segs[..segs.len() - 1] {
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) || !m.is_dir() {
                    return Err("refusing symlink or non-directory component in cloud path".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&cur).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    cur.push(&segs[segs.len() - 1]);
    if let Ok(m) = std::fs::symlink_metadata(&cur)
        && (is_symlink_or_reparse(&m) || m.is_dir())
    {
        return Err("refusing symlink or directory cloud target".into());
    }
    Ok(cur)
}

fn cloud_temp(parent: &Path) -> std::io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new().prefix(".aurora-").suffix(".sircloud").tempfile_in(parent)
}

/// Steam's spelling of root names in cloud file names.
fn canonical_root(root: &str) -> String {
    match root.trim_matches('%').to_lowercase().as_str() {
        "gameinstall" => "GameInstall".into(),
        "steamclouddocuments" => "SteamCloudDocuments".into(),
        "steamuserbasestorage" => "SteamUserBaseStorage".into(),
        "winmydocuments" => "WinMyDocuments".into(),
        "winappdatalocal" => "WinAppDataLocal".into(),
        "winappdataroaming" => "WinAppDataRoaming".into(),
        "winappdatalocallow" => "WinAppDataLocalLow".into(),
        "winsavedgames" => "WinSavedGames".into(),
        "winpictures" => "WinPictures".into(),
        "winvideos" => "WinVideos".into(),
        "winmusic" => "WinMusic".into(),
        "winprogramdata" => "WinProgramData".into(),
        "winpublicdocuments" => "WinPublicDocuments".into(),
        "linuxhome" => "LinuxHome".into(),
        "linuxxdgdatahome" => "LinuxXdgDataHome".into(),
        "linuxxdgconfighome" => "LinuxXdgConfigHome".into(),
        "linuxxdgcachehome" => "LinuxXdgCacheHome".into(),
        "machome" => "MacHome".into(),
        "macappsupport" => "MacAppSupport".into(),
        "macdocuments" => "MacDocuments".into(),
        "macdesktop" => "MacDesktop".into(),
        "maccaches" => "MacCaches".into(),
        _ => root.trim_matches('%').to_string(),
    }
}

fn walk(dir: &Path, recursive: bool, optional: bool) -> std::io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if !scan_directory(dir, optional)? {
        return Ok(out);
    }
    for entry in std::fs::read_dir(dir)? {
        let e = entry?;
        // A failed download may leave a .sircloud file. Its bytes must
        // never be treated as a save, even under a recursive "*" rule.
        if !e.file_name().to_str().is_some_and(is_valid_cloud_segment) {
            continue;
        }
        let p = e.path();
        let em = std::fs::symlink_metadata(&p)?;
        if is_symlink_or_reparse(&em) {
            continue;
        }
        if em.is_dir() {
            if recursive {
                out.extend(walk(&p, true, false)?);
            }
        } else if em.is_file() {
            out.push(p);
        }
    }
    Ok(out)
}

/// `*` and `?` wildcards, case-insensitive (Windows file names).
pub fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut pi, mut ni) = (0usize, 0usize);
    let (mut star, mut match_ni) = (None, 0usize);

    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            match_ni = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ni += 1;
            ni = match_ni;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod glob_tests {
    #[test]
    fn glob_pathological_wildcards_finish_linearly() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let pat = format!("{}*b", "*a".repeat(30));
            let no_match = super::glob(&pat, &"a".repeat(40));
            let yes_match = super::glob(&pat, &format!("{}b", "a".repeat(40)));
            let _ = tx.send((no_match, yes_match));
        });
        let (no_match, yes_match) = rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .expect("glob exhibited exponential backtracking");
        assert!(!no_match);
        assert!(yes_match);

        assert!(super::glob("***", ""));
        assert!(!super::glob("*?", ""));
        assert!(super::glob("a*b?c", "AxxBzc"));
        assert!(!super::glob("a*b?c", "AxxBc"));
        assert!(super::glob("save*.dat", "SAVE_01.DAT"));
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha1(data: &[u8]) -> Vec<u8> {
    Sha1::digest(data).to_vec()
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What each file was at the last successful sync (cloud name -> sha1 hex).
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Snapshot {
    files: BTreeMap<String, String>,
    // Older snapshots remain useful to detect conflicts. Only entries
    // actually observed or transferred under this full login can be used
    // as the base of an unattended upload.
    #[serde(default)]
    owner: u64,
    #[serde(default)]
    app: AppId,
    #[serde(default)]
    confirmed: std::collections::BTreeSet<String>,
}

impl Snapshot {
    fn verified(&self, t: &Target, name: &str) -> Option<String> {
        (self.owner == t.steam_id && self.app == t.app_id && self.confirmed.contains(name))
            .then(|| self.files.get(name).cloned()).flatten()
    }

    fn record(&mut self, t: &Target, name: String, sha: String) {
        if self.owner != t.steam_id || self.app != t.app_id {
            self.confirmed.clear();
            self.owner = t.steam_id;
            self.app = t.app_id;
        }
        self.confirmed.insert(name.clone());
        self.files.insert(name, sha);
    }
}

fn snapshot_path(t: &Target) -> PathBuf {
    scoped_snapshot_path(&crate::store::config_dir().join("cloud"), t)
}

fn scoped_snapshot_path(base: &Path, t: &Target) -> PathBuf {
    base.join("by-steam-id").join(t.steam_id.to_string()).join(format!("{}.json", t.app_id))
}

fn read_snapshot(path: &Path) -> Result<Option<Snapshot>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
        Ok(meta) if !meta.is_file() || is_symlink_or_reparse(&meta) => return Err(SCAN_FAILED.into()),
        Ok(_) => {}
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map(Some).map_err(|e| e.to_string())
}

fn load_snapshot(t: &Target) -> Result<Snapshot, String> {
    load_snapshot_at(&crate::store::config_dir().join("cloud"), t)
}

fn load_snapshot_at(base: &Path, t: &Target) -> Result<Snapshot, String> {
    if t.steam_id == 0 || t.app_id == 0 { return Err(ownership::PAUSED.into()); }
    let empty = || Snapshot { owner: t.steam_id, app: t.app_id, ..Default::default() };
    let snap = match read_snapshot(&scoped_snapshot_path(base, t))? {
        Some(s) if (s.owner, s.app) == (t.steam_id, t.app_id) => s,
        Some(_) => return Err(ownership::PAUSED.into()),
        None => {
            // The historical directory used the low 32 bits. Migrate on the next
            // successful sync, only from a receipt explicitly bound to this login.
            let legacy = base.join(t.account().to_string()).join(format!("{}.json", t.app_id));
            match read_snapshot(&legacy)? {
                Some(s) if (s.owner, s.app) == (t.steam_id, t.app_id) => s,
                _ => return Ok(empty()),
            }
        }
    };
    // Older records may hold `dir//file` names (see `rule_dir`); the clean
    // name wins when both are there.
    let mut files = BTreeMap::new();
    for (k, v) in snap.files.iter().filter(|(k, _)| clean_name(k) != **k) {
        files.insert(clean_name(k), v.clone());
    }
    for (k, v) in snap.files.into_iter().filter(|(k, _)| clean_name(k) == *k) {
        files.insert(k, v);
    }
    Ok(Snapshot { files, ..snap })
}

/// Match the separators used by scan_local and safe_rel_segments. Only use
/// the normalized key for comparison. Steam operations still need the raw name.
fn clean_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    // Root tokens are case-insensitive, unlike the game's Linux file names.
    let tail = if let Some((root, tail)) = name.strip_prefix('%').and_then(|s| s.split_once('%')) {
        out.push('%');
        out.push_str(&canonical_root(root));
        out.push('%');
        tail
    } else {
        name
    };
    for c in tail.chars() {
        let c = if c == '\\' { '/' } else { c };
        if c == '/' && out.ends_with('/') {
            continue;
        }
        out.push(c);
    }
    out
}

fn save_snapshot(t: &Target, s: &Snapshot) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    crate::store::write_private(&snapshot_path(t), &bytes).map_err(|e| e.to_string())
}

/// Format a Unix timestamp (seconds, UTC) for the legacy rollback-format fixture.
fn format_rollback_timestamp(stamp: u64) -> String {
    let days = (stamp / 86_400) as i64;
    let secs = stamp % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let hh = secs / 3600;
    let mm = (secs / 60) % 60;
    let ss = secs % 60;
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

fn create_rollback_dir(base: &Path, stamp: u64) -> Result<PathBuf, String> {
    crate::store::ensure_private_dir(base).map_err(|e| e.to_string())?;
    let label = format!("rollback-{}", format_rollback_timestamp(stamp));
    for suffix in 0u32..1000 {
        let name = if suffix == 0 { label.clone() } else { format!("{label}-{suffix}") };
        let candidate = base.join(&name);
        let builder = {
            #[cfg(unix)]
            let mut b = std::fs::DirBuilder::new();
            #[cfg(not(unix))]
            let b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                b.mode(0o700);
            }
            b
        };
        match builder.create(&candidate) {
            Ok(()) => {
                crate::store::ensure_private_dir(&candidate).map_err(|e| e.to_string())?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate rollback backup directory".into())
}

/// Every confirmed overwrite target requires a matching rollback copy.
/// Only an empty plan may return without creating a backup directory.
#[cfg(test)]
pub(crate) fn backup_files_before_overwrite<'a>(
    base: &Path,
    stamp: u64,
    files: impl IntoIterator<Item = (&'a str, &'a Path, &'a str)>,
) -> Result<Option<PathBuf>, String> {
    let mut to_back_up = Vec::new();
    for (name, path, expected) in files {
        match std::fs::symlink_metadata(path) {
            Ok(m) if is_symlink_or_reparse(&m) || !m.is_file() => {
                return Err("refusing to back up symlink or non-regular file".into());
            }
            Ok(_) => to_back_up.push((name, path, expected)),
            Err(e) => return Err(e.to_string()),
        }
    }
    if to_back_up.is_empty() {
        return Ok(None);
    }
    let dir = create_rollback_dir(base, stamp)?;
    for (name, path, expected) in to_back_up {
        let dest = backup_into(&dir, name, path)?;
        // Verify the actual rollback bytes, not a second read of the source.
        // A failed batch leaves all copies intact and authorizes no downloads.
        if hash_local(&dest).map_err(|e| e.to_string())?.0 != expected {
            return Err("save changed during sync".into());
        }
    }
    Ok(Some(dir))
}

fn backup_into(dir: &Path, name: &str, path: &Path) -> Result<PathBuf, String> {
    let segs = safe_rel_segments(&clean_name(name)).ok_or("invalid cloud backup path")?;
    crate::store::ensure_private_dir(dir).map_err(|e| e.to_string())?;
    let dest = prepare_parent_under_root(dir, &segs)?;
    crate::store::copy_private(path, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Timestamped pre-overwrite rollback backups under Aurora's local data dir.
pub fn backups_dir(app_id: AppId) -> PathBuf {
    crate::store::local_data_dir().join("cloud-backups").join(app_id.to_string())
}

/// Find the most recent verified atomic pre-overwrite rollback backup for `app_id`
/// for the exact signed-in account; anonymous lookups never reveal backups.
pub fn latest_backup(app_id: AppId, account: u64) -> Option<BackupReceipt> {
    if app_id == 0 || account == 0 { return None }
    let base = backups_dir(app_id);
    let top = std::fs::symlink_metadata(base.parent()?).ok()?;
    if is_symlink_or_reparse(&top) || !top.is_dir() { return None }
    let meta = std::fs::symlink_metadata(&base).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() { return None }
    let entries = std::fs::read_dir(&base).ok()?;
    let mut receipts: Vec<BackupReceipt> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            if !e.file_name().to_string_lossy().starts_with("rollback-") { return None }
            let path = e.path();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                return None;
            }
            BackupReceipt::load_scoped(&path, Some((account, app_id))).ok().flatten()
        })
        .collect();
    receipts.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.backup_dir.cmp(&a.backup_dir))
    });
    receipts.into_iter().next()
}

/// Roll back only files that still resolve to the selected account, installation
/// and current Steam Cloud rules. Do not follow an old manifest onto a moved copy.
pub fn restore_backup_for_game(
    receipt: &BackupReceipt, owner: u64, app: &model::OwnedApp,
    install_dir: &Path, steam_root: &Path,
) -> Result<RestoreOutcome, String> {
    if owner == 0 || owner != receipt.account || app.app_id != receipt.app_id
        || !install_dir.is_absolute() || !steam_root.is_absolute() || app.cloud.is_none()
        || receipt.backup_dir.parent() != Some(backups_dir(app.app_id).as_path())
    {
        return Err(review::CHANGED.into());
    }
    let target = Target {
        app_id: app.app_id, steam_id: owner, install_dir: install_dir.to_owned(),
        steam_root: Some(steam_root.to_owned()), config: app.cloud.clone(), cell_id: 0,
        prefix_user: crate::launch::proton_user_dir(app, install_dir),
    };
    let storage = Storage::capture(&target).map_err(|_| SCAN_FAILED.to_owned())?;
    review::restore_checked(receipt, |entry| {
        storage.verify()?;
        if target.local_path(&entry.cloud_name).as_ref() != Some(&entry.original_path) {
            return Err(review::CHANGED.into());
        }
        Ok(())
    })
}

/// Restore the most recent verified atomic rollback backup for `app_id` (and `account`).
pub fn restore_latest_backup(app_id: AppId, account: u64) -> Result<RestoreOutcome, String> {
    let receipt = latest_backup(app_id, account)
        .ok_or_else(|| "No verified rollback backup found for this game.".to_string())?;
    restore_from_backup(&receipt)
}

struct RemoteFile {
    /// The name as stored in the cloud (may differ from the clean key).
    raw: String,
    sha: String,
    time: u64,
    size: u64,
}

// Prefer the canonical spelling, then the lexically first raw name. The
// same listing in another order must select the same upload destination.
fn insert_remote(files: &mut HashMap<String, RemoteFile>, key: String, file: RemoteFile) -> Result<(), &'static str> {
    use std::collections::hash_map::Entry;
    match files.entry(key) {
        Entry::Vacant(entry) => { entry.insert(file); }
        Entry::Occupied(mut entry) => {
            let old = entry.get();
            if old.sha != file.sha {
                return Err(ownership::PAUSED);
            }
            let key = entry.key();
            if (file.raw != *key, &file.raw, file.time, file.size) < (old.raw != *key, &old.raw, old.time, old.size) {
                entry.insert(file);
            }
        }
    }
    Ok(())
}

// A forgotten or deleted file has no downloadable copy, but a new deletion
// must invalidate a pending "keep local" answer. Several raw names may
// normalize to one slot. Their order in the changelist is immaterial.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Tombstone {
    raw: String,
    state: ECloudStoragePersistState,
    time: Option<u64>,
    size: Option<u32>,
    sha: Option<Vec<u8>>,
}

// Clean keys identify local paths and snapshot entries. Updating an existing
// legacy cloud file must not create a second file under the cleaned key.
fn upload_name(key: &str, remote: Option<&RemoteFile>) -> String {
    remote.map_or_else(|| key.to_owned(), |r| r.raw.clone())
}

// The API scan and SteamCloudDocuments rules enumerate the same directory.
// Keep the existing spelling, including after a deletion. A different Linux
// path or two existing remote slots must still be considered independently.
fn documents_twin(
    name: &str, path: &Path, local: &BTreeMap<String, PathBuf>, known: impl Fn(&str) -> bool,
) -> bool {
    const PREFIX: &str = "%SteamCloudDocuments%";
    if known(name) { return false; }
    let other = if let Some(api) = name.strip_prefix(PREFIX) {
        api.to_owned()
    } else if !name.starts_with('%') {
        format!("{PREFIX}{name}")
    } else {
        return false;
    };
    known(&other) && local.get(&other).is_some_and(|p| p == path)
}

// Distinct remote roots or separators can resolve to the same local file.
// Never install the first version and discover the collision on the second.
fn separate_destinations<'a>(
    downloads: impl Iterator<Item = &'a Path>,
    mut uploads: impl Iterator<Item = &'a Path>,
) -> bool {
    let mut writes = std::collections::HashSet::new();
    let mut write_parents = std::collections::HashSet::new();
    for path in downloads {
        // A file cannot also be a save directory. The two cloud names may both
        // be new locally, so inspecting the current filesystem won't catch this.
        if write_parents.contains(path) || path.ancestors().skip(1).any(|p| writes.contains(p))
            || !writes.insert(path) { return false; }
        write_parents.extend(path.ancestors().skip(1));
    }
    writes.is_empty() || !uploads.any(|path| write_parents.contains(path)
        || path.ancestors().any(|p| writes.contains(p)))
}

// A later slot with unusable metadata must not leave an earlier index
// replaced. Validate only downloads in this plan, not unrelated platforms.
fn download_issue<'a>(files: impl IntoIterator<Item = (&'a str, &'a RemoteFile)>) -> Option<(String, String)> {
    for (name, remote) in files {
        if remote.sha.len() != 40 || !remote.sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some((name.to_owned(), "A cloud save has no valid checksum. Refresh cloud files.".into()));
        }
        if remote.size > MAX_CLOUD_UNCOMPRESSED_BYTES {
            return Some((name.to_owned(), "Steam Cloud download exceeds size limit".into()));
        }
    }
    None
}

/// One planned action for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    Same,
    Download,
    Upload,
    Conflict,
    /// Only in the cloud's history (deleted there); leave it.
    Skip,
}

fn decide(local: Option<&str>, remote: Option<&str>, last: Option<&str>) -> Plan {
    match (local, remote) {
        (None, Some(_)) => Plan::Download,
        (Some(_), None) if last.is_some() => Plan::Skip,
        (Some(_), None) => Plan::Upload,
        (Some(l), Some(r)) if l == r => Plan::Same,
        (Some(l), Some(r)) => match last {
            Some(s) if s == l => Plan::Download,
            Some(s) if s == r => Plan::Upload,
            _ => Plan::Conflict,
        },
        (None, None) => Plan::Skip,
    }
}

// A list-only check before deletion leaves no last-sync record. A
// tombstone is still evidence that this is not a brand new local slot.
// Keep upload-review classification mode-invariant across Check/Download/Upload/Sync
// so local-only files never jump between `transfers` and `files` when resolving a
// conflict (eliminating the `review_changed` trap).
fn needs_upload_review(_mode: Mode, plan: Plan, shared: bool, tombstone: bool) -> bool {
    plan == Plan::Upload && (shared || tombstone)
}

fn hash_local(path: &Path) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha1::new();
    let size = std::io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    Ok((hex(&hasher.finalize()), size))
}

const UPLOAD_SIZE_ERROR: &str = "Save exceeds the Steam upload size limit.";

// Bound a changing file to the size observed before the batch. Recheck
// the hash as well: a game may replace a slot with another of equal size.
fn upload_bytes(reader: impl std::io::Read, size: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if size > u64::from(u32::MAX) {
        return Err(UPLOAD_SIZE_ERROR.into());
    }
    let mut data = Vec::new();
    reader.take(size + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 != size {
        return Err("save changed during sync".into());
    }
    Ok(data)
}

fn read_for_upload(path: &Path, expected: &str, size: u64) -> Result<(Vec<u8>, Vec<u8>), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let data = upload_bytes(file, size)?;
    let sha = sha1(&data);
    if hex(&sha) != expected {
        return Err("save changed during sync".into());
    }
    Ok((data, sha))
}

/// Run an unbound sync. Side choices require Client::resolve_cloud with
/// the original report. An unbound attempt only returns the current state.
pub async fn sync(conn: &Connection, t: &Target, mode: Mode, keep_local: &[String], keep_cloud: &[String]) -> CloudReport {
    sync_if(conn, t, mode, keep_local, keep_cloud, &|| true).await
}

fn batch_ready(report: &CloudReport) -> bool {
    report.errors.is_empty() && report.conflicts.is_empty()
}

const CANCELLED: &str = "Steam Cloud sync stopped because the session or settings changed.";

fn still_allowed(valid: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    if valid() { Ok(()) } else { Err(CANCELLED.into()) }
}

// A removable drive can disappear during an upload RPC. Once that
// happens, only a new scan may resume, even if the mount comes back.
fn upload_allowed(
    lost: &std::sync::atomic::AtomicBool,
    valid: impl Fn() -> bool,
    mounted: impl FnOnce() -> bool,
) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    if lost.load(Relaxed) || !valid() { return false; }
    if !mounted() {
        lost.store(true, Relaxed);
        return false;
    }
    valid()
}

// Revocation can race the final response. Never publish success or mark a
// snapshot current after the caller withdrew its permission.
fn revoked(report: &mut CloudReport, valid: &(dyn Fn() -> bool + Sync)) -> bool {
    if valid() {
        return false;
    }
    if report.errors.is_empty() {
        report.errors.push((String::new(), CANCELLED.into()));
    }
    true
}

pub(crate) async fn sync_if(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
) -> CloudReport {
    let mut review = Review::new(t, None, None);
    let claim = if valid() && ownership::supports_cloud(t.config.as_ref()) {
        crate::offline::pending_claim(t.steam_id, t.app_id, &t.install_dir)
    } else { Ok(crate::offline::Claim::Absent) };
    sync_reviewed(conn, t, mode, keep_local, keep_cloud, valid, &mut review, &claim, false).await
}

/// Run a cloud sync gated by `SyncScopeGuard` (global/per-game toggles, app
/// `ufs` support, and single-sync-owner lease vs official Steam handoff).
/// When skipped, returns a quiet `CloudReport` with zero network traffic, zero
/// false conflict prompts, zero errors, and zero uploads.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_guarded(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    guard: &mut ownership::SyncScopeGuard,
    authority: ownership::SyncAuthority,
    valid: &(dyn Fn() -> bool + Sync),
) -> CloudReport {
    let lease = match guard.try_acquire_aurora_sync(t, authority) {
        Ok(lease) => lease,
        Err(quiet) => return quiet,
    };
    let report = sync_if(conn, t, mode, keep_local, keep_cloud, &|| valid() && lease.is_valid()).await;
    guard.release_aurora_sync(t.app_id, &lease);
    report
}

#[derive(Clone, Copy)]
enum CloudTransport<'a> {
    Live(&'a Connection),
    MockLocal(&'a Path),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MockRemoteEntry {
    raw: String,
    sha: String,
    time: u64,
    size: u64,
}

/// Strictly validate an `AURORA_CLOUD_MOCK_DIR` path: must canonicalize strictly
/// inside `/tmp/` (rejecting symlinks, `..` traversal, or `/tmp` itself).
pub fn validate_mock_cloud_dir(raw: &Path) -> Option<PathBuf> {
    if raw.as_os_str().is_empty() || !raw.is_absolute() {
        return None;
    }
    if raw.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    #[cfg(unix)]
    {
        let tmp_canon = std::fs::canonicalize(Path::new("/tmp")).ok()?;
        let canon = match std::fs::symlink_metadata(raw) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    return None;
                }
                std::fs::canonicalize(raw).ok()?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let parent = raw.parent()?;
                let leaf = raw.file_name()?;
                let p_meta = std::fs::symlink_metadata(parent).ok()?;
                if is_symlink_or_reparse(&p_meta) || !p_meta.is_dir() {
                    return None;
                }
                std::fs::canonicalize(parent).ok()?.join(leaf)
            }
            Err(_) => return None,
        };
        if canon == tmp_canon || !canon.starts_with(&tmp_canon) {
            return None;
        }
        Some(canon)
    }
    #[cfg(not(unix))]
    {
        let _ = raw;
        None
    }
}

fn mock_app_dir(root: &Path, app_id: AppId) -> PathBuf {
    root.join("remote").join(app_id.to_string())
}

fn mock_load_remote(root: &Path, app_id: AppId) -> Result<Vec<MockRemoteEntry>, String> {
    let index = mock_app_dir(root, app_id).join("index.json");
    match std::fs::read(&index) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| format!("Invalid mock cloud index: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Could not read mock cloud index: {e}")),
    }
}

fn mock_save_remote(root: &Path, app_id: AppId, entries: &[MockRemoteEntry]) -> Result<(), String> {
    let dir = mock_app_dir(root, app_id);
    crate::store::ensure_private_dir(&dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(entries).map_err(|e| e.to_string())?;
    crate::store::write_private(&dir.join("index.json"), &bytes).map_err(|e| e.to_string())
}

/// Stateful isolated mock-Cloud session for `--demo --separate` + `AURORA_CLOUD_MOCK_DIR=/tmp/...`.
/// Routes directly through production `sync_reviewed_inner` with 0 Steam CM RPCs and 0 VDF touch.
pub struct MockCloudSession {
    root: PathBuf,
    reviews: HashMap<AppId, Review>,
}

impl MockCloudSession {
    /// Construct a session only if `raw_dir` passes strict `/tmp/` validation.
    pub fn new(raw_dir: &Path) -> Option<Self> {
        let root = validate_mock_cloud_dir(raw_dir)?;
        Some(Self { root, reviews: HashMap::new() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Execute a full production `sync_reviewed` pass against the isolated `/tmp/...` mock store.
    pub async fn sync(
        &mut self,
        t: &Target,
        mode: Mode,
        keep_local: &[String],
        keep_cloud: &[String],
        receipt: Option<&std::sync::Arc<()>>,
    ) -> CloudReport {
        let previous = self.reviews.remove(&t.app_id);
        let mut review = Review::new(t, previous, receipt);
        let claim = Ok(crate::offline::Claim::Absent);
        let mut report = sync_reviewed_inner(
            CloudTransport::MockLocal(&self.root),
            t,
            mode,
            keep_local,
            keep_cloud,
            &|| true,
            &mut review,
            &claim,
            false,
        )
        .await;
        if let Some(published) = review.publish(&mut report) {
            self.reviews.insert(t.app_id, published);
        }
        report
    }

    /// Convenience entrypoint for `--demo --separate` where `Client::from_sender`
    /// delivers `Command::CloudSync` without an out-of-band receipt channel.
    pub async fn sync_demo(
        &mut self,
        t: &Target,
        mode: Mode,
        keep_local: &[String],
        keep_cloud: &[String],
    ) -> CloudReport {
        let receipt = if !keep_local.is_empty() || !keep_cloud.is_empty() {
            self.reviews.get(&t.app_id).map(|r| r.receipt())
        } else {
            None
        };
        self.sync(t, mode, keep_local, keep_cloud, receipt.as_ref()).await
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn sync_reviewed(
    conn: &Connection,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> CloudReport {
    sync_reviewed_inner(
        CloudTransport::Live(conn),
        t,
        mode,
        keep_local,
        keep_cloud,
        valid,
        review,
        claim,
        automatic,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sync_reviewed_inner(
    transport: CloudTransport<'_>,
    t: &Target,
    mode: Mode,
    keep_local: &[String],
    keep_cloud: &[String],
    valid: &(dyn Fn() -> bool + Sync),
    review: &mut Review,
    claim: &Result<crate::offline::Claim, &'static str>,
    automatic: bool,
) -> CloudReport {
    let mut report = CloudReport { app_id: t.app_id, finished: now(), quota_bytes: t.config.as_ref().map(|c| c.quota).unwrap_or(0), ..Default::default() };
    if revoked(&mut report, valid) {
        return report;
    }
    // Unbound callers and a manual recheck must not manufacture a conflict for
    // titles without Cloud support, even when an old local queue entry exists.
    if !ownership::supports_cloud(t.config.as_ref()) { return report; }
    use crate::offline::Claim;
    let claim = match claim {
        Ok(claim) => claim,
        Err(reason) => return ownership::pause(report, reason),
    };
    if let Err(reason) = ownership::validate_claim_identity(t.steam_id, t.app_id, claim) {
        return ownership::pause(report, reason);
    }
    review.bind_pending(claim);
    let manual_pending = !automatic && !matches!(claim, Claim::Absent);
    let proof = match (automatic, claim) {
        (true, Claim::Verified(proof)) if crate::offline::retry_cloud_pending(t.steam_id, t.app_id) => Some(proof.clone()),
        (true, _) => return ownership::pause(report, ownership::PAUSED),
        (false, _) => None,
    };
    // Bind the roots before waiting for a remote listing. Check mode can
    // still display remote names when the local drive is unavailable.
    let target = t.clone();
    let roots = tokio::task::spawn_blocking(move || Storage::capture(&target)).await;
    if revoked(&mut report, valid) {
        return report;
    }
    // What's in the cloud.
    let mut unavailable: HashMap<String, Vec<Tombstone>> = HashMap::new();
    let mut remote: HashMap<String, RemoteFile> = HashMap::new();
    let remote_raw_empty = match transport {
        CloudTransport::Live(conn) => {
            let list: CCloudGetAppFileChangelistResponse = match conn
                .call("Cloud.GetAppFileChangelist#1", &CCloudGetAppFileChangelistRequest { appid: Some(t.app_id), synced_change_number: Some(0) })
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    report.errors.push((String::new(), format!("Couldn't reach Steam Cloud: {e}")));
                    return report;
                }
            };
            if list.is_only_delta() {
                return ownership::pause(report, ownership::PAUSED);
            }
            for f in &list.files {
                let prefix = match f.path_prefix_index {
                    Some(i) => match list.path_prefixes.get(i as usize) {
                        Some(prefix) => prefix.as_str(),
                        None => return ownership::pause(report, ownership::PAUSED),
                    },
                    None => "",
                };
                let name = format!("{prefix}{}", f.file_name());
                let key = clean_name(&name);
                if f.persist_state() != ECloudStoragePersistState::KECloudStoragePersistStatePersisted {
                    unavailable.entry(key).or_default().push(Tombstone {
                        raw: name,
                        state: f.persist_state(),
                        time: f.time_stamp,
                        size: f.raw_file_size,
                        sha: f.sha_file.clone(),
                    });
                    continue;
                }
                let file = RemoteFile { raw: name, sha: hex(f.sha_file()), time: f.time_stamp(), size: f.raw_file_size() as u64 };
                if let Err(reason) = insert_remote(&mut remote, key, file) {
                    return ownership::pause(report, reason);
                }
                report.cloud_bytes += f.raw_file_size() as u64;
            }
            report.cloud_files = remote.len() as u32;
            report.files = remote.iter().map(|(name, r)| model::CloudFile { raw: r.raw.clone(), name: name.clone(), size: r.size, time: r.time }).collect();
            report.files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            if revoked(&mut report, valid) {
                return report;
            }
            if let Ok(q) = conn.call::<_, CCloudClientGetAppQuotaUsageResponse>("Cloud.ClientGetAppQuotaUsage#1", &CCloudClientGetAppQuotaUsageRequest { appid: Some(t.app_id) }).await {
                if q.max_num_bytes() > 0 {
                    report.quota_bytes = q.max_num_bytes();
                }
                report.cloud_bytes = report.cloud_bytes.max(q.existing_bytes());
            }
            list.files.is_empty()
        }
        CloudTransport::MockLocal(mock_root) => {
            let entries = match mock_load_remote(mock_root, t.app_id) {
                Ok(e) => e,
                Err(e) => {
                    report.errors.push((String::new(), e));
                    return report;
                }
            };
            let is_empty = entries.is_empty();
            for entry in entries {
                let key = clean_name(&entry.raw);
                let file = RemoteFile { raw: entry.raw, sha: entry.sha, time: entry.time, size: entry.size };
                if let Err(reason) = insert_remote(&mut remote, key, file) {
                    return ownership::pause(report, reason);
                }
                report.cloud_bytes += entry.size;
            }
            report.cloud_files = remote.len() as u32;
            report.files = remote.iter().map(|(name, r)| model::CloudFile { raw: r.raw.clone(), name: name.clone(), size: r.size, time: r.time }).collect();
            report.files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            if report.quota_bytes == 0 {
                report.quota_bytes = 10 * 1024 * 1024;
            }
            is_empty
        }
    };

    if revoked(&mut report, valid) {
        return report;
    }
    // What's on this PC.
    let target = t.clone();
    let scan = tokio::task::spawn_blocking(move || {
        let storage = roots.ok()?.ok()?;
        storage.verify().ok()?;
        Some((storage, target.scan_local().ok()?))
    }).await;
    let Ok(Some((storage, mut local))) = scan else {
        report.errors.push((String::new(), SCAN_FAILED.into()));
        return report;
    };
    if manual_pending && let Claim::Verified(queued) = claim && !queued.pending_slots_present(&local) {
        return ownership::pause(report, SCAN_FAILED);
    }
    // Sync/Upload may retire the queue even if all slots were already equal.
    // An unchanged path alone cannot identify a replaced library volume.
    let pending_sync = match claim {
        Claim::Verified(queued) if manual_pending && matches!(mode, Mode::Sync | Mode::Upload) => {
            let scope = match ownership::scope(t, &storage) {
                Ok(scope) => scope,
                Err(reason) => return ownership::pause(report, reason),
            };
            Some((queued, scope))
        }
        _ => None,
    };
    let mut check = match ownership::Check::new(t, &storage, proof) {
        Ok(check) => check,
        Err(reason) => return ownership::pause(report, reason),
    };
    let mut local_only = Vec::new();
    let mut observed_local = false;
    let mut absent = std::collections::HashSet::new();
    for name in remote.keys() {
        if !local.contains_key(name) {
            if let Some(p) = t.local_path(name) {
                absent.insert(name.as_str());
                local.insert(name.clone(), p);
            }
        }
    }
    let mut snap = match load_snapshot(t) {
        Ok(s) => s,
        Err(_) => return ownership::pause(report, ownership::QUEUE_ERROR),
    };
    let stamp = now();
    let mut uploads: Vec<(String, PathBuf, String, u64)> = Vec::new();
    let mut downloads = Vec::new();
    let mut converged = Vec::new();
    let mut conflicts = Vec::new();

    for (name, path) in &local {
        if revoked(&mut report, valid) {
            return report;
        }
        let input = path.clone();
        let hashed = tokio::task::spawn_blocking(move || hash_local(&input)).await;
        let (local_sha, local_size) = match hashed.map_err(std::io::Error::other).and_then(|result| result) {
            Ok((sha, size)) => (Some(sha), size),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && absent.contains(name.as_str()) => (None, 0),
            Err(e) => {
                report.errors.push((name.clone(), e.to_string()));
                continue;
            }
        };
        let r = remote.get(name);
        let plan = decide(local_sha.as_deref(), r.map(|r| r.sha.as_str()), snap.files.get(name).map(|s| s.as_str()));
        let twin = plan == Plan::Upload && r.is_none() && documents_twin(name, path, &local, |key| {
            remote.contains_key(key) || unavailable.contains_key(key) || snap.files.contains_key(key)
        });
        if (plan == Plan::Same || twin) && let Some((queued, scope)) = &pending_sync
            && !queued.unreviewed_slot_matches(scope, name, path, local_sha.as_deref(), local_size)
        {
            return ownership::pause(report, ownership::PAUSED);
        }
        let tombstones = unavailable.get(name).map(Vec::as_slice).unwrap_or_default();
        if automatic && (!tombstones.is_empty() && matches!(plan, Plan::Upload | Plan::Skip)
            || twin && !documents_twin(name, path, &local, |key| remote.contains_key(key)))
        {
            return ownership::pause(report, ownership::PAUSED);
        }
        if let Err(reason) = check.observe(name, path, local_sha.as_deref(), local_size, r.map(|r| r.sha.as_str()), plan) {
            return ownership::pause(report, reason);
        }
        observed_local |= local_sha.is_some();
        // Keep all receipt and ownership checks above, even for aliases.
        if twin { continue; }
        let review_upload = !automatic && needs_upload_review(
            mode, plan, !path.starts_with(t.remote_dir()), !tombstones.is_empty() && r.is_none(),
        );
        let plan = if (manual_pending || review_upload) && plan != Plan::Same && let Some(local) = &local_sha {
            if r.is_none() {
                let row = CloudConflict { name: name.clone(), local_time: mtime(path), cloud_time: 0, local_size, cloud_size: 0 };
                if !review.observe_local(&row, path, local, snap.files.get(name), tombstones) {
                    return ownership::pause(report, ownership::PAUSED);
                }
                local_only.push((name.clone(), path.clone(), local.clone(), local_size));
                report.conflicts.push(row);
                continue;
            }
            Plan::Conflict
        } else { plan };
        review.track_transfer(plan, name, path, local_sha.as_deref(), r, tombstones);
        match plan {
            Plan::Same => {
                report.up_to_date += 1;
                if matches!(mode, Mode::Sync | Mode::Download) && let Some(r) = r {
                    converged.push(review::PlannedTransfer {
                        cloud_name: r.raw.clone(), local_path: path.clone(), target_sha: r.sha.clone(),
                    });
                }
                if let Some(sha) = local_sha {
                    snap.record(t, name.clone(), sha);
                }
            }
            Plan::Skip => {}
            Plan::Conflict => {
                let r = r.expect("conflict needs a cloud file");
                let local = local_sha.expect("conflict needs a local file");
                let row = CloudConflict { name: name.clone(), local_time: mtime(path), cloud_time: r.time, local_size, cloud_size: r.size };
                if !review.observe(&row, path, &local, r, snap.files.get(name), tombstones) {
                    report.errors.push((name.clone(), "Could not verify the conflicting save versions.".into()));
                }
                conflicts.push((name, path, r, local, local_size));
                report.conflicts.push(row);
            }
            Plan::Download if matches!(mode, Mode::Download | Mode::Sync) => {
                if let Some(remote) = r {
                    downloads.push((name, path, remote, local_sha));
                }
            }
            Plan::Upload if matches!(mode, Mode::Upload | Mode::Sync) => {
                if let Some(sha) = local_sha {
                    uploads.push((upload_name(name, r), path.clone(), sha, local_size));
                }
            }
            // Check mode, or the other direction: just count.
            Plan::Download | Plan::Upload => {}
        }
    }
    if revoked(&mut report, valid) || !report.errors.is_empty() {
        return report;
    }
    if !check.complete() {
        return ownership::pause(report, ownership::PAUSED);
    }
    if manual_pending && !observed_local && matches!(mode, Mode::Sync | Mode::Upload) {
        // A manual sync can reconcile a verified empty queue with two
        // empty scans. Never release a hold or interpret a missing slot,
        // an unreadable root or a remote tombstone as an empty session.
        let empty = mode == Mode::Sync && keep_local.is_empty() && keep_cloud.is_empty()
            && local.is_empty() && remote_raw_empty
            && t.config.as_ref().is_some_and(|cfg| cfg.save_files.is_empty())
            && pending_sync.as_ref().is_some_and(|(proof, scope)| proof.confirms_empty(t.steam_id, t.app_id, scope))
            && crate::offline::retry_cloud_pending(t.steam_id, t.app_id);
        if !empty {
            return ownership::pause(report, ownership::PAUSED);
        }
    }
    if let Err(e) = storage.verify() {
        report.errors.push((String::new(), e));
        return report;
    }
    if !report.conflicts.is_empty() {
        match ownership::scope(t, &storage) {
            Ok(scope) => review.bind_storage(scope),
            Err(reason) => return ownership::pause(report, reason),
        }
    }
    let resolution = if keep_local.is_empty() && keep_cloud.is_empty() {
        match review.decide(mode, keep_local, keep_cloud) {
            review::Decision::Inspect => review::ResolutionPlan::Inspect,
            review::Decision::Refresh => review::ResolutionPlan::Refresh,
            review::Decision::Apply => review::ResolutionPlan::Apply {
                keep_local: Vec::new(),
                keep_cloud: Vec::new(),
            },
        }
    } else if keep_local.is_empty()
        && !conflicts.is_empty()
        && !local_only.is_empty()
        && keep_cloud.len() == report.conflicts.len()
        && report.conflicts.iter().all(|c| keep_cloud.contains(&c.name))
    {
        review.resolve_choice(mode, &ConflictChoice::KeepCloud)
    } else {
        let choice = ConflictChoice::PerFile {
            keep_local: keep_local.to_vec(),
            keep_cloud: keep_cloud.to_vec(),
        };
        review.resolve_choice(mode, &choice)
    };
    match resolution {
        review::ResolutionPlan::Cancelled | review::ResolutionPlan::Inspect => {
            if !report.conflicts.is_empty() {
                return report;
            }
        }
        review::ResolutionPlan::Refresh => {
            // Removal or convergence can turn a conflict into an ordinary
            // upload/download. Even then, never apply the stale answer.
            report.review_changed = true;
            if report.conflicts.is_empty() {
                report.errors.push((String::new(), review::CHANGED.into()));
            }
            return report;
        }
        review::ResolutionPlan::Apply {
            keep_local: resolved_local,
            keep_cloud: resolved_cloud,
        } => {
            if local_only.iter().any(|(name, _, _, _)| !resolved_local.contains(name)) {
                return ownership::pause(report, ownership::LOCAL_ONLY);
            }
            // When the user chooses cloud restore for every dual-sided conflict
            // (keeping zero remote conflicts local), preserve local-only Auto-Cloud
            // files untouched on disk instead of uploading them unexpectedly.
            let cloud_restore_only = !resolved_cloud.is_empty()
                && conflicts.iter().all(|(name, _, _, _, _)| resolved_cloud.contains(*name));
            if cloud_restore_only {
                // API-directory files can be ordinary uploads rather than conflict rows.
                // A cloud-restore decision does not authorize sending those new local files.
                uploads.retain(|(raw, _, _, _)| remote.contains_key(&clean_name(raw)));
            } else {
                uploads.extend(local_only);
            }
            for (name, path, remote, sha, local_size) in conflicts {
                if resolved_local.contains(name) {
                    // Use exactly the cloud name that was shown and rechecked.
                    uploads.push((remote.raw.clone(), path.clone(), sha, local_size));
                } else if resolved_cloud.contains(name) {
                    downloads.push((name, path, remote, Some(sha)));
                }
            }
            report.conflicts.clear();
        }
    }
    // Do not transfer part of a multi-file save while another file is
    // unresolved. A fresh, explicit choice resolves the next plan.
    if let Some((name, _, _, _)) = uploads.iter().find(|(_, _, _, size)| *size > u64::from(u32::MAX)) {
        report.errors.push((name.clone(), UPLOAD_SIZE_ERROR.into()));
        return report;
    }
    if !separate_destinations(
        downloads.iter().map(|(_, path, _, _)| path.as_path()),
        uploads.iter().map(|(_, path, _, _)| path.as_path()),
    ) {
        report.errors.push((String::new(), "Several cloud saves point to the same local file. Sync stopped.".into()));
        return report;
    }
    if let Some(error) = download_issue(downloads.iter().map(|(name, _, remote, _)| (name.as_str(), *remote))) {
        report.errors.push(error);
        return report;
    }
    if batch_ready(&report) && !downloads.is_empty() {
        // Before overwriting any local save, create a verifiable atomic rollback
        // backup (with SHA-1 manifest.json) tracked by an idempotent RetryJournal.
        // If backup fails, abort fail-closed before touching any target save.
        let planned_downloads: Vec<review::PlannedTransfer> = downloads
            .iter()
            .map(|(_, path, remote, _)| review::PlannedTransfer {
                cloud_name: remote.raw.clone(),
                local_path: (*path).clone(),
                target_sha: remote.sha.clone(),
            })
            .collect();
        let backup_base = backups_dir(t.app_id);
        let journal_path = backup_base.join(format!("retry-download-{}.json", t.steam_id));
        let mut journal = match review::RetryJournal::load_or_new(
            &journal_path, t.steam_id, t.app_id, review::RetryDirection::CloudWins,
            &planned_downloads, &converged,
        ) {
            Ok(j) => j,
            Err(e) => { report.errors.push((String::new(), e)); return report; }
        };
        let overwrite_targets: Vec<(String, PathBuf, String)> = downloads
            .iter()
            .filter_map(|(_, path, remote, local_sha)| {
                Some((remote.raw.clone(), (*path).clone(), local_sha.as_ref()?.clone()))
            })
            .collect();
        if !overwrite_targets.is_empty() {
            if let Err(e) = storage.verify() {
                report.errors.push((String::new(), e));
                return report;
            }
            if revoked(&mut report, valid) {
                return report;
            }
            let reuse = match journal.reuse_backup(&overwrite_targets) {
                Ok(reuse) => reuse,
                Err(e) => { report.review_changed = true; report.errors.push((String::new(), e)); return report; }
            };
            if !reuse {
                let backup_root = backup_base.clone();
                let account = t.steam_id;
                let app_id = t.app_id;
                let backup_res = tokio::task::spawn_blocking(move || {
                    let receipt = review::create_atomic_backup(
                        &backup_root,
                        account,
                        app_id,
                        stamp,
                        overwrite_targets.iter().map(|(name, path, _)| (name.as_str(), path.as_path())),
                    )?;
                    if let Some(ref r) = receipt && !r.covers(&overwrite_targets) {
                        // Preserve the snapshot; it cannot authorize this replacement.
                        return Err("save changed during sync".into());
                    }
                    Ok(receipt)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                match backup_res {
                    Ok(Some(receipt)) => {
                        tracing::info!(
                            "backed up {} local save(s) for app {} to {}",
                            receipt.entries.len(),
                            t.app_id,
                            receipt.backup_dir.display()
                        );
                        if let Err(e) = journal.attach_backup(receipt) {
                            report.errors.push((String::new(), e));
                            return report;
                        }
                    }
                    Ok(None) => {
                        report.errors.push((String::new(), review::CHANGED.into()));
                        return report;
                    }
                    Err(e) => {
                        report.errors.push((String::new(), format!("Could not back up local saves before overwriting: {e}")));
                        return report;
                    }
                }
            }
        }
        let backup = journal.backup_receipt().cloned().map(std::sync::Arc::new);
        // Complete every network fetch before making the first save visible. A
        // timeout on a later companion drops all private staging files; it never
        // leaves a new index paired with an old slot. Keep only paths, not whole
        // save payloads or one open file descriptor per download, between fetches.
        let mount = &storage;
        let mut staged = Vec::with_capacity(downloads.len());
        for (name, path, remote, original) in downloads {
            let fetched = match transport {
                CloudTransport::Live(conn) => stage_remote_download(conn, t, remote, path, valid, mount).await,
                CloudTransport::MockLocal(root) => stage_mock_download(root, t, remote, path, valid, mount).await,
            };
            match fetched {
                Ok(tmp) => staged.push((name, path, remote, original, tmp)),
                Err(e) => {
                    report.errors.push((name.clone(), e));
                    return report;
                }
            }
        }
        // Storage/authority, rollback bytes and originals may have changed while
        // awaiting a companion. Preflight the *entire* set without publishing.
        for (name, path, remote, original, tmp) in &staged {
            if let Err(e) = verify_install(t, path, remote, original.as_deref(), backup.as_ref(), tmp, valid, mount).await {
                report.errors.push(((*name).clone(), e));
                return report;
            }
        }
        // Persist the download retry journal only right before the first live save
        // overwrite begins: a network drop during staging never leaves an uncommitted
        // journal behind to block post-reconnect downloads of newer saves.
        if let Err(e) = journal.save(&journal_path) {
            report.errors.push((String::new(), e));
            return report;
        }
        for (name, path, remote, original, tmp) in staged {
            if let Err(e) = install_download(t, path, remote, original.as_deref(), backup.as_ref(), tmp, valid, mount).await {
                report.errors.push((name.clone(), e));
                return report;
            }
            let sha = remote.sha.clone();
            journal.mark_committed(remote.raw.clone(), sha.clone());
            report.downloaded += 1;
            snap.record(t, name.clone(), sha);
            if let Err(e) = journal.save(&journal_path) {
                report.errors.push((name.clone(), e));
                return report;
            }
        }
        if report.errors.is_empty() && journal.is_complete(&planned_downloads) {
            let _ = std::fs::remove_file(&journal_path);
        }
    }
    if !uploads.is_empty() && batch_ready(&report) && valid() {
        let planned_uploads: Vec<review::PlannedTransfer> = uploads
            .iter()
            .map(|(name, path, sha, _)| review::PlannedTransfer {
                cloud_name: name.clone(),
                local_path: path.clone(),
                target_sha: sha.clone(),
            })
            .collect();
        let upload_journal_path = backups_dir(t.app_id).join(format!("retry-upload-{}.json", t.steam_id));
        let mut upload_journal = match review::RetryJournal::load_or_new(
            &upload_journal_path, t.steam_id, t.app_id, review::RetryDirection::LocalWins,
            &planned_uploads, &[],
        ) {
            Ok(j) => j,
            Err(e) => { report.errors.push((String::new(), e)); return report; }
        };
        if let Err(e) = upload_journal.save(&upload_journal_path) {
            report.errors.push((String::new(), e));
            return report;
        }
        // An interrupted acknowledgement is reconciled against the fresh, complete
        // remote listing above: matching SHA => Same, never enqueue/submit it twice.
        // Conversely, a stale local journal must not claim a divergent remote is synced.
        let pending_uploads = uploads;
        {
            let lost = std::sync::atomic::AtomicBool::new(false);
            let allowed = || upload_allowed(&lost, valid, || storage.verify().is_ok());
            let result = match transport {
                CloudTransport::Live(conn) => upload(conn, t, &pending_uploads, &allowed).await,
                CloudTransport::MockLocal(mock_root) => upload_mock_local(mock_root, t, &pending_uploads, &allowed).await,
            };
            if lost.load(std::sync::atomic::Ordering::Relaxed) {
                report.errors.push((String::new(), SCAN_FAILED.into()));
                return report;
            }
            match result {
                Ok(done) => {
                    for (name, sha) in done {
                        upload_journal.mark_committed(name.clone(), sha.clone());
                        report.uploaded += 1;
                        snap.record(t, clean_name(&name), sha);
                    }
                    if let Err(e) = upload_journal.save(&upload_journal_path) {
                        report.errors.push((String::new(), e));
                        return report;
                    }
                }
                Err(e) => report.errors.push((String::new(), e)),
            }
        }
        if report.errors.is_empty() && upload_journal.is_complete(&planned_uploads) {
            let _ = std::fs::remove_file(&upload_journal_path);
        }
    }
    if !revoked(&mut report, valid) && batch_ready(&report) && mode != Mode::Check {
        if let Err(e) = storage.verify() {
            report.errors.push((String::new(), e));
            return report;
        }
        if !revoked(&mut report, valid) && let Err(e) = save_snapshot(t, &snap) {
            // The session may retire an offline queue item only after the local
            // reconciliation receipt has reached durable private storage.
            report.errors.push((String::new(), format!("Could not save the cloud sync receipt: {e}")));
        }
    }
    revoked(&mut report, valid);
    report.finished = now();
    report
}

// A failed item drops previously staged TempPaths before the caller can publish
// any of them. Futures are driven sequentially to bound in-memory cloud bytes.
#[cfg(test)]
async fn stage_all<T, E, F: std::future::Future<Output = Result<T, E>>>(
    items: impl IntoIterator<Item = F>,
) -> Result<Vec<T>, E> {
    let mut staged = Vec::new();
    for item in items { staged.push(item.await?); }
    Ok(staged)
}

async fn stage_mock_download(
    mock_root: &Path, t: &Target, remote: &RemoteFile, path: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    let name = remote.raw.as_str();
    let clean = clean_name(name);
    let (base, segs) = t.resolve_cloud_target(&clean).ok_or_else(|| "Cloud file is not allowed by save rules".to_string())?;
    let expected = resolve_under_root(&base, &segs).ok_or_else(|| "Cloud file path traverses a symlink".to_string())?;
    if expected != path {
        return Err("Cloud file target path mismatch".into());
    }
    let blob_path = mock_app_dir(mock_root, t.app_id).join("blobs").join(&remote.sha);
    let data = tokio::task::spawn_blocking(move || std::fs::read(&blob_path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Mock cloud blob missing: {e}"))?;
    let sha = sha1(&data);
    if hex(&sha) != remote.sha {
        return Err("Mock cloud blob failed SHA-1 verification".into());
    }
    stage_download(t, path, name, &data, remote.time, valid, storage)
}

async fn upload_mock_local(
    mock_root: &Path,
    t: &Target,
    files: &[(String, PathBuf, String, u64)],
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<(String, String)>, String> {
    still_allowed(valid)?;
    let mut entries = mock_load_remote(mock_root, t.app_id)?;
    let blobs_dir = mock_app_dir(mock_root, t.app_id).join("blobs");
    crate::store::ensure_private_dir(&blobs_dir).map_err(|e| e.to_string())?;
    let mut done = Vec::with_capacity(files.len());
    for (name, path, expected_sha, size) in files {
        still_allowed(valid)?;
        let p = path.clone();
        let exp = expected_sha.clone();
        let sz = *size;
        let (data, sha) = tokio::task::spawn_blocking(move || read_for_upload(&p, &exp, sz))
            .await
            .map_err(|e| e.to_string())??;
        let sha_hex = hex(&sha);
        crate::store::write_private(&blobs_dir.join(&sha_hex), &data).map_err(|e| e.to_string())?;
        let ts = now();
        let key = clean_name(name);
        entries.retain(|e| clean_name(&e.raw) != key);
        entries.push(MockRemoteEntry {
            raw: name.clone(),
            sha: sha_hex.clone(),
            time: ts,
            size: data.len() as u64,
        });
        done.push((name.clone(), sha_hex));
    }
    still_allowed(valid)?;
    mock_save_remote(mock_root, t.app_id, &entries)?;
    Ok(done)
}

async fn bounded_body(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>, String> {
    if response.content_length().is_some_and(|length| length > limit) {
        return Err("Steam Cloud download exceeds size limit".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() as u64 > limit - bytes.len() as u64 {
            return Err("Steam Cloud download exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn verify_destination(path: &Path, original: Option<&str>) -> Result<(), String> {
    let input = path.to_owned();
    let current = tokio::task::spawn_blocking(move || hash_local(&input)).await;
    match current.map_err(std::io::Error::other).and_then(|v| v) {
        Ok((sha, _)) if Some(sha.as_str()) == original => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && original.is_none() => {}
        _ => return Err("save changed during sync".into()),
    }
    Ok(())
}

/// Stage in the target filesystem for atomic rename, using a private suffix
/// excluded from all save scans. Dropping the TempPath discards it.
fn stage_download(
    target: &Target, path: &Path, name: &str, data: &[u8], modified: u64,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    storage.verify()?;
    let (base, segs) = target.resolve_cloud_target(&clean_name(name)).ok_or(review::CHANGED)?;
    let verified = prepare_parent_under_root(&base, &segs)?;
    if verified != path { return Err(review::CHANGED.into()); }
    let mut tmp = cloud_temp(verified.parent().ok_or(review::CHANGED)?).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut tmp, data).map_err(|e| e.to_string())?;
    if let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(modified)).filter(|_| modified != 0) {
        let _ = tmp.as_file().set_modified(time);
    }
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    Ok(tmp.into_temp_path())
}

#[allow(clippy::too_many_arguments)]
async fn verify_install(
    target: &Target, path: &Path, remote: &RemoteFile, original: Option<&str>,
    backup: Option<&std::sync::Arc<BackupReceipt>>, tmp: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<(), String> {
    still_allowed(valid)?;
    storage.verify()?;
    let (base, segs) = target.resolve_cloud_target(&clean_name(&remote.raw)).ok_or(review::CHANGED)?;
    if resolve_under_root(&base, &segs).as_deref() != Some(path) || tmp.parent() != path.parent() {
        return Err(review::CHANGED.into());
    }
    let meta = std::fs::symlink_metadata(tmp).map_err(|e| e.to_string())?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() { return Err(review::CHANGED.into()); }
    verify_destination(tmp, Some(&remote.sha)).await?;
    if let Some(expected) = original {
        let receipt = backup.cloned().ok_or(review::CHANGED)?;
        let (owner, app) = (target.steam_id, target.app_id);
        let (key, dst, sha) = (remote.raw.clone(), path.to_owned(), expected.to_owned());
        tokio::task::spawn_blocking(move || receipt.verify_original(owner, app, &key, &dst, &sha))
            .await.map_err(|e| e.to_string())??;
    }
    verify_destination(path, original).await?;
    if resolve_under_root(&base, &segs).as_deref() != Some(path) { return Err(review::CHANGED.into()); }
    storage.verify()?;
    still_allowed(valid)
}

/// Recheck at the rename boundary; do not overwrite a newly appeared file.
#[allow(clippy::too_many_arguments)]
async fn install_download(
    target: &Target, path: &Path, remote: &RemoteFile, original: Option<&str>,
    backup: Option<&std::sync::Arc<BackupReceipt>>, tmp: tempfile::TempPath,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<(), String> {
    verify_install(target, path, remote, original, backup, &tmp, valid, storage).await?;
    if original.is_some() { tmp.persist(path) } else { tmp.persist_noclobber(path) }
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    std::fs::File::open(path.parent().ok_or(review::CHANGED)?)
        .and_then(|dir| dir.sync_all()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Fetch and verify a single cloud payload without publishing any save.
async fn stage_remote_download(
    conn: &Connection, t: &Target, remote: &RemoteFile, path: &Path,
    valid: &(dyn Fn() -> bool + Sync), storage: &Storage,
) -> Result<tempfile::TempPath, String> {
    still_allowed(valid)?;
    let name = remote.raw.as_str();
    let clean = clean_name(name);
    let (base, segs) = t.resolve_cloud_target(&clean).ok_or_else(|| "Cloud file is not allowed by save rules".to_string())?;
    let expected = resolve_under_root(&base, &segs).ok_or_else(|| "Cloud file path traverses a symlink".to_string())?;
    if expected != path {
        return Err("Cloud file target path mismatch".into());
    }
    let r: CCloudClientFileDownloadResponse = conn
        .call("Cloud.ClientFileDownload#1", &CCloudClientFileDownloadRequest { appid: Some(t.app_id), filename: Some(name.to_string()), ..Default::default() })
        .await
        .map_err(|e| e.to_string())?;
    if r.encrypted() {
        return Err("This file is encrypted by Steam and can only be synced by the official client".into());
    }
    if r.sha_file().len() != 20 {
        return Err("Steam Cloud file is missing a 20-byte SHA-1 checksum".into());
    }
    if hex(r.sha_file()) != remote.sha {
        return Err("Cloud save changed during sync".into());
    }
    still_allowed(valid)?;
    let url = cloud_https_url(r.use_https(), r.url_host(), r.url_path())?;
    let mut req = http().get(url);
    for h in &r.request_headers {
        req = req.header(h.name(), h.value());
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if resp.url().scheme() != "https" {
        return Err("Refusing non-HTTPS Steam Cloud redirect".into());
    }
    if !resp.status().is_success() {
        return Err(format!("Steam Cloud answered {}", resp.status()));
    }
    let raw = bounded_body(resp, MAX_CLOUD_UNCOMPRESSED_BYTES).await?;
    let (data, _) = verify_cloud_download_bytes(&r, raw)?;
    stage_download(t, path, name, &data, r.time_stamp(), valid, storage)
}

/// Delete files from the game's cloud, by the names Steam stores them
/// under (`CloudFile::raw`). Copies on this PC stay, and aren't uploaded
/// again: the last-sync record still knows them, so the next sync treats
/// them as deleted in the cloud on purpose. Returns the names deleted.
pub async fn delete(conn: &Connection, t: &Target, names: &[String]) -> Result<Vec<String>, String> {
    delete_if(conn, t, names, &|| true).await
}

pub(crate) async fn delete_if(
    conn: &Connection,
    t: &Target,
    names: &[String],
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<String>, String> {
    still_allowed(valid)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let machine = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Aurora".into());
    let batch: CCloudBeginAppUploadBatchResponse = conn
        .call(
            "Cloud.BeginAppUploadBatch#1",
            &CCloudBeginAppUploadBatchRequest {
                appid: Some(t.app_id),
                machine_name: Some(machine),
                files_to_upload: Vec::new(),
                files_to_delete: names.to_vec(),
                client_id: Some(now()),
                app_build_id: Some(0),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for name in names {
        if !valid() {
            break;
        }
        let r = conn
            .call::<_, CCloudClientDeleteFileResponse>(
                "Cloud.ClientDeleteFile#1",
                &CCloudClientDeleteFileRequest { appid: Some(t.app_id), filename: Some(name.clone()), is_explicit_delete: Some(true), upload_batch_id: batch.batch_id },
            )
            .await;
        match r {
            Ok(_) => done.push(name.clone()),
            Err(e) => failed.push(format!("{name}: {e}")),
        }
    }
    complete_transfer(conn, t, &batch, names.len(), done, failed, valid).await
}

// End an opened batch even if it was cancelled. A failed batch must never
// be acknowledged as successful, including during the last file's RPC.
async fn complete_transfer<T>(
    conn: &Connection,
    t: &Target,
    batch: &CCloudBeginAppUploadBatchResponse,
    expected: usize,
    done: Vec<T>,
    mut failed: Vec<String>,
    valid: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<T>, String> {
    require_complete_batch(expected, done.len(), &mut failed);
    let allowed = still_allowed(valid);
    let success = failed.is_empty() && allowed.is_ok();
    let completion = conn
        .call::<_, CCloudCompleteAppUploadBatchResponse>(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            &CCloudCompleteAppUploadBatchRequest {
                appid: Some(t.app_id),
                batch_id: batch.batch_id,
                batch_eresult: Some(if success { 1 } else { 2 }),
            },
        )
        .await;
    allowed?;
    still_allowed(valid)?;
    finish_batch(done, failed, completion.map(|_| ()).map_err(|e| e.to_string()))
}

// A disconnect between two operations may be followed immediately by a
// reconnect. Current reachability cannot acknowledge an unattempted file.
fn require_complete_batch(expected: usize, committed: usize, errors: &mut Vec<String>) {
    if errors.is_empty() && (expected == 0 || expected != committed) {
        errors.push("Incomplete Steam Cloud batch. Reconnect and recheck the saves.".into());
    }
}

fn finish_batch<T>(done: Vec<T>, mut errors: Vec<String>, completion: Result<(), String>) -> Result<Vec<T>, String> {
    if let Err(e) = completion {
        errors.push(format!("completing cloud batch: {e}"));
    }
    if errors.is_empty() { Ok(done) } else { Err(errors.join("; ")) }
}

/// Send changed files up in one batch. Returns (name, sha) of each sent file.
async fn upload(conn: &Connection, t: &Target, files: &[(String, PathBuf, String, u64)], valid: &(dyn Fn() -> bool + Sync)) -> Result<Vec<(String, String)>, String> {
    still_allowed(valid)?;
    let machine = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Aurora".into());
    let batch: CCloudBeginAppUploadBatchResponse = conn
        .call(
            "Cloud.BeginAppUploadBatch#1",
            &CCloudBeginAppUploadBatchRequest {
                appid: Some(t.app_id),
                machine_name: Some(machine),
                files_to_upload: files.iter().map(|f| f.0.clone()).collect(),
                files_to_delete: Vec::new(),
                client_id: Some(now()),
                app_build_id: Some(0),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    let mut done = Vec::new();
    let mut failed = Vec::new();
    for (name, path, expected, size) in files {
        if !valid() {
            break;
        }
        // The upload batch may have waited behind other files or a user decision.
        if t.local_path(&clean_name(name)).as_ref() != Some(path) {
            failed.push("save changed during sync".into());
            break;
        }
        let (input, hash, size) = (path.clone(), expected.clone(), *size);
        let read = tokio::task::spawn_blocking(move || read_for_upload(&input, &hash, size)).await;
        let (data, sha) = match read.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(file) => file,
            Err(e) => {
                failed.push(format!("{name}: {e}"));
                break;
            }
        };
        if let Err(e) = still_allowed(valid) {
            failed.push(e);
            break;
        }
        let begin: Result<CCloudClientBeginFileUploadResponse, _> = conn
            .call(
                "Cloud.ClientBeginFileUpload#1",
                &CCloudClientBeginFileUploadRequest {
                    appid: Some(t.app_id),
                    file_size: Some(data.len() as u32),
                    raw_file_size: Some(data.len() as u32),
                    file_sha: Some(sha.clone()),
                    time_stamp: Some(mtime(path)),
                    filename: Some(name.clone()),
                    cell_id: Some(t.cell_id),
                    can_encrypt: Some(false),
                    is_shared_file: Some(false),
                    upload_batch_id: batch.batch_id,
                    ..Default::default()
                },
            )
            .await;
        let ok = match begin {
            Ok(b) if valid() => send_blocks_if(&b, &data, valid).await.and_then(|_| still_allowed(valid)),
            Ok(_) => Err(CANCELLED.into()),
            Err(e) => {
                failed.push(format!("{name}: {e}"));
                break;
            }
        };
        let commit: Result<CCloudClientCommitFileUploadResponse, _> = conn
            .call(
                "Cloud.ClientCommitFileUpload#1",
                &CCloudClientCommitFileUploadRequest { transfer_succeeded: Some(ok.is_ok() && valid()), appid: Some(t.app_id), file_sha: Some(sha.clone()), filename: Some(name.clone()) },
            )
            .await;
        match (ok, commit) {
            (Ok(()), Ok(c)) if c.file_committed() => done.push((name.clone(), hex(&sha))),
            (Err(e), _) => failed.push(format!("{name}: {e}")),
            (_, Err(e)) => failed.push(format!("{name}: {e}")),
            _ => failed.push(format!("{name}: Steam didn't accept the file")),
        }
        if !failed.is_empty() {
            break;
        }
    }
    complete_transfer(conn, t, &batch, files.len(), done, failed, valid).await
}

/// Upload a single shared file (e.g. Workshop content or preview image) via Steam Cloud.
pub(crate) async fn upload_shared_file(conn: &Connection, app_id: AppId, cell_id: u32, name: &str, data: &[u8]) -> Result<(), String> {
    if data.len() as u64 > MAX_CLOUD_UNCOMPRESSED_BYTES {
        return Err("file exceeds maximum upload size".into());
    }
    let sha = sha1(data);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let begin: CCloudClientBeginFileUploadResponse = conn
        .call(
            "Cloud.ClientBeginFileUpload#1",
            &CCloudClientBeginFileUploadRequest {
                appid: Some(app_id),
                file_size: Some(data.len() as u32),
                raw_file_size: Some(data.len() as u32),
                file_sha: Some(sha.clone()),
                time_stamp: Some(now),
                filename: Some(name.to_string()),
                cell_id: Some(cell_id),
                can_encrypt: Some(false),
                is_shared_file: Some(true),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    let ok = send_blocks(&begin, data).await;
    let commit: Result<CCloudClientCommitFileUploadResponse, _> = conn
        .call(
            "Cloud.ClientCommitFileUpload#1",
            &CCloudClientCommitFileUploadRequest {
                transfer_succeeded: Some(ok.is_ok()),
                appid: Some(app_id),
                file_sha: Some(sha),
                filename: Some(name.to_string()),
            },
        )
        .await;
    match (ok, commit) {
        (Ok(()), Ok(c)) if c.file_committed() => Ok(()),
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e.to_string()),
        _ => Err("Steam didn't commit the uploaded file".into()),
    }
}

const MAX_CLOUD_UNCOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

fn is_valid_cloud_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')) {
        return false;
    }
    let name = match host.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if port.parse::<u16>().ok().is_none_or(|p| p == 0) {
                return false;
            }
            h
        }
        None => host,
    };
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return false;
    }
    name.split('.').all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

fn cloud_https_url(use_https: bool, host: &str, path: &str) -> Result<reqwest::Url, String> {
    if !use_https {
        return Err("Refusing insecure plaintext HTTP Steam Cloud transfer".into());
    }
    if !is_valid_cloud_host(host) {
        return Err("Invalid Steam Cloud host".into());
    }
    if !path.starts_with('/') || path.contains('\\') || path.chars().any(|c| c.is_control()) {
        return Err("Invalid Steam Cloud URL path".into());
    }
    let parsed = reqwest::Url::parse(&format!("https://{host}{path}")).map_err(|e| format!("Invalid Steam Cloud URL: {e}"))?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() || parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err("Invalid Steam Cloud HTTPS URL".into());
    }
    Ok(parsed)
}

fn verify_cloud_download_bytes(r: &CCloudClientFileDownloadResponse, mut data: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>), String> {
    if r.sha_file().len() != 20 {
        return Err("Steam Cloud file is missing a 20-byte SHA-1 checksum".into());
    }
    // Compressed files come as a one-file ZIP.
    if r.file_size() != r.raw_file_size() && data.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).map_err(|e| e.to_string())?;
        let entry = zip.by_index(0).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(entry, MAX_CLOUD_UNCOMPRESSED_BYTES + 1), &mut out).map_err(|e| e.to_string())?;
        if out.len() as u64 > MAX_CLOUD_UNCOMPRESSED_BYTES {
            return Err("Decompressed Steam Cloud file exceeds size limit".into());
        }
        data = out;
    }
    let sha = sha1(&data);
    if sha.as_slice() != r.sha_file() {
        return Err("The downloaded file didn't match Steam's checksum".into());
    }
    Ok((data, sha))
}

/// Upload the file body to wherever Steam said, block by block.
async fn send_blocks(b: &CCloudClientBeginFileUploadResponse, data: &[u8]) -> Result<(), String> {
    send_blocks_if(b, data, &|| true).await
}

async fn send_blocks_if(b: &CCloudClientBeginFileUploadResponse, data: &[u8], valid: &(dyn Fn() -> bool + Sync)) -> Result<(), String> {
    for block in &b.block_requests {
        let url = cloud_https_url(block.use_https(), block.url_host(), block.url_path())?;
        // Steam's EHTTPMethod: 3 POST, 4 PUT.
        let mut req = match block.http_method() {
            3 => http().post(url),
            _ => http().put(url),
        };
        for h in &block.request_headers {
            req = req.header(h.name(), h.value());
        }
        let body = if !block.explicit_body_data().is_empty() {
            block.explicit_body_data().to_vec()
        } else {
            let start = block.block_offset() as usize;
            let end = start.saturating_add(block.block_length() as usize).min(data.len());
            data.get(start..end).ok_or("bad block range")?.to_vec()
        };
        still_allowed(valid)?;
        let resp = req.body(body).send().await.map_err(|e| e.to_string())?;
        if resp.url().scheme() != "https" {
            return Err("Refusing non-HTTPS Steam Cloud upload redirect".into());
        }
        if !resp.status().is_success() {
            return Err(format!("upload answered {}", resp.status()));
        }
    }
    Ok(())
}

fn http() -> &'static reqwest::Client {
    static HTTP: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else if attempt.url().scheme() != "https" {
                    attempt.error("refusing non-HTTPS redirect")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .unwrap_or_default()
    })
}

#[cfg(test)]
mod https_tests {
    use super::*;

    #[test]
    fn cloud_files_are_exclusive_and_uploads_detect_changed_content() {
        let root = tempfile::tempdir().unwrap();
        let a = cloud_temp(root.path()).unwrap();
        let b = cloud_temp(root.path()).unwrap();
        assert_ne!(a.path(), b.path());
        std::fs::write(a.path(), b"one").unwrap();
        let (sha, size) = hash_local(a.path()).unwrap();
        assert_eq!(size, 3);
        assert!(read_for_upload(a.path(), &sha, size).is_ok());
        backup_into(root.path(), "slots/a.sav", a.path()).unwrap();
        std::fs::write(a.path(), b"two").unwrap();
        assert!(read_for_upload(a.path(), &sha, size).is_err());
        backup_into(root.path(), "slots_a.sav", a.path()).unwrap();
        assert!(backup_into(root.path(), "slots/a.sav", a.path()).is_err());
        assert_eq!(std::fs::read(root.path().join("slots/a.sav")).unwrap(), b"one");
        assert_eq!(std::fs::read(root.path().join("slots_a.sav")).unwrap(), b"two");
    }

    #[test]
    fn partial_batch_and_completion_errors_reach_caller() {
        assert_eq!(finish_batch(vec![1], vec![], Ok(())).unwrap(), [1]);
        assert!(finish_batch(vec![1], vec!["missing save".into()], Ok(())).is_err());
        assert!(finish_batch(vec![1], vec![], Err("timeout".into())).is_err());
    }

    #[tokio::test]
    async fn download_caps_announced_and_chunked_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (response, allowed) in [
            ("Content-Length: 4\r\n\r\n", false),
            ("Transfer-Encoding: chunked\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n", false),
            ("Content-Length: 3\r\n\r\nabc", true),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                stream.read(&mut [0; 4096]).await.unwrap();
                stream.write_all(format!("HTTP/1.1 200 OK\r\n{response}").as_bytes()).await.unwrap();
            });
            let response = reqwest::Client::builder().no_proxy().build().unwrap().get(format!("http://{addr}")).send().await.unwrap();
            let result = bounded_body(response, 3).await;
            if allowed {
                assert_eq!(result.unwrap(), b"abc");
            } else {
                assert!(result.unwrap_err().contains("size limit"));
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn send_blocks_refuses_plaintext_http() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hit = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hit_srv = hit.clone();
            let srv = tokio::spawn(async move {
                if let Ok((mut sock, _)) = tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept()).await.unwrap_or(Err(std::io::Error::other("timeout"))) {
                    hit_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                    let _ = tokio::io::AsyncWriteExt::write_all(&mut sock, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
                }
            });

            let resp = CCloudClientBeginFileUploadResponse {
                block_requests: vec![ClientCloudFileUploadBlockDetails {
                    url_host: Some(addr.to_string()),
                    url_path: Some("/upload".into()),
                    use_https: Some(false),
                    http_method: Some(4),
                    explicit_body_data: Some(b"secret-save".to_vec()),
                    request_headers: vec![client_cloud_file_upload_block_details::HttpHeaders {
                        name: Some("Authorization".into()),
                        value: Some("Bearer top-secret".into()),
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            };
            let res = send_blocks(&resp, b"secret-save").await;
            let _ = srv.await;

            assert!(res.is_err(), "send_blocks allowed use_https=false plaintext HTTP upload!");
            assert!(!hit.load(std::sync::atomic::Ordering::SeqCst), "send_blocks leaked Cloud headers over plaintext HTTP!");
        });
    }

    #[test]
    fn cloud_download_requires_https_and_mandatory_20_byte_sha1() {
        assert!(cloud_https_url(true, "steamcloud-usw2.storage.googleapis.com", "/upload/1").is_ok());
        assert!(cloud_https_url(false, "steamcloud-usw2.storage.googleapis.com", "/upload/1").is_err());
        assert!(cloud_https_url(true, "user@evil.com", "/upload/1").is_err());
        assert!(cloud_https_url(true, "evil.com/extra", "/upload/1").is_err());
        assert!(cloud_https_url(true, "steamcloud.local", "relative/path").is_err());

        let body = b"savegame-slot-1".to_vec();
        let good_sha = sha1(&body);

        let empty_sha_resp = CCloudClientFileDownloadResponse {
            file_size: Some(body.len() as u32),
            raw_file_size: Some(body.len() as u32),
            sha_file: Some(Vec::new()),
            use_https: Some(true),
            ..Default::default()
        };
        assert!(verify_cloud_download_bytes(&empty_sha_resp, body.clone()).is_err());

        let short_sha_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(good_sha[..19].to_vec()),
            ..empty_sha_resp.clone()
        };
        assert!(verify_cloud_download_bytes(&short_sha_resp, body.clone()).is_err());

        let mut wrong_sha = good_sha.clone();
        wrong_sha[0] ^= 0xff;
        let mismatch_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(wrong_sha),
            ..empty_sha_resp.clone()
        };
        assert!(verify_cloud_download_bytes(&mismatch_resp, body.clone()).is_err());

        let ok_resp = CCloudClientFileDownloadResponse {
            sha_file: Some(good_sha.clone()),
            ..empty_sha_resp
        };
        let (out_data, out_sha) = verify_cloud_download_bytes(&ok_resp, body.clone()).unwrap();
        assert_eq!(out_data, body);
        assert_eq!(out_sha, good_sha);
    }
}

#[cfg(test)]
mod cloud_policy {
    use super::*;

    #[test]
    fn an_index_ready_for_upload_does_not_resolve_a_conflicting_slot() {
        assert_eq!(decide(Some("index-new"), Some("base"), Some("base")), Plan::Upload);
        assert_eq!(decide(Some("skipped-run"), Some("other-device"), Some("base")), Plan::Conflict);
        let mut report = CloudReport::default();
        report.conflicts.push(CloudConflict { name: "slot".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 });
        assert!(!batch_ready(&report));
        assert_eq!((report.uploaded, report.downloaded), (0, 0));
    }

    #[tokio::test]
    async fn cancelled_upload_and_offline_download_never_report_success() {
        // Closed uses an already disconnected in-memory channel. Neither
        // path below can reach file enumeration, a socket or an account.
        let conn = Connection::closed();
        let t = Target {
            app_id: 7, steam_id: 17, install_dir: PathBuf::new(), steam_root: None,
            config: None, cell_id: 0, prefix_user: None,
        };
        // Use a Cloud-capable title here: this case exercises a real transport
        // failure, not the intentional quiet skip for unsupported titles.
        let t = Target { config: Some(CloudConfig { quota: 1024, max_files: 2,
            root_overrides: vec![], save_files: vec![] }), ..t };
        let denied = || false;
        let files = [("index".to_string(), PathBuf::new(), "unused".to_string(), 0)];
        let error = upload(&conn, &t, &files, &denied).await.unwrap_err();
        assert_eq!(Err(error), still_allowed(&denied));
        let err = delete_if(&conn, &t, &["slot".into()], &denied).await.unwrap_err();
        assert_eq!(err, CANCELLED);
        let blocked = sync_if(&conn, &t, Mode::Sync, &[], &[], &denied).await;
        assert_eq!(blocked.errors, [(String::new(), CANCELLED.to_owned())]);
        let report = sync_if(&conn, &t, Mode::Download, &[], &[], &|| true).await;
        assert!(!report.errors.is_empty() && report.conflicts.is_empty());
        assert!(!batch_ready(&report));
        assert_eq!((report.uploaded, report.downloaded), (0, 0));
    }

    #[tokio::test]
    async fn sync_guarded_blocks_disabled_unsupported_and_official_handoff_without_network_or_conflicts() {
        let conn = Connection::closed();
        let supported = CloudConfig {
            quota: 1024 * 1024,
            max_files: 16,
            save_files: vec![],
            root_overrides: vec![],
        };
        let base_target = Target {
            app_id: 440,
            steam_id: 76561197960265729,
            install_dir: PathBuf::new(),
            steam_root: None,
            config: Some(supported),
            cell_id: 0,
            prefix_user: None,
        };
        let mut guard = ownership::SyncScopeGuard::new(base_target.steam_id, true, []);

        // 1) App without ufs config (None or empty) -> quiet skip, zero network/conflicts/uploads.
        for cfg in [
            None,
            Some(CloudConfig { quota: 0, max_files: 0, save_files: vec![], root_overrides: vec![] }),
        ] {
            let unsupported = Target { config: cfg, ..base_target.clone() };
            let report = sync_guarded(
                &conn, &unsupported, Mode::Sync, &[], &[],
                &mut guard, ownership::SyncAuthority::Aurora, &|| true,
            ).await;
            assert!(report.errors.is_empty() && report.conflicts.is_empty() && report.review.is_none());
            assert_eq!((report.uploaded, report.downloaded), (0, 0));
            // Direct/manual entry points must not bypass the same capability gate.
            let direct = sync_if(&conn, &unsupported, Mode::Upload, &["old-choice".into()], &[], &|| true).await;
            assert!(direct.errors.is_empty() && direct.conflicts.is_empty() && direct.review.is_none());
            assert_eq!((direct.uploaded, direct.downloaded), (0, 0));
        }

        // 2) Global cloud sync disabled -> quiet skip.
        guard.set_global_enabled(false);
        let global_off = sync_guarded(
            &conn, &base_target, Mode::Upload, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(global_off.errors.is_empty() && global_off.conflicts.is_empty());
        assert_eq!((global_off.uploaded, global_off.downloaded), (0, 0));
        guard.set_global_enabled(true);

        // 3) Per-game cloud sync disabled -> quiet skip.
        guard.set_app_disabled(440, true);
        let app_off = sync_guarded(
            &conn, &base_target, Mode::Upload, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(app_off.errors.is_empty() && app_off.conflicts.is_empty());
        assert_eq!((app_off.uploaded, app_off.downloaded), (0, 0));
        guard.set_app_disabled(440, false);

        // 4) Official Steam handoff owns the session -> quiet skip.
        guard.begin_official_handoff(440);
        let handoff = sync_guarded(
            &conn, &base_target, Mode::Sync, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(handoff.errors.is_empty() && handoff.conflicts.is_empty());
        assert_eq!((handoff.uploaded, handoff.downloaded), (0, 0));
        guard.end_official_handoff(440);

        // 5) Once allowed, sync_guarded enters sync_if (hits closed conn) and releases its lease.
        let allowed = sync_guarded(
            &conn, &base_target, Mode::Download, &[], &[],
            &mut guard, ownership::SyncAuthority::Aurora, &|| true,
        ).await;
        assert!(!allowed.errors.is_empty());
        assert_eq!(guard.current_owner(440), None);
    }

    #[tokio::test]
    async fn s4_3_g01c_06_failed_staging_after_disconnect_does_not_wedge_post_reconnect_cloud_download() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_143;
        let steam_id = 76561197960265729;
        let slot_path = game.join("saves/slot.sav");
        let local_v1 = b"local-save-v1";
        let cloud_v1 = b"cloud-save-v1";
        let local_v2 = b"local-save-v2-after-offline-play";
        let cloud_v2 = b"cloud-save-v2-from-other-device";
        std::fs::write(&slot_path, local_v1).unwrap();

        let raw_name = "%GameInstall%saves/slot.sav".to_string();
        let cloud_v1_sha = hex(&sha1(cloud_v1));
        let cloud_v2_sha = hex(&sha1(cloud_v2));

        // Seed remote index with cloud_v1 WITHOUT writing its blob so staging fails (simulating
        // a network drop after pre-overwrite backup creation, before any save is overwritten).
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: raw_name.clone(),
                sha: cloud_v1_sha,
                time: 1_767_225_600,
                size: cloud_v1.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let _ = std::fs::remove_file(snapshot_path(&t));
        let backup_base = backups_dir(app_id);
        let _ = std::fs::remove_dir_all(&backup_base);
        let journal_path = backup_base.join(format!("retry-download-{steam_id}.json"));

        // 1) Initial Check sees conflict, publishes review receipt.
        let claim = Ok(crate::offline::Claim::Absent);
        let mut check1_review = Review::new(&t, None, None);
        let mut check1 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut check1_review, &claim, false,
        ).await;
        let pub1 = check1_review.publish(&mut check1).expect("conflict check should publish");
        assert_eq!(check1.conflicts.len(), 1);

        // 2) KeepCloud fails during remote fetch (missing blob = simulated network drop).
        //    Local save stays untouched and no uncommitted retry journal wedges future reconnects.
        let mut sync1_review = Review::new(&t, Some(pub1), check1.review.as_ref());
        let sync1 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, &[], std::slice::from_ref(&raw_name), &|| true,
            &mut sync1_review, &claim, false,
        ).await;
        assert!(!sync1.errors.is_empty());
        assert_eq!(sync1.downloaded, 0);
        assert_eq!(std::fs::read(&slot_path).unwrap(), local_v1);
        assert!(!journal_path.exists(), "failed staging must not persist an uncommitted retry journal");

        // 3) Before reconnect, both local save and cloud save advance to v2.
        std::fs::write(&slot_path, local_v2).unwrap();
        let blobs_dir = mock_app_dir(&mock_root, app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_v2_sha), cloud_v2).unwrap();
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: raw_name.clone(),
                sha: cloud_v2_sha,
                time: 1_767_225_900,
                size: cloud_v2.len() as u64,
            }],
        )
        .unwrap();

        // 4) After reconnect: fresh Check fetches updated changelist and detects v2 conflict.
        let mut check2_review = Review::new(&t, None, None);
        let mut check2 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Check, &[], &[], &|| true, &mut check2_review, &claim, false,
        ).await;
        let pub2 = check2_review.publish(&mut check2).expect("post-reconnect check should publish");
        assert!(check2.errors.is_empty());
        assert_eq!(check2.conflicts.len(), 1);
        assert_eq!(check2.conflicts[0].local_size, local_v2.len() as u64);
        assert_eq!(check2.conflicts[0].cloud_size, cloud_v2.len() as u64);

        // 5) Confirming KeepCloud after reconnect succeeds cleanly with atomic backup of local_v2.
        let mut sync2_review = Review::new(&t, Some(pub2), check2.review.as_ref());
        let sync2 = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t, Mode::Sync, &[], std::slice::from_ref(&raw_name), &|| true,
            &mut sync2_review, &claim, false,
        ).await;
        assert!(sync2.errors.is_empty(), "post-reconnect sync wedged: {:?}", sync2.errors);
        assert!(!sync2.review_changed);
        assert_eq!(sync2.downloaded, 1);
        assert_eq!(std::fs::read(&slot_path).unwrap(), cloud_v2);
        assert!(!journal_path.exists());

        // Latest rollback backup restores local_v2 cleanly.
        let latest = latest_backup(app_id, steam_id).expect("latest pre-overwrite backup");
        assert_eq!(restore_from_backup(&latest).unwrap().restored_files, 1);
        assert_eq!(std::fs::read(&slot_path).unwrap(), local_v2);

        let _ = std::fs::remove_file(snapshot_path(&t));
        let _ = std::fs::remove_dir_all(&backup_base);
    }

    #[test]
    fn s4_3_g01c_06_runtime_view_disconnect_and_reconnect_refresh_online_and_pending_queue() {
        use crate::{Event, Link, State};
        use std::sync::{Arc, Mutex};

        let cell = Arc::new(Mutex::new(CloudRuntimeSummary { owner: 77, ..Default::default() }));
        let view = CloudRuntimeView(Arc::downgrade(&cell));
        let mut st = State::default();

        let mut emit = |ev: Event| {
            view.observe(&st, &ev);
            st.apply(&ev);
        };

        emit(Event::LoggedIn { steam_id: 77, account: "standalone".into() });
        emit(Event::Link(Link::Online));
        emit(Event::CloudSyncing { app_id: 440 });
        assert!(view.snapshot().unwrap().active.contains(&440));

        // Disconnect clears active syncs and marks runtime offline.
        emit(Event::CloudReport {
            report: CloudReport {
                app_id: 440,
                finished: 100,
                errors: vec![(String::new(), "Steam Cloud sync was interrupted.".into())],
                ..Default::default()
            },
            held_launch: None,
        });
        emit(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        let down = view.snapshot().unwrap();
        assert!(!down.online && down.active.is_empty() && down.conflicts.is_empty());

        // Reconnect emits Link::Online -> LoggedIn -> CloudPending + CloudPendingOwned.
        emit(Event::Link(Link::Online));
        emit(Event::LoggedIn { steam_id: 77, account: "standalone".into() });
        emit(Event::CloudPending(vec![440]));
        emit(Event::CloudPendingOwned { owner: 77, apps: vec![440] });
        let back = view.snapshot().unwrap();
        assert!(back.online);
        assert_eq!(back.pending.unwrap(), [440].into_iter().collect());

        // Subsequent sync after reconnect completes and updates last_transfer cleanly.
        emit(Event::CloudSyncing { app_id: 440 });
        emit(Event::CloudReport {
            report: CloudReport { app_id: 440, finished: 200, uploaded: 1, ..Default::default() },
            held_launch: None,
        });
        let done = view.snapshot().unwrap();
        assert!(done.online && done.active.is_empty());
        assert_eq!(done.last_transfer, Some((440, 200)));
        assert_eq!(done.last, Some((440, 200, CloudRunResult::Transferred)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_batch_waits_for_all_files_and_permission() {
        let mut report = CloudReport::default();
        assert!(batch_ready(&report));
        assert!(still_allowed(&|| false).is_err());
        report.errors.push(("index".into(), "read failed".into()));
        assert!(!batch_ready(&report));
        report.errors.clear();
        report.conflicts.push(CloudConflict { name: "slot".into(), local_time: 1, cloud_time: 2, local_size: 3, cloud_size: 4 });
        assert!(!batch_ready(&report));
    }

    #[test]
    fn stopped_sync_reports_cancellation_once_without_masking_a_file_error() {
        let mut report = CloudReport::default();
        assert!(!revoked(&mut report, &|| true));
        assert!(revoked(&mut report, &|| false));
        assert!(revoked(&mut report, &|| false));
        assert_eq!(report.errors, [(String::new(), CANCELLED.to_owned())]);
        assert!(!batch_ready(&report));
        report.errors = vec![("slot".into(), "changed".into())];
        assert!(revoked(&mut report, &|| false));
        assert_eq!(report.errors, [("slot".to_owned(), "changed".to_owned())]);
    }

    #[test]
    fn upload_cannot_outgrow_the_scanned_slot() {
        let mut growing = std::io::Cursor::new([1_u8; 64]);
        assert!(upload_bytes(&mut growing, 3).is_err());
        assert_eq!(growing.position(), 4);
        assert!(upload_bytes(&b"ab"[..], 3).is_err());
        assert_eq!(upload_bytes(&b"abc"[..], 3).unwrap(), b"abc");
        assert_eq!(upload_bytes(&mut growing, u64::from(u32::MAX) + 1).unwrap_err(), UPLOAD_SIZE_ERROR);
        assert_eq!(growing.position(), 4);
    }

    #[test]
    fn colliding_destinations_stop_before_the_first_replacement() {
        let entry = Path::new("saves/index");
        let slot = Path::new("saves/slot");
        assert!(!separate_destinations([entry, slot, slot].into_iter(), std::iter::empty()));
        assert!(!separate_destinations([entry, slot].into_iter(), [slot].into_iter()));
        assert!(separate_destinations([entry].into_iter(), [slot].into_iter()));
    }

    #[test]
    fn prelaunch_pull_rejects_file_directory_collisions_in_either_order() {
        let file = Path::new("saves/slot");
        let child = Path::new("saves/slot/chapter/current.sav");
        let sibling = Path::new("saves/slot-extra/current.sav");
        for [a, b] in [[file, child], [child, file]] {
            assert!(!separate_destinations([a, b].into_iter(), std::iter::empty()));
            assert!(!separate_destinations([a].into_iter(), [b].into_iter()));
        }
        assert!(separate_destinations([file, sibling].into_iter(), std::iter::empty()));
        assert!(separate_destinations([sibling].into_iter(), [child].into_iter()));
    }

    #[test]
    fn later_invalid_slot_blocks_index_before_any_download() {
        let index = RemoteFile { raw: "index".into(), sha: "a".repeat(40), time: 3, size: 4 };
        let mut slot = RemoteFile { raw: "slot".into(), sha: String::new(), time: 4, size: 8 };
        let plan = |slot: &RemoteFile| download_issue([("index", &index), ("slot", slot)]);
        assert_eq!(plan(&slot).unwrap().0, "slot");
        slot.sha = "b".repeat(40);
        slot.size = MAX_CLOUD_UNCOMPRESSED_BYTES + 1;
        assert_eq!(plan(&slot).unwrap().0, "slot");
        slot.size = MAX_CLOUD_UNCOMPRESSED_BYTES;
        assert!(plan(&slot).is_none());
    }

    #[test]
    fn deleted_documents_slot_cannot_return_under_an_api_alias() {
        let path = Path::new("remote/slot");
        let api = "slot";
        let rule = "%SteamCloudDocuments%slot";
        let local = BTreeMap::from([(rule.into(), path.to_owned()), (api.into(), path.to_owned())]);
        for (deleted, missing) in [(api, rule), (rule, api)] {
            assert!(documents_twin(missing, path, &local, |k| k == deleted));
            assert!(!documents_twin(deleted, path, &local, |k| k == deleted));
            assert!(!documents_twin(missing, path, &local, |_| true));
        }
    }

    #[test]
    fn known_documents_slot_does_not_need_a_second_api_entry() {
        let path = Path::new("remote/slot");
        let api = "slot";
        let rule = "%SteamCloudDocuments%slot";
        let local = BTreeMap::from([(rule.into(), path.to_owned()), (api.into(), path.to_owned())]);
        let mut remote: HashMap<String, RemoteFile> = HashMap::new();
        for (known, missing) in [(rule, api), (api, rule)] {
            remote.clear();
            remote.insert(known.into(), RemoteFile { raw: known.into(), sha: "a".repeat(40), time: 5, size: 1 });
            assert!(documents_twin(missing, path, &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(known, path, &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(missing, Path::new("remote/Slot"), &local, |k| remote.contains_key(k)));
            assert!(!documents_twin(missing, path, &BTreeMap::new(), |k| remote.contains_key(k)));
        }
    }

    #[test]
    fn equal_sha_aliases_select_the_same_raw_target_in_any_order() {
        let canonical = "save/slot";
        let first = "save//slot";
        let second = r"save\slot";
        let file = |raw: &str, sha: &str| RemoteFile {
            raw: raw.into(), sha: sha.repeat(40), time: 3, size: 4,
        };
        for names in [
            vec![first, second], vec![second, first],
            vec![canonical, second, first], vec![first, canonical, second], vec![second, first, canonical],
        ] {
            let mut files = HashMap::new();
            for &name in &names {
                insert_remote(&mut files, clean_name(name), file(name, "a")).unwrap();
            }
            assert_eq!(files.len(), 1);
            let expected = if names.contains(&canonical) { canonical } else { first };
            assert_eq!(upload_name(canonical, files.get(canonical)), expected);
            assert_eq!(insert_remote(&mut files, clean_name(second), file(second, "b")), Err(ownership::PAUSED));
        }
    }

    #[test]
    fn ordinary_upload_updates_the_existing_legacy_slot() {
        let old = RemoteFile { raw: "save//slot".into(), sha: "base".into(), time: 3, size: 4 };
        let key = clean_name(&old.raw);
        assert_eq!(decide(Some("new"), Some(&old.sha), Some("base")), Plan::Upload);
        let mut files = BTreeMap::from([(old.raw.clone(), "base")]);
        files.insert(upload_name(&key, Some(&old)), "new");
        assert_eq!(files.len(), 1);
        assert_eq!(files[&old.raw], "new");
        assert_eq!(upload_name(&key, None), "save/slot");
    }

    #[test]
    fn canonical_root_does_not_fold_linux_slot_names() {
        let on_disk = format!("%{}%Saves/Slot1", canonical_root("GameInstall"));
        assert_eq!(clean_name("%gameinstall%Saves/Slot1"), on_disk);
        assert_ne!(clean_name("%GAMEINSTALL%Saves/slot1"), on_disk);
        assert_eq!(clean_name("%Unknown%Path"), "%Unknown%Path");
        assert_eq!(clean_name("folder/%gameinstall%Save"), "folder/%gameinstall%Save");
    }

    #[test]
    fn windows_cloud_keys_match_the_local_scan_without_renaming_the_remote() {
        let old = RemoteFile { raw: r"save\slot".into(), sha: "base".into(), time: 3, size: 4 };
        let local = "save/slot";
        let remote = BTreeMap::from([(clean_name(&old.raw), old)]);
        assert_eq!(decide(Some("base"), remote.get(local).map(|r| r.sha.as_str()), None), Plan::Same);
        assert_eq!(upload_name(local, remote.get(local)), r"save\slot");
        assert!(safe_rel_segments(&clean_name(r"save\..\other")).is_none());
        assert!(safe_rel_segments(&clean_name(r"\\share\slot")).is_none());
    }

    #[test]
    fn old_double_slash_names_match() {
        assert_eq!(clean_name("%WinAppDataLocal%KnightsEnd/Saved/SaveGames//Save02.sav"), "%WinAppDataLocal%KnightsEnd/Saved/SaveGames/Save02.sav");
        assert_eq!(clean_name("profile.dat"), "profile.dat");
        assert_eq!(clean_name("a///b"), "a/b");
    }

    #[test]
    fn interrupted_upload_requires_a_new_scan_after_remount() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let lost = AtomicBool::new(false);
        let valid = AtomicBool::new(true);
        let authorized = || valid.load(Relaxed);
        assert!(upload_allowed(&lost, authorized, || true));
        assert!(!upload_allowed(&lost, authorized, || false));
        assert!(!upload_allowed(&lost, authorized, || panic!("old batch resumed")));
        let fresh = AtomicBool::new(false);
        assert!(upload_allowed(&fresh, authorized, || true));
        assert!(!upload_allowed(&fresh, authorized, || {
            valid.store(false, Relaxed);
            true
        }));
        assert!(!fresh.load(Relaxed));
    }

    #[test]
    fn storage_loss_is_not_a_first_run() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("installed");
        let t = Target {
            app_id: 7, steam_id: 17, install_dir: game.clone(),
            steam_root: Some(root.path().to_owned()), config: None, cell_id: 0, prefix_user: None,
        };
        assert!(Storage::capture(&t).is_err());
        std::fs::create_dir(&game).unwrap();
        let storage = Storage::capture(&t).unwrap();
        assert!(t.scan_local().unwrap().is_empty());
        assert!(!t.remote_dir().exists());
        std::fs::rename(&game, root.path().join("retired")).unwrap();
        assert!(storage.verify().is_err());
        #[cfg(unix)]
        {
            std::fs::create_dir(&game).unwrap();
            assert!(storage.verify().is_err());
        }
    }

    #[test]
    fn incomplete_folders_are_not_empty_results() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("not-created");
        assert!(walk(&missing, true, true).unwrap().is_empty());
        assert!(walk(&missing, true, false).is_err());
        std::fs::write(&missing, b"occupied").unwrap();
        assert!(walk(&missing, true, true).is_err());
        assert!(scan_folder(root.path(), "not-created/sub").is_err());
    }

    #[test]
    fn cloud_scans_exclude_aborted_transfers_and_invalid_folders() {
        let root = tempfile::tempdir().unwrap();
        let t = Target {
            app_id: 10, steam_id: 1, cell_id: 0, prefix_user: None,
            steam_root: Some(root.path().join("steam")),
            install_dir: root.path().join("game"),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10,
                save_files: ["bad/../dir", "slots/{Steam3AccountID}"].map(|path| model::SaveRule {
                    root: "GameInstall".into(), path: path.into(), pattern: "*".into(), recursive: true, platforms: vec![],
                }).to_vec(),
                root_overrides: vec![],
            }),
        };
        let api = t.remote_dir();
        let slots = t.install_dir.join("slots/1");
        let wrong = t.install_dir.join("bad/dir");
        for dir in [&api, &slots, &wrong] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("ok.sav"), b"save").unwrap();
            std::fs::write(dir.join(".aurora-leftover.sircloud"), b"partial").unwrap();
        }
        let files = t.scan_local().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files["ok.sav"], api.join("ok.sav"));
        assert_eq!(files["%GameInstall%slots/{Steam3AccountID}/ok.sav"], slots.join("ok.sav"));
        for (key, path) in files {
            assert_eq!(t.local_path(&key).as_ref(), Some(&path));
        }
    }

    #[cfg(unix)]
    #[test]
    fn cloud_scan_does_not_walk_through_a_link_to_a_nested_save_folder() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("other/slots");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("a.sav"), b"unrelated").unwrap();
        std::os::unix::fs::symlink(root.path().join("other"), root.path().join("linked")).unwrap();
        let t = Target {
            app_id: 10, steam_id: 1, cell_id: 0, prefix_user: None,
            steam_root: Some(root.path().join("steam")), install_dir: root.path().to_owned(),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(), path: "linked/slots".into(), pattern: "*".into(), recursive: false, platforms: vec![],
                }],
                root_overrides: vec![],
            }),
        };
        assert!(t.scan_local().unwrap().is_empty());
    }

    #[test]
    fn rule_folders_have_single_slashes() {
        assert_eq!(rule_dir(r"KnightsEnd\Saved\SaveGames\"), "KnightsEnd/Saved/SaveGames");
        assert_eq!(rule_dir("/Saves/"), "Saves");
        assert_eq!(rule_dir(""), "");
    }

    #[test]
    fn deleted_slot_without_snapshot_requires_review() {
        let plan = decide(Some("local"), None, None);
        for mode in [Mode::Check, Mode::Download, Mode::Sync, Mode::Upload] {
            assert!(needs_upload_review(mode, plan, false, true));
            assert!(needs_upload_review(mode, plan, true, false));
            assert!(!needs_upload_review(mode, plan, false, false));
        }
        assert_eq!(decide(Some("local"), None, Some("old")), Plan::Skip);
    }

    #[tokio::test]
    async fn download_install_boundary_preserves_later_local_edits_and_rejects_damaged_backup() {
        let temp = tempfile::tempdir().unwrap();
        let t = Target {
            app_id: 12, steam_id: 17, cell_id: 0, prefix_user: None,
            steam_root: Some(temp.path().join("steam")), install_dir: temp.path().join("game"),
            config: Some(CloudConfig {
                quota: 1000, max_files: 10, root_overrides: vec![],
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(),
                    recursive: false, platforms: vec![],
                }],
            }),
        };
        std::fs::create_dir_all(t.steam_root.as_ref().unwrap()).unwrap();
        std::fs::create_dir_all(t.install_dir.join("saves")).unwrap();
        let name = "%GameInstall%saves/slot.sav";
        let dst = t.local_path(name).unwrap();
        std::fs::write(&dst, b"local").unwrap();
        let expected = hash_local(&dst).unwrap().0;
        let store = Storage::capture(&t).unwrap();
        let rec = std::sync::Arc::new(review::create_atomic_backup(&temp.path().join("bk"),
            t.steam_id, t.app_id, 1, [(name, dst.as_path())]).unwrap().unwrap());
        let payload = rec.backup_dir.join(&rec.entries[0].backup_rel_path);
        let remote = RemoteFile { raw: name.into(), sha: hex(&sha1(b"cloud")), size: 5, time: 0 };
        let stage = || stage_download(&t, &dst, name, b"cloud", 0, &|| true, &store).unwrap();
        let tmp = stage();
        let staging_path = tmp.to_path_buf();
        let timeout = std::io::ErrorKind::TimedOut;
        let failed = stage_all([std::future::ready(Ok(tmp)), std::future::ready(Err(timeout))]).await;
        assert!(matches!(failed, Err(e) if e == timeout));
        assert!(!staging_path.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"local");
        rec.verify().unwrap();
        std::fs::write(&payload, b"fault").unwrap();
        assert!(install_download(&t, &dst, &remote, Some(&expected), Some(&rec), stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"local");
        std::fs::write(&payload, b"local").unwrap();
        std::fs::write(&dst, b"later").unwrap();
        assert!(install_download(&t, &dst, &remote, Some(&expected), Some(&rec), stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"later");
        // A path first seen as absent may not overwrite a file created while fetching.
        assert!(install_download(&t, &dst, &remote, None, None, stage(), &|| true, &store).await.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"later");
    }

    #[tokio::test]
    async fn later_timeout_or_disconnect_discards_staging_without_a_single_publication() {
        use std::{cell::Cell, io::ErrorKind};
        // No transport, real paths or clock. The drop probe stands in for a TempPath.
        struct Staged<'a>(usize, &'a Cell<usize>);
        impl Drop for Staged<'_> {
            fn drop(&mut self) { self.1.set(self.1.get() + 1); }
        }
        for failure in [Some(ErrorKind::TimedOut), Some(ErrorKind::NotConnected), None] {
            let polled = Cell::new(0);
            let dropped = Cell::new(0);
            let result = stage_all((0..3).map(|i| {
                let (polled, dropped) = (&polled, &dropped);
                async move {
                    polled.set(polled.get() + 1);
                    if i == 1 && let Some(e) = failure { return Err(e); }
                    Ok(Staged(i, dropped))
                }
            })).await;
            let mut published = Vec::new();
            match result {
                Err(e) => {
                    assert_eq!(Some(e), failure);
                    assert_eq!((polled.get(), dropped.get()), (2, 1));
                }
                Ok(all) => {
                    assert_eq!(failure, None);
                    for slot in all { published.push(slot.0); }
                }
            }
            if failure.is_some() { assert!(published.is_empty()); }
            else { assert_eq!(published, [0, 1, 2]); assert_eq!(dropped.get(), 3); }
        }
    }

    #[test]
    fn reconnect_compares_content_even_when_all_three_versions_have_equal_length() {
        let original = b"slot:000";
        let offline_local = b"slot:001";
        let other_machine = b"slot:002";
        assert_eq!(original.len(), offline_local.len());
        assert_eq!(original.len(), other_machine.len());
        let original = hex(&sha1(original));
        let local = hex(&sha1(offline_local));
        let remote = hex(&sha1(other_machine));
        assert_eq!(decide(Some(&local), Some(&original), Some(&original)), Plan::Upload);
        assert_eq!(decide(Some(&original), Some(&remote), Some(&original)), Plan::Download);
        assert_eq!(decide(Some(&local), Some(&remote), Some(&original)), Plan::Conflict);
        assert_eq!(decide(Some(&local), Some(&local), Some(&original)), Plan::Same);
    }

    #[test]
    fn incomplete_batch_is_an_error_even_if_connection_returned() {
        for (expected, done, ok) in [(2, 0, false), (2, 1, false), (2, 2, true), (1, 2, false)] {
            let mut errors = Vec::new();
            require_complete_batch(expected, done, &mut errors);
            assert_eq!(finish_batch(vec![(); done], errors, Ok(())).is_ok(), ok);
        }
    }

    #[test]
    fn snapshot_migrates_only_full_matching_identity_and_retains_damaged_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let target = |owner, app| Target { app_id: app, steam_id: owner, install_dir: tmp.path().to_owned(),
            steam_root: None, prefix_user: None, config: None, cell_id: 0 };
        let a = target((1u64 << 32) + 7, 42);
        let b = target((2u64 << 32) + 7, 42);
        let old_path = tmp.path().join("7/42.json");
        let mut snap = Snapshot::default();
        snap.record(&a, "slot".into(), "a".repeat(40));
        std::fs::create_dir_all(old_path.parent().unwrap()).unwrap();
        std::fs::write(&old_path, serde_json::to_vec(&snap).unwrap()).unwrap();
        assert_eq!(load_snapshot_at(tmp.path(), &a).unwrap().verified(&a, "slot"), Some("a".repeat(40)));
        assert!(load_snapshot_at(tmp.path(), &b).unwrap().files.is_empty());
        let new_path = scoped_snapshot_path(tmp.path(), &b);
        assert_ne!(scoped_snapshot_path(tmp.path(), &a), new_path);
        std::fs::create_dir_all(new_path.parent().unwrap()).unwrap();
        std::fs::write(&new_path, b"{").unwrap();
        assert!(load_snapshot_at(tmp.path(), &b).is_err(), "a corrupt record is not a first sync");
        assert_eq!(std::fs::read(&new_path).unwrap(), b"{");
        std::fs::write(&new_path, serde_json::to_vec(&snap).unwrap()).unwrap();
        assert!(load_snapshot_at(tmp.path(), &b).is_err(), "moved full-owner record");
        assert!(load_snapshot_at(tmp.path(), &target(a.steam_id, 43)).unwrap().files.is_empty());
    }

    #[test]
    fn reconnect_reconciles_an_offline_edit_and_a_lost_batch_ack_from_fresh_bytes() {
        let root = tempfile::tempdir().unwrap();
        let slot = root.path().join("slot.sav");
        std::fs::write(&slot, b"before").unwrap();
        let (base, _) = hash_local(&slot).unwrap();
        std::fs::write(&slot, b"offline progress").unwrap();
        let (changed, _) = hash_local(&slot).unwrap();
        let mut submissions = 0;
        let mut remote = base.clone();
        // A disconnect before submission leaves the old remote so replay sends once.
        // A disconnect after submission but before the ACK leaves the new remote.
        for _ in 0..2 {
            let (local, _) = hash_local(&slot).unwrap();
            match decide(Some(&local), Some(&remote), Some(&base)) {
                Plan::Upload => { submissions += 1; remote = local; }
                Plan::Same => {}
                unexpected => panic!("unexpected replay plan {unexpected:?}"),
            }
        }
        assert_eq!(submissions, 1);
        assert_eq!(remote, changed);
        assert_eq!(decide(Some(&changed), Some("another-version"), Some(&base)), Plan::Conflict);
        assert_eq!(std::fs::read(&slot).unwrap(), b"offline progress");
    }

    #[test]
    fn control_metadata_is_never_a_wildcard_save_or_restore_target() {
        let root = tempfile::tempdir().unwrap();
        let control = root.path().join("RemoteCache.VDF");
        let slot = root.path().join("slot.sav");
        std::fs::write(&control, b"synthetic control sentinel").unwrap();
        std::fs::write(&slot, b"synthetic save").unwrap();
        assert_eq!(walk(root.path(), true, false).unwrap(), vec![slot]);
        assert!(safe_rel_segments("child/REMOTECACHE.VDF").is_none());
        assert_eq!(std::fs::read(&control).unwrap(), b"synthetic control sentinel");
    }

    #[test]
    fn decides_like_steam() {
        // Never synced: missing locally -> download; only local -> upload.
        assert_eq!(decide(None, Some("a"), None), Plan::Download);
        assert_eq!(decide(Some("a"), None, None), Plan::Upload);
        // Changed only in the cloud / only here.
        assert_eq!(decide(Some("a"), Some("b"), Some("a")), Plan::Download);
        assert_eq!(decide(Some("b"), Some("a"), Some("a")), Plan::Upload);
        // Changed in both, or no record: ask.
        assert_eq!(decide(Some("b"), Some("c"), Some("a")), Plan::Conflict);
        assert_eq!(decide(Some("b"), Some("c"), None), Plan::Conflict);
        assert_eq!(decide(Some("a"), Some("a"), None), Plan::Same);
    }

    #[test]
    fn matches_patterns_and_paths() {
        assert!(glob("*.sav", "slot1.SAV"));
        assert!(glob("save?.dat", "save3.dat"));
        assert!(!glob("*.sav", "slot1.bak"));
        let cfg = CloudConfig {
            quota: 1000,
            max_files: 10,
            save_files: vec![model::SaveRule { root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] }],
            root_overrides: vec![],
        };
        let t = Target { app_id: 10, steam_id: 76561197960265729, install_dir: PathBuf::from("C:/Games/X"), steam_root: Some(PathBuf::from("C:/Steam")), config: Some(cfg), cell_id: 0, prefix_user: None };
        assert_eq!(t.local_path("%GameInstall%saves/a.sav").unwrap(), PathBuf::from("C:/Games/X").join("saves").join("a.sav"));
        assert_eq!(t.local_path("profile.dat").unwrap(), PathBuf::from("C:/Steam/userdata/1/10/remote/profile.dat"));
        assert_eq!(t.expand("{Steam3AccountID}/x"), "1/x");
    }

    #[test]
    fn enforces_save_rules_and_rejects_traversal() {
        let base_target = |config| Target {
            app_id: 10,
            steam_id: 76561197960265729, // account = 1
            install_dir: PathBuf::from("/tmp/sir-cloud-game"),
            steam_root: Some(PathBuf::from("/tmp/sir-cloud-steam")),
            config,
            cell_id: 0,
            prefix_user: None,
        };

        // No config or empty save_files: reject all %Root% prefixes, allow plain remote_dir files.
        let t_none = base_target(None);
        assert!(t_none.local_path("%GameInstall%version.dll").is_none());
        assert!(t_none.local_path("profile.dat").is_some());
        assert!(t_none.local_path("../escape.dat").is_none());
        assert!(t_none.local_path("").is_none());

        let t_empty = base_target(Some(CloudConfig { quota: 1000, max_files: 10, save_files: vec![], root_overrides: vec![] }));
        assert!(t_empty.local_path("%GameInstall%saves/a.sav").is_none());

        // Configured rules: enforce canonical root, rule_dir prefix, recursive flag, and glob pattern.
        let cfg = CloudConfig {
            quota: 1000,
            max_files: 10,
            save_files: vec![
                model::SaveRule { root: "GameInstall".into(), path: "Saves/{Steam3AccountID}".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] },
                model::SaveRule { root: "GameInstall".into(), path: "Profiles".into(), pattern: "*.cfg".into(), recursive: true, platforms: vec![] },
            ],
            root_overrides: vec![],
        };
        let t_ruled = base_target(Some(cfg));
        assert_eq!(
            t_ruled.local_path("%GameInstall%Saves/1/slot1.sav").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Saves/1/slot1.sav")
        );
        assert_eq!(
            t_ruled.local_path("%GameInstall%Saves/{Steam3AccountID}/slot1.sav").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Saves/1/slot1.sav")
        );
        assert_eq!(
            t_ruled.local_path("%GameInstall%Profiles/deep/sub/user.cfg").unwrap(),
            PathBuf::from("/tmp/sir-cloud-game/Profiles/deep/sub/user.cfg")
        );
        assert!(t_ruled.local_path("%GameInstall%version.dll").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/evil.dll").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/sub/slot1.sav").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/2/slot1.sav").is_none());
        assert!(t_ruled.local_path("%GameInstall%Saves/1/../slot1.sav").is_none());
        assert!(t_ruled.local_path("%LinuxHome%.bashrc").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gates_windows_and_mac_roots_unless_proton_prefix_is_set() {
        let mut t = Target {
            app_id: 10,
            steam_id: 76561197960265729,
            install_dir: PathBuf::from("/tmp/sir-cloud-game"),
            steam_root: Some(PathBuf::from("/tmp/sir-cloud-steam")),
            config: None,
            cell_id: 0,
            prefix_user: None,
        };
        assert!(t.root_dir("WinAppDataRoaming").is_none());
        assert!(t.root_dir("WinMyDocuments").is_none());
        assert!(t.root_dir("MacAppSupport").is_none());
        assert!(t.root_dir("LinuxXdgConfigHome").is_some());

        t.prefix_user = Some(PathBuf::from("/tmp/pfx/drive_c/users/steamuser"));
        assert_eq!(
            t.root_dir("WinAppDataRoaming").unwrap(),
            PathBuf::from("/tmp/pfx/drive_c/users/steamuser/AppData/Roaming")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_intermediate_symlinks_under_save_root() {
        let root = std::env::temp_dir().join(format!("sir-cloud-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("game");
        let outside = root.join("outside");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, game.join("saves")).unwrap();

        let t = Target {
            app_id: 10,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(root.join("steam")),
            config: Some(CloudConfig {
                quota: 1000,
                max_files: 10,
                save_files: vec![model::SaveRule { root: "GameInstall".into(), path: "saves".into(), pattern: "*.sav".into(), recursive: false, platforms: vec![] }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        assert!(t.local_path("%GameInstall%saves/slot1.sav").is_none());
        assert!(prepare_parent_under_root(&t.install_dir, &["saves".into(), "slot1.sav".into()]).is_err());
        let sym_file = outside.join("real.txt");
        std::fs::write(&sym_file, b"secret").unwrap();
        std::os::unix::fs::symlink(&sym_file, t.install_dir.join("link.sav")).unwrap();
        assert!(review::create_atomic_backup(&root.join("backups"), t.steam_id, t.app_id, 1,
            [("link.sav", t.install_dir.join("link.sav").as_path())]).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cloud_batch_missing_reviewed_target_aborts_before_copying_any_slot() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("backups");
        let index = root.path().join("index");
        let slot = root.path().join("slot");
        std::fs::write(&index, b"index").unwrap();
        std::fs::write(&slot, b"slot").unwrap();
        let index_sha = hash_local(&index).unwrap().0;
        let slot_sha = hash_local(&slot).unwrap().0;
        let targets = [
            ("index", index.as_path(), index_sha.as_str()),
            ("slot", slot.as_path(), slot_sha.as_str()),
        ];
        std::fs::rename(&slot, root.path().join("offline")).unwrap();
        assert!(backup_files_before_overwrite(&base, 1, targets).is_err());
        assert!(backup_files_before_overwrite(&base, 1, [targets[1]]).is_err());
        assert!(!base.exists());
        assert_eq!(std::fs::read(&index).unwrap(), b"index");
    }

    #[test]
    fn cloud_batch_equal_length_change_stops_copy_and_preserves_previous_backup() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("backups");
        let index = root.path().join("index");
        let slot = root.path().join("slot");
        let last = root.path().join("last");
        std::fs::write(&index, b"index").unwrap();
        std::fs::write(&slot, b"first").unwrap();
        std::fs::write(&last, b"last").unwrap();
        let index_sha = hash_local(&index).unwrap().0;
        let slot_sha = hash_local(&slot).unwrap().0;
        let last_sha = hash_local(&last).unwrap().0;
        let targets = [
            ("index", index.as_path(), index_sha.as_str()),
            ("saves//slot", slot.as_path(), slot_sha.as_str()),
            ("last", last.as_path(), last_sha.as_str()),
        ];
        let backup = || backup_files_before_overwrite(&base, 1, targets);
        let original = backup().unwrap().unwrap();
        std::fs::write(&slot, b"other").unwrap();
        assert!(backup().is_err());
        let partial = base.join(format!("rollback-{}-1", format_rollback_timestamp(1)));
        assert_eq!(std::fs::read(partial.join("index")).unwrap(), b"index");
        assert_eq!(std::fs::read(partial.join("saves/slot")).unwrap(), b"other");
        assert!(!partial.join("last").exists());
        assert_eq!(std::fs::read(&slot).unwrap(), b"other");
        std::fs::write(&slot, b"first").unwrap();
        let retry = backup().unwrap().unwrap();
        assert_ne!(original, retry);
        assert_eq!(std::fs::read(original.join("saves/slot")).unwrap(), b"first");
        assert_eq!(std::fs::read(retry.join("saves/slot")).unwrap(), b"first");
        assert_eq!(std::fs::read(retry.join("last")).unwrap(), b"last");
    }

    #[test]
    fn pre_overwrite_rollback_backup_copies_conflicting_files_into_unique_timestamped_dir() {
        let root = tempfile::tempdir().unwrap();
        let save_root = root.path().join("saves");
        let backup_base = root.path().join("local-data").join("cloud-backups").join("440");
        std::fs::create_dir_all(save_root.join("slots")).unwrap();

        let slot1 = save_root.join("slots/slot1.sav");
        let profile = save_root.join("profile.dat");
        let missing = save_root.join("not-on-disk.sav");
        std::fs::write(&slot1, b"local-progress-v1").unwrap();
        std::fs::write(&profile, b"local-profile-v1").unwrap();

        let slot_sha = hash_local(&slot1).unwrap().0;
        let profile_sha = hash_local(&profile).unwrap().0;
        // An empty plan is valid, a missing confirmed target is not.
        assert_eq!(backup_files_before_overwrite(&backup_base, 1_767_225_600, []).unwrap(), None);
        assert!(backup_files_before_overwrite(
            &backup_base, 1_767_225_600, [("missing.sav", missing.as_path(), slot_sha.as_str())],
        ).is_err());
        assert!(!backup_base.exists());

        // Conflicting local files are copied into a timestamped rollback dir before overwrite.
        let first = backup_files_before_overwrite(
            &backup_base,
            1_767_225_600,
            [
                ("slots/slot1.sav", slot1.as_path(), slot_sha.as_str()),
                ("profile.dat", profile.as_path(), profile_sha.as_str()),
            ],
        )
        .unwrap()
        .expect("should create timestamped rollback dir");
        assert_eq!(first, backup_base.join("rollback-20260101-000000"));
        assert_eq!(std::fs::read(first.join("slots/slot1.sav")).unwrap(), b"local-progress-v1");
        assert_eq!(std::fs::read(first.join("profile.dat")).unwrap(), b"local-profile-v1");
        assert!(!first.join("missing.sav").exists());

        // A second rollback in the same second allocates a unique suffix and preserves the first.
        std::fs::write(&slot1, b"local-progress-v2").unwrap();
        let updated_sha = hash_local(&slot1).unwrap().0;
        let second = backup_files_before_overwrite(
            &backup_base,
            1_767_225_600,
            [("slots/slot1.sav", slot1.as_path(), updated_sha.as_str())],
        )
        .unwrap()
        .expect("should create second unique rollback dir");
        assert_eq!(second, backup_base.join("rollback-20260101-000000-1"));
        assert_eq!(std::fs::read(first.join("slots/slot1.sav")).unwrap(), b"local-progress-v1");
        assert_eq!(std::fs::read(second.join("slots/slot1.sav")).unwrap(), b"local-progress-v2");

        // backups_dir lives under Aurora's local data directory, scoped per app.
        assert_eq!(backups_dir(440), crate::store::local_data_dir().join("cloud-backups").join("440"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&first).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(first.join("profile.dat")).unwrap().permissions().mode() & 0o777, 0o600);
            let sym = save_root.join("symlink.sav");
            std::os::unix::fs::symlink(&profile, &sym).unwrap();
            assert!(backup_files_before_overwrite(
                &backup_base, 1_767_225_601, [("symlink.sav", sym.as_path(), profile_sha.as_str())],
            ).is_err());
        }
    }

    #[test]
    fn root_overrides_and_extended_roots_resolve_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let pfx_user = root.path().join("pfx/drive_c/users/steamuser");
        std::fs::create_dir_all(game.join("remapped/slots")).unwrap();
        std::fs::write(game.join("remapped/slots/save1.sav"), b"v1").unwrap();

        let target_os = if cfg!(target_os = "windows") {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let cfg = CloudConfig {
            quota: 4096,
            max_files: 16,
            save_files: vec![model::SaveRule {
                root: "WinMyDocuments".into(),
                path: "My Games/Demo".into(),
                pattern: "*.sav".into(),
                recursive: false,
                platforms: vec!["windows".into()],
            }],
            root_overrides: vec![model::RootOverride {
                root: "WinMyDocuments".into(),
                os: target_os.into(),
                os_compare: "=".into(),
                use_instead: "GameInstall".into(),
                add_path: "remapped".into(),
                path_transforms: vec![model::PathTransform {
                    find: "My Games/Demo".into(),
                    replace: "slots".into(),
                }],
            }],
        };
        let t = Target {
            app_id: 70300,
            steam_id: 76561197960265729,
            install_dir: game.clone(),
            steam_root: Some(steam.clone()),
            config: Some(cfg),
            cell_id: 0,
            prefix_user: None,
        };
        let scanned = t.scan_local().unwrap();
        assert_eq!(
            scanned.get("%WinMyDocuments%My Games/Demo/save1.sav"),
            Some(&game.join("remapped/slots/save1.sav"))
        );
        assert_eq!(
            t.local_path("%WinMyDocuments%My Games/Demo/save1.sav"),
            Some(game.join("remapped/slots/save1.sav"))
        );
        assert_eq!(
            t.root_dir("SteamUserBaseStorage"),
            Some(steam.join("userdata").join("1"))
        );

        let mut proton = t;
        proton.prefix_user = Some(pfx_user);
        assert_eq!(
            proton.root_dir("WinProgramData"),
            Some(root.path().join("pfx/drive_c/ProgramData"))
        );
        assert_eq!(
            proton.root_dir("WinPublicDocuments"),
            Some(root.path().join("pfx/drive_c/users/Public/Documents"))
        );
    }

    #[test]
    fn mock_cloud_dir_rejects_traversal_and_outside_tmp() {
        assert!(validate_mock_cloud_dir(Path::new("")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("relative/path")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/tmp/../etc")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/tmp")).is_none());
        assert!(validate_mock_cloud_dir(Path::new("/var/home/armada")).is_none());
    }

    #[tokio::test]
    async fn mixed_conflict_and_local_only_auto_cloud_use_cloud_with_backup_succeeds() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        let mock_root = root.path().join("mock-cloud");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();
        std::fs::create_dir_all(&mock_root).unwrap();

        let app_id: AppId = 990_103;
        let slot_a_path = game.join("saves/slot_a.sav");
        let local_b_path = game.join("saves/local_b.sav");
        let local_a = b"local-version-of-slot-a";
        let local_b = b"local-only-auto-cloud-b";
        let cloud_a = b"cloud-version-of-slot-a";
        std::fs::write(&slot_a_path, local_a).unwrap();
        std::fs::write(&local_b_path, local_b).unwrap();

        let local_a_sha = hex(&sha1(local_a));
        let cloud_a_sha = hex(&sha1(cloud_a));
        let cloud_a_raw = "%GameInstall%saves/slot_a.sav".to_string();
        let local_b_raw = "%GameInstall%saves/local_b.sav".to_string();

        let blobs_dir = mock_app_dir(&mock_root, app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_a_sha), cloud_a).unwrap();
        mock_save_remote(
            &mock_root,
            app_id,
            &[MockRemoteEntry {
                raw: cloud_a_raw.clone(),
                sha: cloud_a_sha.clone(),
                time: 1_767_225_600,
                size: cloud_a.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let _ = std::fs::remove_file(snapshot_path(&t));
        let backup_base = backups_dir(app_id);
        let _ = std::fs::remove_dir_all(&backup_base);

        // 1) Initial Check observes BOTH File A (remote conflict) and File B (local-only Auto-Cloud).
        let claim = Ok(crate::offline::Claim::Absent);
        let mut check_review = Review::new(&t, None, None);
        let mut check_report = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t,
            Mode::Check,
            &[],
            &[],
            &|| true,
            &mut check_review,
            &claim,
            false,
        )
        .await;
        let published = check_review
            .publish(&mut check_report)
            .expect("mixed check review should publish");
        assert!(check_report.errors.is_empty(), "check errors: {:?}", check_report.errors);
        assert!(!check_report.review_changed);
        assert!(check_report.review.is_some());
        assert_eq!(check_report.conflicts.len(), 2);
        assert_eq!(check_report.files.len(), 1);
        assert_eq!(check_report.files[0].name, cloud_a_raw);

        // 2) Confirming "Use cloud & back up local first" with partitioned PerFile
        //    (keep_local = [File B], keep_cloud = [File A]) completes atomic backup +
        //    download of File A while keeping File B intact locally with zero errors.
        let mut sync_review = Review::new(&t, Some(published), check_report.review.as_ref());
        let keep_local = vec![local_b_raw.clone()];
        let keep_cloud = vec![cloud_a_raw.clone()];
        let sync_report = sync_reviewed_inner(
            CloudTransport::MockLocal(&mock_root),
            &t,
            Mode::Sync,
            &keep_local,
            &keep_cloud,
            &|| true,
            &mut sync_review,
            &claim,
            false,
        )
        .await;

        assert!(sync_report.errors.is_empty(), "sync errors: {:?}", sync_report.errors);
        assert!(!sync_report.review_changed);
        assert!(sync_report.conflicts.is_empty());
        assert_eq!(sync_report.downloaded, 1);
        assert_eq!(sync_report.uploaded, 0);
        assert_eq!(std::fs::read(&slot_a_path).unwrap(), cloud_a);
        assert_eq!(std::fs::read(&local_b_path).unwrap(), local_b);

        // Remote mock cloud still holds only File A (File B was not uploaded).
        let remote_after = mock_load_remote(&mock_root, app_id).unwrap();
        assert_eq!(remote_after.len(), 1);
        assert_eq!(remote_after[0].raw, cloud_a_raw);

        // Atomic rollback backup exists and verifies with original local File A SHA-1.
        let backup_dirs: Vec<PathBuf> = std::fs::read_dir(&backup_base)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(backup_dirs.len(), 1);
        let receipt = review::BackupReceipt::load(&backup_dirs[0]).expect("load backup receipt");
        receipt.verify().expect("verify atomic backup");
        assert_eq!(receipt.entries.len(), 1);
        assert_eq!(receipt.entries[0].sha1, local_a_sha);

        let _ = std::fs::remove_file(snapshot_path(&t));
        let _ = std::fs::remove_dir_all(&backup_base);
    }

    // This uses the real MockLocal -> sync_reviewed_inner listing/check
    // path. It must run in the separately isolated S4 QA libtest mount,
    // never a real account or profile. This is not a live Cloud reconnect.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[tokio::test]
    #[ignore = "requires S4-3 private tmpfs libtest runner"]
    async fn s4_3_mock_cloud_list_failure_and_recovery_preserve_fixture_save() {
        assert_eq!(std::env::var("AURORA_S4_QA_ISOLATED").as_deref(), Ok("1"));
        let mounts = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        assert!(mounts.lines().any(|line| {
            line.split_once(" - ").is_some_and(|(before, after)|
                before.split_whitespace().nth(4) == Some("/s4qa")
                && after.split_whitespace().next() == Some("tmpfs"))
        }), "missing private fixture tmpfs");
        let config = crate::store::config_dir_for_read();
        assert!(config.starts_with("/s4qa/config"), "real profile path refused");

        let tmp = tempfile::Builder::new().prefix("agy-s4-cloud-").tempdir_in("/tmp").unwrap();
        let root = tmp.path().join("mock");
        let game = tmp.path().join("game");
        let steam = tmp.path().join("steam");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir(&steam).unwrap();
        let app_id = 990_905;
        let save = game.join("saves/slot.sav");
        let bytes = b"only the disposable S4-3 save";
        std::fs::write(&save, bytes).unwrap();
        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 8,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };
        let mut session = MockCloudSession::new(&root).unwrap();
        let entry = MockRemoteEntry { raw: "%GameInstall%saves/slot.sav".into(),
            sha: hex(&sha1(bytes)), time: 1_767_225_600, size: bytes.len() as u64 };
        mock_save_remote(session.root(), app_id, &[entry]).unwrap();
        let index = mock_app_dir(session.root(), app_id).join("index.json");
        let before = std::fs::read(&index).unwrap();
        // Malformed listing is a failed mock read, not an empty cloud or
        // permission to upload. All paths are under this newly owned root.
        std::fs::write(&index, b"{interrupted").unwrap();
        let blocked = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(!blocked.errors.is_empty());
        assert_eq!((blocked.uploaded, blocked.downloaded), (0, 0));
        assert_eq!(std::fs::read(&save).unwrap(), bytes);

        std::fs::write(&index, &before).unwrap();
        let recovered = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(recovered.errors.is_empty());
        assert_eq!(recovered.up_to_date, 1);
        assert_eq!((recovered.uploaded, recovered.downloaded), (0, 0));
        assert_eq!(std::fs::read(&save).unwrap(), bytes);
        assert_eq!(std::fs::read(&index).unwrap(), before);
        assert!(!snapshot_path(&t).exists(), "read-only Check must not publish a snapshot");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_cloud_session_mixed_conflict_keep_cloud_preserves_local_only() {
        let mock_tmp = tempfile::Builder::new()
            .prefix("aurora-mock-cloud-p1-3-")
            .tempdir_in("/tmp")
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("game");
        let steam = root.path().join("steam");
        std::fs::create_dir_all(game.join("saves")).unwrap();
        std::fs::create_dir_all(&steam).unwrap();

        let app_id: AppId = 990_104;
        let slot_a_path = game.join("saves/slot_a.sav");
        let local_b_path = game.join("saves/local_b.sav");
        let local_a = b"session-local-slot-a";
        let local_b = b"session-local-only-b";
        let cloud_a = b"session-cloud-slot-a";
        std::fs::write(&slot_a_path, local_a).unwrap();
        std::fs::write(&local_b_path, local_b).unwrap();

        let cloud_a_sha = hex(&sha1(cloud_a));
        let cloud_a_raw = "%GameInstall%saves/slot_a.sav".to_string();
        let local_b_raw = "%GameInstall%saves/local_b.sav".to_string();

        let mut session = MockCloudSession::new(mock_tmp.path()).expect("valid /tmp mock dir");
        let blobs_dir = mock_app_dir(session.root(), app_id).join("blobs");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        std::fs::write(blobs_dir.join(&cloud_a_sha), cloud_a).unwrap();
        mock_save_remote(
            session.root(),
            app_id,
            &[MockRemoteEntry {
                raw: cloud_a_raw.clone(),
                sha: cloud_a_sha,
                time: 1_767_225_600,
                size: cloud_a.len() as u64,
            }],
        )
        .unwrap();

        let t = Target {
            app_id,
            steam_id: 76561197960265729,
            install_dir: game,
            steam_root: Some(steam),
            config: Some(CloudConfig {
                quota: 1024 * 1024,
                max_files: 16,
                save_files: vec![model::SaveRule {
                    root: "GameInstall".into(),
                    path: "saves".into(),
                    pattern: "*.sav".into(),
                    recursive: false,
                    platforms: vec![],
                }],
                root_overrides: vec![],
            }),
            cell_id: 0,
            prefix_user: None,
        };

        let _ = std::fs::remove_file(snapshot_path(&t));
        let backup_base = backups_dir(app_id);
        let _ = std::fs::remove_dir_all(&backup_base);

        let check = session.sync(&t, Mode::Check, &[], &[], None).await;
        assert!(check.errors.is_empty());
        assert!(!check.review_changed);
        assert_eq!(check.conflicts.len(), 2);
        assert!(check.review.is_some());

        let sync = session
            .sync(
                &t,
                Mode::Sync,
                &[],
                &[cloud_a_raw.clone(), local_b_raw],
                check.review.as_ref(),
            )
            .await;
        assert!(sync.errors.is_empty(), "sync errors: {:?}", sync.errors);
        assert!(!sync.review_changed);
        assert!(sync.conflicts.is_empty());
        assert_eq!(sync.downloaded, 1);
        assert_eq!(sync.uploaded, 0);
        assert_eq!(std::fs::read(&slot_a_path).unwrap(), cloud_a);
        assert_eq!(std::fs::read(&local_b_path).unwrap(), local_b);

        let _ = std::fs::remove_file(snapshot_path(&t));
        let _ = std::fs::remove_dir_all(&backup_base);
    }
}
