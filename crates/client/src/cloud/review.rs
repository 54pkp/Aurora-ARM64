//! A side choice belongs to one observed set of saves. Only an opaque,
//! process-local receipt leaves the engine. Never log or persist this table.
use super::{CloudConflict, CloudReport, Mode, RemoteFile, Target};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) const CHANGED: &str = "The saves changed while you were deciding. Check Steam Cloud again.";

#[derive(PartialEq, Eq)]
struct Version {
    path: PathBuf,
    raw: String,
    local: String,
    remote: String,
    base: Option<String>,
    metadata: [u64; 4],
}

type Files = BTreeMap<String, Version>;

// Other slots can turn into ordinary transfers while a dialog is open.
// The user's choice must not also accept a newly changed index or slot.
#[derive(PartialEq, Eq)]
struct Transfer {
    path: PathBuf,
    name: String,
    plan: super::Plan,
    local: Option<String>,
    remote: Option<String>,
}

// Only for the live dialog. These filesystem identities must not be
// included in the durable queue or the public report.
#[derive(PartialEq, Eq)]
struct Binding {
    scope: String,
    // For each distinct parent, record missing depth and the nearest
    // existing directory's (device, inode). None means inspection failed.
    parents: Option<Vec<(usize, u64, u64)>>,
}

pub(crate) struct Review {
    receipt: Arc<()>,
    account: u64,
    app: u32,
    dir: PathBuf,
    root: Option<PathBuf>,
    prefix: Option<PathBuf>,
    files: Files,
    transfers: Vec<Transfer>,
    previous: Option<(Files, Vec<Transfer>)>,
    storage: Option<Binding>,
    answering: bool,
    pending: Option<crate::offline::Claim>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Inspect,
    Apply,
    Refresh,
}

impl Review {
    pub(crate) fn new(t: &Target, previous: Option<Self>, receipt: Option<&Arc<()>>) -> Self {
        let mut previous = previous.filter(|old| {
            receipt.is_some_and(|id| Arc::ptr_eq(id, &old.receipt))
                && old.account == t.steam_id
                && old.app == t.app_id
                && old.dir == t.install_dir
                && old.root == t.steam_root
                && old.prefix == t.prefix_user
        });
        Self {
            receipt: Arc::new(()),
            account: t.steam_id,
            app: t.app_id,
            dir: t.install_dir.clone(),
            root: t.steam_root.clone(),
            prefix: t.prefix_user.clone(),
            files: Files::new(),
            pending: previous.as_mut().and_then(|old| old.pending.take()),
            storage: previous.as_mut().and_then(|old| old.storage.take()),
            transfers: Vec::new(),
            previous: previous.map(|old| (old.files, old.transfers)),
            answering: receipt.is_some(),
        }
    }

    // Identical paths, timestamps and bytes can belong to a replacement
    // drive. A new preview is required even when the choice is unchanged.
    pub(super) fn bind_storage(&mut self, scope: String) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let parents = self.parent_ids(|dir| {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::symlink_metadata(dir)?;
            if !m.is_dir() {
                return Err(std::io::ErrorKind::NotADirectory.into());
            }
            Ok((m.dev(), m.ino()))
        });
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let parents = Some(Vec::new());
        self.bind(Binding { scope, parents });
    }

    fn bind(&mut self, current: Binding) {
        if current.parents.is_none() || self.storage.as_ref() != Some(&current) {
            self.previous = None;
        }
        self.storage = Some(current);
    }

    // A save directory can be a separate mount under unchanged outer
    // roots. Also bind the other transfers that this answer would release.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn parent_ids(
        &self, mut inspect: impl FnMut(&Path) -> std::io::Result<(u64, u64)>,
    ) -> Option<Vec<(usize, u64, u64)>> {
        let mut dirs = BTreeMap::new();
        for f in self.files.values() {
            dirs.insert(f.path.parent()?, true);
        }
        for t in &self.transfers {
            *dirs.entry(t.path.parent()?).or_default() |= t.local.is_some();
        }
        dirs.into_iter().map(|(dir, required)| {
            for (depth, path) in dir.ancestors().enumerate() {
                match inspect(path) {
                    Ok((dev, ino)) => return Some((depth, dev, ino)),
                    Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                }
            }
            None
        }).collect()
    }

    // The scan's BTreeMap gives a stable order across Check and Sync.
    pub(super) fn track_transfer(
        &mut self, plan: super::Plan, name: &str, path: &Path, local: Option<&str>, remote: Option<&RemoteFile>,
    ) {
        if matches!(plan, super::Plan::Download | super::Plan::Upload) {
            self.transfers.push(Transfer {
                path: path.to_owned(),
                name: remote.map_or(name, |r| r.raw.as_str()).to_owned(),
                plan,
                local: local.map(str::to_owned),
                remote: remote.map(|r| r.sha.clone()),
            });
        }
    }

    pub(super) fn bind_pending(&mut self, claim: &crate::offline::Claim) {
        if self.previous.is_some() && self.pending.as_ref() != Some(claim) {
            self.previous = None;
        }
        self.pending = Some(claim.clone());
    }

    // A missing remote file is a separate observation. Never invent a
    // remote digest. A later appearance, even with the same local bytes,
    // changes the receipt and invalidates the old answer.
    pub(super) fn observe_local(
        &mut self, row: &CloudConflict, path: &Path, local: &str, base: Option<&String>,
    ) -> bool {
        if local.len() != 40 || !local.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        self.files.insert(row.name.clone(), Version {
            path: path.to_owned(), raw: String::new(), local: local.to_owned(),
            remote: String::new(), base: base.cloned(),
            metadata: [row.local_time, row.local_size, 0, 0],
        }).is_none()
    }

    pub(super) fn observe(
        &mut self,
        c: &CloudConflict,
        path: &Path,
        local: &str,
        remote: &RemoteFile,
        base: Option<&String>,
    ) -> bool {
        // A missing cloud digest cannot authenticate a later choice, even
        // when both size and timestamp are identical.
        if [local, remote.sha.as_str()]
            .iter()
            .any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return false;
        }
        self.files
            .insert(
                c.name.clone(),
                Version {
                    path: path.to_owned(),
                    raw: remote.raw.clone(),
                    local: local.to_owned(),
                    remote: remote.sha.clone(),
                    base: base.cloned(),
                    metadata: [c.local_time, c.local_size, c.cloud_time, c.cloud_size],
                },
            )
            .is_none()
    }

    pub(super) fn decide(&self, mode: Mode, local: &[String], cloud: &[String]) -> Decision {
        if self.storage.as_ref().is_some_and(|s| s.parents.is_none()) {
            return Decision::Refresh;
        }
        if !self.answering && local.is_empty() && cloud.is_empty() {
            return Decision::Inspect;
        }
        // Check the whole set, including conflicts which have disappeared,
        // before allowing even an unrelated file in this batch to move.
        let names: BTreeSet<_> = local.iter().chain(cloud).collect();
        if mode == Mode::Sync
            && !self.files.is_empty()
            && self.previous.as_ref().is_some_and(|(files, transfers)| files == &self.files && transfers == &self.transfers)
            && names.len() == local.len() + cloud.len()
            && names.into_iter().eq(self.files.keys())
        {
            Decision::Apply
        } else {
            Decision::Refresh
        }
    }

    /// Called by the session loop only after its generation and grant checks.
    pub(crate) fn publish(mut self, report: &mut CloudReport) -> Option<Self> {
        if report.app_id != self.app {
            return None;
        }
        if self.storage.as_ref().is_some_and(|s| s.parents.is_none()) {
            report.review = None;
            report.conflicts.clear();
            report.review_changed = true;
            report.errors.push((String::new(), super::SCAN_FAILED.into()));
            return None;
        }
        if !report.errors.is_empty()
            || self.files.is_empty()
            || report.conflicts.len() != self.files.len()
            || !report.conflicts.iter().all(|c| self.files.contains_key(&c.name))
        {
            return None;
        }
        self.previous = None;
        report.review = Some(self.receipt.clone());
        Some(self)
    }
}

#[cfg(test)]
mod cloud_policy {
    use super::*;

    fn target() -> Target {
        Target {
            app_id: 7,
            steam_id: 17,
            install_dir: "library".into(),
            steam_root: Some("root".into()),
            config: None,
            cell_id: 0,
            prefix_user: Some("prefix".into()),
        }
    }

    fn add(review: &mut Review, name: &str, path: &str, local: &str, remote: &str, raw: &str) -> CloudConflict {
        let row = CloudConflict {
            name: name.into(),
            local_time: 1,
            cloud_time: 2,
            local_size: 8,
            cloud_size: 8,
        };
        let file = RemoteFile {
            raw: raw.into(),
            sha: remote.repeat(40),
            time: 2,
            size: 8,
        };
        assert!(review.observe(&row, Path::new(path), &local.repeat(40), &file, None));
        row
    }

    fn first() -> (Review, CloudReport) {
        let mut a = Review::new(&target(), None, None);
        let row = add(&mut a, "slot", "save", "a", "b", "slot");
        let mut report = CloudReport {
            app_id: 7,
            conflicts: vec![row],
            ..Default::default()
        };
        (a.publish(&mut report).unwrap(), report)
    }

    #[test]
    fn changed_uncontested_slot_cannot_ride_an_earlier_answer() {
        use super::super::Plan;
        let transfer = |review: &mut Review, version: &str| {
            let file = RemoteFile { raw: "index".into(), sha: version.repeat(40), time: 9, size: 4 };
            review.track_transfer(Plan::Download, "index", Path::new("index"), None, Some(&file));
        };
        for (before, after, expected) in [
            (Some("a"), Some("a"), Decision::Apply),
            (Some("a"), Some("c"), Decision::Refresh),
            (None, Some("a"), Decision::Refresh),
            (Some("a"), None, Decision::Refresh),
        ] {
            let (mut old, report) = first();
            if let Some(v) = before { transfer(&mut old, v); }
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            if let Some(v) = after { transfer(&mut now, v); }
            add(&mut now, "slot", "save", "a", "b", "slot");
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
        }
    }

    #[test]
    fn same_path_on_replaced_volume_requires_fresh_review() {
        for (scope, expected) in [("card-a", Decision::Apply), ("card-b", Decision::Refresh)] {
            let (mut old, report) = first();
            old.bind(Binding { scope: "card-a".into(), parents: Some(Vec::new()) });
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            add(&mut now, "slot", "save", "a", "b", "slot");
            now.bind(Binding { scope: scope.into(), parents: Some(Vec::new()) });
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), expected);
        }
    }

    #[test]
    fn nested_mount_swap_invalidates_the_same_conflict_bytes() {
        for (dev, ino, expected) in [(1, 32, Decision::Apply), (2, 32, Decision::Refresh), (1, 99, Decision::Refresh)] {
            let mut old = Review::new(&target(), None, None);
            let row = add(&mut old, "slot", "library/mount/save", "a", "b", "slot");
            let parents = old.parent_ids(|_| Ok((1, 32)));
            old.bind(Binding { scope: "same-roots".into(), parents });
            let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
            let issued = old.publish(&mut report);
            let mut now = Review::new(&target(), issued, report.review.as_ref());
            add(&mut now, "slot", "library/mount/save", "a", "b", "slot");
            let parents = now.parent_ids(|_| Ok((dev, ino)));
            now.bind(Binding { scope: "same-roots".into(), parents });
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), expected);
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), expected);
        }
    }

    #[test]
    fn changed_bytes_or_mapping_with_same_name_size_and_time_never_reuses_an_answer() {
        for (path, local, remote, raw) in [
            ("save", "c", "b", "slot"),
            ("save", "a", "c", "slot"),
            ("other", "a", "b", "slot"),
            ("save", "a", "b", "//slot"),
        ] {
            let (old, report) = first();
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            add(&mut now, "slot", path, local, remote, raw);
            assert_eq!(now.decide(Mode::Sync, &["slot".into()], &[]), Decision::Refresh);
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), Decision::Refresh);
        }
    }

    #[test]
    fn a_different_owner_game_directory_prefix_or_dialog_invalidates_the_answer() {
        for index in 0..8 {
            let (old, mut report) = first();
            let mut t = target();
            match index {
                0 => t.steam_id += 1,
                1 => t.app_id += 1,
                2 => t.install_dir = "other".into(),
                3 => t.prefix_user = None,
                4 => t.steam_root = None,
                5 => report.review = None,
                6 => report.review = first().1.review,
                _ => {}
            }
            let mut now = Review::new(&t, (index != 7).then_some(old), report.review.as_ref());
            add(&mut now, "slot", "save", "a", "b", "slot");
            assert_eq!(now.decide(Mode::Sync, &[], &["slot".into()]), Decision::Refresh);
        }
    }

    #[test]
    fn vanished_or_new_conflicts_and_duplicate_names_need_fresh_review() {
        let (old, report) = first();
        let mut now = Review::new(&target(), Some(old), report.review.as_ref());
        let names = ["slot".into()];
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        add(&mut now, "slot", "save", "a", "b", "slot");
        assert_eq!(now.decide(Mode::Sync, &names, &names), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &[], &[]), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &["other".into()], &[]), Decision::Refresh);
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Apply);
        assert_eq!(now.decide(Mode::Sync, &[], &names), Decision::Apply);
        add(&mut now, "extra", "save2", "c", "d", "extra");
        assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
    }

    #[test]
    fn mixed_explicit_choices_work_only_against_the_exact_report() {
        let mut a = Review::new(&target(), None, None);
        let rows = vec![
            add(&mut a, "slot", "save", "a", "b", "slot"),
            add(&mut a, "other", "save2", "c", "d", "other"),
        ];
        let mut report = CloudReport {
            app_id: 7,
            conflicts: rows,
            ..Default::default()
        };
        let old = a.publish(&mut report);
        let mut now = Review::new(&target(), old, report.review.as_ref());
        add(&mut now, "other", "save2", "c", "d", "other");
        add(&mut now, "slot", "save", "a", "b", "slot");
        assert_eq!(now.decide(Mode::Sync, &["slot".into()], &["other".into()]), Decision::Apply);
        assert_eq!(
            now.decide(Mode::Check, &["slot".into()], &["other".into()]),
            Decision::Refresh
        );
    }

    #[test]
    fn inaccessible_parent_cannot_issue_a_retry_receipt() {
        use super::super::Plan;
        use std::io::ErrorKind;
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied, ErrorKind::NotADirectory] {
            let mut now = Review::new(&target(), None, None);
            let row = add(&mut now, "slot", "library/card/save", "a", "b", "slot");
            now.track_transfer(Plan::Download, "related", Path::new("library/card/other"), None, None);
            let parents = now.parent_ids(|_| Err(kind.into()));
            assert!(parents.is_none());
            now.bind(Binding { scope: "same-roots".into(), parents });
            assert_eq!(now.decide(Mode::Sync, &[], &[]), Decision::Refresh);
            let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
            assert!(now.publish(&mut report).is_none());
            assert!(report.review_changed && report.review.is_none() && report.conflicts.is_empty());
            assert!(!report.errors.is_empty());
        }
    }

    #[test]
    fn failed_or_incomplete_previews_never_issue_a_receipt() {
        let mut now = Review::new(&target(), None, None);
        let row = add(&mut now, "slot", "save", "a", "b", "slot");
        let mut report = CloudReport {
            app_id: 7,
            conflicts: vec![row.clone()],
            errors: vec![("index".into(), "read failed".into())],
            ..Default::default()
        };
        assert!(now.publish(&mut report).is_none() && report.review.is_none());
        let mut now = Review::new(&target(), None, None);
        let missing = RemoteFile {
            raw: "slot".into(),
            sha: String::new(),
            time: 2,
            size: 8,
        };
        assert!(!now.observe(&row, Path::new("save"), &"a".repeat(40), &missing, None));
        report.errors.clear();
        assert!(now.publish(&mut report).is_none() && report.review.is_none());
    }

    #[test]
    fn changed_sync_base_and_same_named_fabricated_receipt_cannot_write() {
        let names = ["slot".into()];
        for forged in [true, false] {
            let (old, mut report) = first();
            if forged {
                report.review = Some(Arc::new(()));
            }
            let mut now = Review::new(&target(), Some(old), report.review.as_ref());
            let remote = RemoteFile {
                raw: "slot".into(),
                sha: "b".repeat(40),
                time: 2,
                size: 8,
            };
            let base = "c".repeat(40);
            assert!(now.observe(
                &report.conflicts[0],
                Path::new("save"),
                &"a".repeat(40),
                &remote,
                (!forged).then_some(&base)
            ));
            assert_eq!(now.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        }
    }

    #[test]
    fn sd_card_swap_with_matching_filename_invalidates_conflict_receipt() {
        let names = ["slot".into()];
        let (mut old, mut report) = first();
        old.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        let old = old.publish(&mut report).expect("card A review should publish");

        // Swapping to Card B with the exact same filename, bytes, and timestamps
        // changes the bound storage identity, so the old confirmation must refresh
        // instead of overwriting or uploading Card B's saves.
        let mut swapped = Review::new(&target(), Some(old), report.review.as_ref());
        add(&mut swapped, "slot", "save", "a", "b", "slot");
        swapped.bind(Binding { scope: "card-b-scope".into(), parents: Some(vec![(0, 101, 200)]) });
        assert_eq!(swapped.decide(Mode::Sync, &[], &names), Decision::Refresh);
        assert_eq!(swapped.decide(Mode::Sync, &names, &[]), Decision::Refresh);
        // Without explicit user choices, conflicts never auto-resolve.
        assert_eq!(swapped.decide(Mode::Sync, &[], &[]), Decision::Refresh);

        // Sanity check: when Card A stays mounted with the same binding, explicit choice applies.
        let (mut old2, mut report2) = first();
        old2.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        let old2 = old2.publish(&mut report2).expect("card A review should publish");
        let mut same_card = Review::new(&target(), Some(old2), report2.review.as_ref());
        add(&mut same_card, "slot", "save", "a", "b", "slot");
        same_card.bind(Binding { scope: "card-a-scope".into(), parents: Some(vec![(0, 100, 200)]) });
        assert_eq!(same_card.decide(Mode::Sync, &[], &names), Decision::Apply);
    }
}
