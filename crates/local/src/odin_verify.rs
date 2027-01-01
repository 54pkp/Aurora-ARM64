//! Interpret the verifier's counters without treating a report as an install request.
//! VerifyFinished carries an app ID, but no library, mount or account identity.
use crate::manage::VerifyReport;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use model::{AppId, InstallState, InstalledGame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Cancelled,
    Incomplete,
    Passed,
    NeedsReview(usize),
}

/// Return only unambiguous manifest-relative file names, never a write authorization.
/// A contradictory receipt cannot classify an on-disk object as *both* a file
/// and an ancestor of another file, even if the depots used different case.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub fn repair_files(report: &VerifyReport) -> Option<Vec<String>> {
    checked_report_files(report)
}

// Only the outcome is portable; keep the native repair-plan-facing entry
// point gated while using exactly the same in-memory validation everywhere.
fn checked_report_files(report: &VerifyReport) -> Option<Vec<String>> {
    if report.cancelled || report.files == 0 || !report.unchecked_depots.is_empty()
        || report.ok.checked_add(report.missing.len())?.checked_add(report.corrupt.len())? != report.files {
        return None;
    }
    let mut paths = std::collections::BTreeMap::new();
    for name in report.missing.iter().chain(&report.corrupt) {
        let relative = name.replace('\\', "/");
        if !relative.split('/').all(|s| crate::is_valid_folder_name(s)
            && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*')))
            || paths.insert(relative.to_lowercase(), relative).is_some() {
            return None;
        }
    }
    for key in paths.keys() {
        if key.match_indices('/').any(|(slash, _)| paths.contains_key(&key[..slash])) {
            return None;
        }
    }
    Some(paths.into_values().collect())
}

pub fn classify(report: &VerifyReport) -> Outcome {
    if report.cancelled {
        return Outcome::Cancelled;
    }
    let Some(files) = checked_report_files(report) else { return Outcome::Incomplete; };
    if files.is_empty() {
        Outcome::Passed
    } else {
        Outcome::NeedsReview(files.len())
    }
}

/// A manual update is a new action on a specific, visible installation.
/// queue_install resolves (app, library), so hide ambiguous pairs and rows
/// whose directory cannot be displayed exactly. The writer rechecks storage.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub fn manual_targets(app: AppId, games: &[InstalledGame]) -> impl Iterator<Item = &InstalledGame> {
    let mut counts = std::collections::HashMap::new();
    for g in games.iter().filter(|g| g.app_id == app) {
        *counts.entry(&g.library).or_insert(0usize) += 1;
    }
    let owned_elsewhere: std::collections::HashSet<_> =
        games.iter().filter(|g| g.app_id != app).map(|g| &g.install_dir).collect();
    games.iter().filter(move |g| {
        g.app_id == app && app != 0
            && !owned_elsewhere.contains(&g.install_dir)
            && !g.library.components().any(|p| p == std::path::Component::ParentDir)
            && counts.get(&g.library) == Some(&1)
            && matches!(g.state, InstallState::Installed | InstallState::UpdateRequired)
            && g.library.is_absolute()
            && g.install_dir.file_name().is_some()
            && g.install_dir.parent().is_some_and(|p| p == g.library.join("steamapps/common"))
            && g.install_dir.to_str().is_some_and(|s| !s.chars().any(char::is_control))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_work_or_missing_depots_never_pass() {
        let mut report = VerifyReport::default();
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.unchecked_depots.push(9);
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.files = 2;
        report.ok = 2;
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.ok = 1;
        report.corrupt.push("entry".into());
        assert_eq!(classify(&report), Outcome::Incomplete);
    }

    #[test]
    fn cancellation_wins_even_after_an_error_or_the_last_file() {
        let mut report = VerifyReport { files: 1, ok: 1, cancelled: true, ..Default::default() };
        assert_eq!(classify(&report), Outcome::Cancelled);
        report.ok = 0;
        report.missing.push("entry".into());
        assert_eq!(classify(&report), Outcome::Cancelled);
    }

    #[test]
    fn inconsistent_counts_do_not_wrap_or_pass() {
        let mut report = VerifyReport { files: 2, ok: 1, ..Default::default() };
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.ok = 3;
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.ok = usize::MAX;
        report.missing.push("entry".into());
        assert_eq!(classify(&report), Outcome::Incomplete);
    }

    #[test]
    fn only_fully_accounted_reports_have_results() {
        let mut report = VerifyReport { files: 3, ok: 3, ..Default::default() };
        assert_eq!(classify(&report), Outcome::Passed);
        report.ok = 1;
        report.missing.push("first".into());
        report.corrupt.push("second".into());
        assert_eq!(classify(&report), Outcome::NeedsReview(2));
    }

    #[test]
    fn missing_and_corrupt_totals_only_describe_a_complete_uncancelled_pass() {
        let mut r = VerifyReport {
            files: 4, ok: 1, missing: vec!["file-A".into(), "file-B".into()],
            corrupt: vec!["file-C".into()], ..Default::default()
        };
        assert_eq!(classify(&r), Outcome::NeedsReview(3));
        r.corrupt.clear();
        assert_eq!(classify(&r), Outcome::Incomplete); // a file hasn't been checked
        r.files = 3;
        assert_eq!(classify(&r), Outcome::NeedsReview(2)); // missing only
        r.unchecked_depots.push(78);
        assert_eq!(classify(&r), Outcome::Incomplete);
        r.cancelled = true;
        assert_eq!(classify(&r), Outcome::Cancelled);
    }

    #[test]
    fn repair_set_rejects_cross_depot_aliases_and_unsafe_names() {
        let mut r = VerifyReport { files: 3, ok: 1, missing: vec!["Data/one".into()],
            corrupt: vec!["dir\\two".into()], ..Default::default() };
        assert_eq!(repair_files(&r).unwrap(), ["Data/one", "dir/two"]);
        for bad in ["DATA\\ONE", "../save", "/outside", "bad//name", "C:/escape"] {
            r.corrupt = vec![bad.into()];
            assert_eq!(classify(&r), Outcome::Incomplete);
        }
    }

    #[test]
    fn mixed_missing_and_corrupt_receipts_are_order_independent_and_prefix_free() {
        let mut report = VerifyReport {
            files: 3, missing: vec!["Z".into(), "Data/ab".into()],
            corrupt: vec!["dAtA".into()], ..Default::default()
        };
        assert_eq!(classify(&report), Outcome::Incomplete);
        report.missing.reverse();
        assert!(repair_files(&report).is_none());
        report.corrupt[0] = "Data/abc".into();
        assert_eq!(repair_files(&report).unwrap(), ["Data/ab", "Data/abc", "Z"]);
        report.missing.swap(0, 1);
        assert_eq!(repair_files(&report).unwrap(), ["Data/ab", "Data/abc", "Z"]);
        for invalid in ["CON.txt", "path/entry.", "bad?name", "bad\u{7f}name"] {
            report.corrupt[0] = invalid.into();
            assert_eq!(classify(&report), Outcome::Incomplete);
        }
    }

    fn game(app_id: AppId, volume: &str) -> InstalledGame {
        let library = std::path::Path::new(if cfg!(windows) { "D:/" } else { "/" }).join(volume);
        InstalledGame {
            app_id,
            name: String::new(),
            install_dir: library.join("steamapps/common/item"),
            library,
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }
    }

    #[test]
    fn current_targets_exclude_unrelated_or_ambiguous_copies() {
        let mut games = vec![game(1, "one"), game(1, "two"), game(2, "two")];
        games[2].install_dir.set_file_name("other-game");
        games[1].state = InstallState::UpdateRequired;
        assert_eq!(manual_targets(1, &games).count(), 2);
        games.push(game(1, "one"));
        let only = manual_targets(1, &games).collect::<Vec<_>>();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].library, games[1].library);
        games[1].state = InstallState::Downloading;
        assert_eq!(manual_targets(1, &games).count(), 0);
        games[1].state = InstallState::Unknown;
        assert_eq!(manual_targets(1, &games).count(), 0);
    }

    #[test]
    fn uninstall_one_copy_reconciles_manifests_without_touching_the_other_library() {
        use std::{fs, hash::{BuildHasher, RandomState}, path::Path};

        // Atomically own a fresh fixture; never open the user's Steam roots.
        let nonce = RandomState::new().hash_one(std::process::id());
        let root = std::env::temp_dir().join(format!("aurora-local-uninstall-{nonce:016x}"));
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut b = builder;
            b.mode(0o700);
            b
        };
        builder.create(&root).unwrap();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let root = root.canonicalize().unwrap();

        fn fixture(root: &Path, id: AppId, folder: &str, marker: &[u8]) -> (std::path::PathBuf, Vec<u8>) {
            let apps = root.join("steamapps");
            let dir = apps.join("common").join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("marker"), marker).unwrap();
            let path = apps.join(format!("appmanifest_{id}.acf"));
            let acf = format!(r#""AppState" {{ "appid" "{id}" "name" "{folder}" "installdir" "{folder}" "StateFlags" "4" }}"#).into_bytes();
            fs::write(&path, &acf).unwrap();
            (path, acf)
        }

        let a = root.join("internal");
        let b = root.join("sd");
        let (selected_acf, _) = fixture(&a, 91001, "SharedName", b"origin");
        let (sibling_acf, sibling_contents) = fixture(&a, 91002, "SharedName-extra", b"sibling");
        let (second_acf, second_contents) = fixture(&b, 91001, "SharedName", b"second");
        let saves = [&a, &b].map(|lib| lib.join("steamapps/compatdata/91001/pfx/save"));
        for (i, save) in saves.iter().enumerate() {
            fs::create_dir_all(save.parent().unwrap()).unwrap();
            fs::write(save, [i as u8, 85]).unwrap();
        }
        let scan = || {
            let mut rows = crate::scan_library(&a);
            rows.extend(crate::scan_library(&b));
            rows
        };
        let before = scan();
        let targets: Vec<_> = manual_targets(91001, &before).collect();
        assert_eq!(targets.len(), 2);
        let selected = targets.iter().copied().find(|row| row.library == a).unwrap();
        let other_copy = targets.iter().copied().find(|row| row.library == b).unwrap();
        crate::manage::uninstall_fixture_copy(&root, selected, Some(other_copy)).unwrap();
        assert!(!selected.install_dir.exists() && !selected_acf.exists());
        assert_eq!(fs::read(sibling_acf).unwrap(), sibling_contents);
        assert_eq!(fs::read(second_acf).unwrap(), second_contents);
        assert_eq!(fs::read(a.join("steamapps/common/SharedName-extra/marker")).unwrap(), b"sibling");
        assert_eq!(fs::read(b.join("steamapps/common/SharedName/marker")).unwrap(), b"second");
        for (i, save) in saves.iter().enumerate() {
            assert_eq!(fs::read(save).unwrap(), [i as u8, 85]);
        }
        let after = scan();
        assert_eq!(after.len(), 2);
        let remaining: Vec<_> = manual_targets(91001, &after).map(|g| &g.library).collect();
        assert_eq!(remaining, vec![&b]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wave3_never_offer_another_apps_folder_or_a_parent_redirect_as_a_repair() {
        let mut a = game(91, "sd");
        let mut other = a.clone();
        other.app_id = 92;
        assert_eq!(manual_targets(91, &[a.clone(), other]).count(), 0);
        a.library.push("../sd");
        a.install_dir = a.library.join("steamapps/common/item");
        assert_eq!(manual_targets(91, &[a]).count(), 0);
        assert_eq!(manual_targets(0, &[game(0, "sd")]).count(), 0);
    }

    #[test]
    fn do_not_offer_mismatched_or_misleading_paths() {
        let mut games = vec![game(1, "one"), game(1, "two\nthree")];
        games[0].install_dir = games[1].install_dir.clone();
        assert_eq!(manual_targets(1, &games).count(), 0);
        assert_eq!(manual_targets(1, &[]).count(), 0);
    }

    #[test]
    fn classified_missing_file_is_distinct_from_an_unreadable_entry() {
        // The worker records a genuine NotFound by name. It does not put a
        // failed read in either the missing or the corrupt list.
        let mut report = VerifyReport {
            files: 3,
            ok: 1,
            missing: vec!["data/absent".into()],
            ..Default::default()
        };
        assert_eq!(classify(&report), Outcome::Incomplete);
        assert!(!report.healthy());
        assert!(repair_files(&report).is_none());

        // A separate, complete receipt with the same named issue can be
        // reviewed; incomplete work must not expose this partial list.
        report.ok = 2;
        assert_eq!(classify(&report), Outcome::NeedsReview(1));
        assert!(!report.healthy());
        assert_eq!(repair_files(&report).unwrap(), ["data/absent"]);
        report.cancelled = true;
        assert_eq!(classify(&report), Outcome::Cancelled);
        assert!(!report.healthy());
        assert!(repair_files(&report).is_none());
    }

    #[test]
    fn completed_zero_byte_entry_requires_a_counted_file() {
        // Each report here can come from a worker with 0 of 0 bytes.
        // Exact EOF on a real manifest entry is not the same as no entries
        // in the directory, or an unreadable zero-length entry.
        let empty = VerifyReport::default();
        let unreadable = VerifyReport {
            files: 1,
            ..Default::default()
        };
        let checked = VerifyReport {
            files: 1,
            ok: 1,
            ..Default::default()
        };
        for report in [empty, unreadable] {
            assert_eq!(classify(&report), Outcome::Incomplete);
            assert!(!report.healthy());
            assert!(repair_files(&report).is_none());
        }
        assert_eq!(classify(&checked), Outcome::Passed);
        assert!(checked.healthy());
        assert!(repair_files(&checked).unwrap().is_empty());

        let cancelled = VerifyReport {
            cancelled: true,
            ..checked
        };
        assert_eq!(classify(&cancelled), Outcome::Cancelled);
        assert!(!cancelled.healthy());
        assert!(repair_files(&cancelled).is_none());
    }

    #[test]
    fn empty_manifest_never_passes_or_produces_repair_files() {
        let empty = VerifyReport::default();
        assert_eq!(classify(&empty), Outcome::Incomplete);
        assert!(repair_files(&empty).is_none());

        let stray_ok = VerifyReport { files: 0, ok: 1, ..Default::default() };
        assert_eq!(classify(&stray_ok), Outcome::Incomplete);
        assert!(repair_files(&stray_ok).is_none());

        let stray_missing = VerifyReport { files: 0, missing: vec!["bin/app".into()], ..Default::default() };
        assert_eq!(classify(&stray_missing), Outcome::Incomplete);
        assert!(repair_files(&stray_missing).is_none());

        let cancelled_empty = VerifyReport { files: 0, cancelled: true, ..Default::default() };
        assert_eq!(classify(&cancelled_empty), Outcome::Cancelled);
        assert!(repair_files(&cancelled_empty).is_none());
    }
}
