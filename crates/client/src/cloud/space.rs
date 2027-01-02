//! Local restore preflight. Download temporaries live next to their final
//! saves until the entire batch can be published. Rollback copies live below
//! the local application state directory, which can be on a different mount.
use model::RestoreSpace;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Piece {
    selection: Option<String>,
    path: PathBuf,
    incoming: Option<u64>,
    backup: Option<u64>,
}

#[derive(Default)]
pub(super) struct Batch(Vec<Piece>);

// Live, actor-internal preflight only. Never exported in the opaque review
// receipt, logged, persisted, or shared with another account.
pub(super) struct Observation {
    parent_devices: BTreeMap<PathBuf, u64>,
    totals: BTreeMap<u64, (u64, u64)>,
}

impl Observation {
    pub(super) fn summary(&self) -> RestoreSpace {
        // A volume with no payload bytes is not the capacity-limiting
        // volume if another volume needs staging or rollback bytes. Retain
        // its exact observation for identity, permissions and shared-volume
        // minima; only deprioritize a *zero total* in the display summary.
        self.totals.values().min_by_key(|&&(need, free)| (need == 0, i128::from(free) - i128::from(need)))
            .map_or(RestoreSpace::Unknown, |&(required, available)| RestoreSpace::Measured { required, available })
    }

    pub(super) fn materially_differs(&self, fresh: &Self) -> bool {
        if self.parent_devices != fresh.parent_devices || self.totals.len() != fresh.totals.len()
            || self.totals.iter().any(|(id, &(need, free))| {
                fresh.totals.get(id).is_none_or(|&(next_need, next_free)| {
                    need != next_need || (free < need) != (next_free < next_need)
                })
            })
        {
            return true;
        }
        // Match the frontend's minimum material delta: one human-readable
        // capacity display step, never below one 4 KiB block. Use the last
        // actually reviewed observation, not a drifting adjacent sample.
        match (self.summary(), fresh.summary()) {
            (RestoreSpace::Measured { required: need, available: free },
             RestoreSpace::Measured { required: next_need, available: next_free }) => {
                let mut unit = 1u64;
                while unit < (1 << 40) && free.max(next_free) / unit >= 1024 {
                    unit *= 1024;
                }
                need != next_need || free.abs_diff(next_free) >= (unit / 10).max(4096)
            }
            (a, b) => a != b,
        }
    }
}

impl Batch {
    pub(super) fn add(
        &mut self,
        selection: Option<&str>,
        path: &Path,
        incoming: Option<u64>,
        backup: Option<u64>,
    ) {
        self.0.push(Piece {
            selection: selection.map(str::to_owned),
            path: path.to_path_buf(),
            incoming,
            backup,
        });
    }

    // Keep ordinary downloads even when the user chooses local for some
    // individual conflicts. Their temporaries are staged in this same batch.
    #[cfg(test)]
    fn select(&mut self, names: &[String]) {
        self.0
            .retain(|p| p.selection.as_ref().is_none_or(|n| names.contains(n)));
    }

    pub(super) async fn measure(self, account: u64, app: model::AppId, selected: Option<&[String]>)
        -> (Option<Observation>, RestoreSpace)
    {
        let selected = selected.map(<[String]>::to_vec);
        tokio::task::spawn_blocking(move || {
            let backups = crate::store::local_data_dir_for_read()
                .join("cloud-backups")
                .join(app.to_string());
            // An existing journal may reuse a previously paid-for copy. Only
            // the verified journal path can price such a backup. This need
            // not prevent measuring a selected plan with no replacements.
            let defer_rollback = self.0.iter().any(|e| e.backup.is_some()) && {
                let journal = backups.join(format!("retry-download-{account}.json"));
                !matches!(std::fs::symlink_metadata(journal),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            };
            self.observe_selection(&backups, selected.as_deref(), defer_rollback, volume)
        })
        .await
        .unwrap_or((None, RestoreSpace::Unknown))
    }

    fn observe_selection(
        &self,
        backups: &Path,
        selected: Option<&[String]>,
        defer_rollback: bool,
        mut sample: impl FnMut(&Path, bool) -> Option<(u64, u64)>,
    ) -> (Option<Observation>, RestoreSpace) {
        // Price both the full visible plan and the actual selected subset
        // from the same parent observations. Never mistake a per-file subset
        // for a changed full review or repeat an equivalent capability probe.
        let mut samples = BTreeMap::<(PathBuf, bool), Option<(u64, u64)>>::new();
        let mut sample_once = |parent: &Path, exists: bool| {
            // Success on the exact parent also serves a subset which permits
            // fallback. A failure to measure the exact parent does not prove
            // that an ancestor cannot be measured for a new-file-only subset.
            if !exists {
                if let Some(&Some(value)) = samples.get(&(parent.to_path_buf(), true)) {
                    return Some(value);
                }
            }
            *samples.entry((parent.to_path_buf(), exists))
                .or_insert_with(|| sample(parent, exists))
        };
        let shown = self.observe_plan(backups, None, defer_rollback, &mut sample_once);
        let actual = if let Some(names) = selected.filter(|names| self.0.iter().any(|p| {
            p.selection.as_ref().is_some_and(|name| !names.contains(name))
        })) {
            self.observe_plan(backups, Some(names), defer_rollback, &mut sample_once)
                .as_ref().map_or(RestoreSpace::Unknown, Observation::summary)
        } else {
            shown.as_ref().map_or(RestoreSpace::Unknown, Observation::summary)
        };
        (shown, actual)
    }

    #[cfg(test)]
    fn observe(
        &self,
        backups: &Path,
        sample: impl FnMut(&Path, bool) -> Option<(u64, u64)>,
    ) -> Option<RestoreSpace> {
        self.observe_plan(backups, None, false, sample).map(|observation| observation.summary())
    }

    fn observe_plan(
        &self,
        backups: &Path,
        selected: Option<&[String]>,
        defer_rollback: bool,
        mut sample: impl FnMut(&Path, bool) -> Option<(u64, u64)>,
    ) -> Option<Observation> {
        let pieces = self.0.iter().filter(|p| {
            selected.is_none_or(|names| p.selection.as_ref().is_none_or(|n| names.contains(n)))
        });
        // Do not publish a measured shortage for an impossible download plan.
        // This is the same local-target check used before transfer, applied
        // separately to the full preview and to the chosen subset. Do not
        // merge colliding files or weaken the final download/upload check.
        if !super::separate_destinations(pieces.clone().map(|p| p.path.as_path()), std::iter::empty()) {
            return None;
        }
        // Only a plan that actually needs a rollback copy inherits the
        // journal's uncertainty. New companions still stage their incoming
        // bytes, even when no selected target overwrites an existing save.
        if defer_rollback && pieces.clone().any(|p| p.backup.is_some()) {
            return None;
        }
        // Count bytes without assuming that equal amounts of free space
        // identify the same volume, or that replacing an old file frees it now.
        let mut parents = BTreeMap::<PathBuf, (u64, bool)>::new();
        for p in pieces {
            let parent = p.path.parent().unwrap_or(Path::new(""));
            let dest = parents.entry(parent.to_path_buf()).or_default();
            dest.0 = dest.0.checked_add(p.incoming?)?;
            dest.1 |= p.backup.is_some();
            if let Some(size) = p.backup {
                let rollback = parents.entry(backups.to_owned()).or_default();
                rollback.0 = rollback.0.checked_add(size)?;
            }
        }
        let mut totals = BTreeMap::<u64, (u64, u64)>::new();
        let mut parent_devices = BTreeMap::new();
        for (parent, (need, exists)) in parents {
            let (id, free) = sample(&parent, exists)?;
            parent_devices.insert(parent, id);
            let entry = totals.entry(id).or_insert((0, free));
            entry.0 = entry.0.checked_add(need)?;
            entry.1 = entry.1.min(free);
        }
        (!totals.is_empty()).then_some(Observation { parent_devices, totals })
    }
}

#[cfg(unix)]
fn volume(parent: &Path, must_exist: bool) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    if !parent.is_absolute() {
        return None;
    }
    for path in parent.ancestors() {
        let before = match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => m,
            Err(e) if !must_exist && e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return None,
        };
        let available = fs4::available_space(path).ok()?;
        let after = std::fs::symlink_metadata(path).ok()?;
        if after.is_dir() && (before.dev(), before.ino()) == (after.dev(), after.ino()) {
            return Some((before.dev(), available));
        }
        return None;
    }
    None
}

// A free-byte count without a stable device ID cannot be combined safely.
#[cfg(not(unix))]
fn volume(_: &Path, _: bool) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Batch {
        let mut b = Batch::default();
        b.add(Some("one"), Path::new("a/x"), Some(60), Some(30));
        b.add(Some("two"), Path::new("b/y"), Some(20), Some(10));
        b.add(None, Path::new("a/z"), Some(5), None);
        b
    }

    #[test]
    fn same_device_keeps_staging_and_rollback_live_together() {
        let mut reads = 0;
        let state = example().observe(Path::new("local-data"), |p, must_exist| {
            reads += 1;
            assert_eq!(must_exist, p != Path::new("local-data"));
            Some((7, if reads == 1 { 124 } else { 126 }))
        });
        assert_eq!(reads, 3);
        assert_eq!(
            state,
            Some(RestoreSpace::Measured {
                required: 125,
                available: 124
            })
        );
        assert!(state.unwrap().insufficient());
    }

    #[test]
    fn m42i_two_libraries_share_one_volume_at_exact_and_one_byte_boundaries() {
        let a = Path::new("fixture/library-a/game");
        let b = Path::new("fixture/library-b/game");
        let backups = Path::new("fixture/rollback");
        let large = 1u64 << 60;
        let required = large + 257;
        let mut batch = Batch::default();
        batch.add(Some("a"), &a.join("slot"), Some(large), Some(11));
        batch.add(Some("b"), &b.join("slot"), Some(257), None);

        let measure = |free, b_device| {
            batch.observe_selection(backups, None, false, |p, _| {
                if p == a { Some((7, required)) }
                else if p == b { Some((b_device, free)) }
                else if p == backups { Some((8, 12)) }
                else { panic!("unexpected restore location") }
            })
        };
        let (exact, space) = measure(required, 7);
        assert_eq!(space, RestoreSpace::Measured { required, available: required });
        assert!(!space.insufficient());
        let exact = exact.unwrap();

        // Per-directory capacity can differ between observations; when they
        // share a device, retain the smaller free-space sample for the total.
        let (short, space) = measure(required - 1, 7);
        assert_eq!(space, RestoreSpace::Measured { required, available: required - 1 });
        assert!(space.insufficient());
        assert!(exact.materially_differs(&short.unwrap()));

        // Same paths, same free-byte counts, but a new device for library B
        // invalidates the earlier confirmation even when the new plan fits.
        let (moved, space) = measure(required, 9);
        assert!(!space.insufficient());
        assert!(exact.materially_differs(&moved.unwrap()));

        let (shown, actual) = batch.observe_selection(backups, None, false, |p, _| {
            (p != b).then_some((7, required))
        });
        assert!(shown.is_none());
        assert_eq!(actual, RestoreSpace::Unknown);
    }

    #[test]
    fn independent_backup_device_and_space_shrink_on_confirmation() {
        for free in [40, 39] {
            let state = example()
                .observe(Path::new("local-data"), |_, exists| {
                    Some(if exists { (7, 100) } else { (8, free) })
                })
                .unwrap();
            assert_eq!(
                state,
                RestoreSpace::Measured {
                    required: 40,
                    available: free
                }
            );
            assert_eq!(state.insufficient(), free == 39);
        }
    }

    #[test]
    fn per_file_selection_includes_companion_transfers() {
        let mut b = example();
        b.select(&["two".into()]);
        assert_eq!(
            b.observe(Path::new("local-data"), |_, _| Some((9, 35))),
            Some(RestoreSpace::Measured {
                required: 35,
                available: 35
            })
        );
    }

    #[test]
    fn capacity_noise_keeps_confirmation_but_shortage_important_changes_and_remount_do_not() {
        let observe = |a_free, other_free, a_dev, other_dev| {
            example().observe_plan(Path::new("local-data"), None, false, |p, _| {
                Some(if p == Path::new("a") || p == Path::new("b") { (a_dev, a_free) } else { (other_dev, other_free) })
            }).unwrap()
        };
        let same = observe(126, 130, 7, 7);
        assert!(!same.materially_differs(&observe(125, 130, 7, 7)));
        assert!(same.materially_differs(&observe(124, 130, 7, 7)), "one byte matters if insufficient");
        // 126 reviewed bytes plus exactly one 4 KiB block makes a
        // material change; even a 4095-byte difference is still noise.
        assert!(!same.materially_differs(&observe(4221, 4300, 7, 7)), "below the 4 KiB floor");
        assert!(same.materially_differs(&observe(4222, 4300, 7, 7)), "material displayed capacity");
        let across = observe(100, 45, 7, 8);
        assert!(!across.materially_differs(&observe(8192, 45, 7, 8)), "unrelated volume not limiting");
        assert!(observe(8192, 45, 7, 8).materially_differs(&observe(8192, 4141, 7, 8)),
            "a 4 KiB change on the limiting backup volume is material");
        assert!(across.materially_differs(&observe(100, 39, 7, 8)), "backup shortage");
        let already_short = observe(85, 30, 7, 8);
        let both_short = observe(84, 30, 7, 8);
        assert_eq!(already_short.summary(), both_short.summary());
        assert!(already_short.materially_differs(&both_short), "a second volume goes short before the displayed summary changes");
        assert!(across.materially_differs(&observe(100, 45, 7, 9)), "same values on a replaced volume");
        assert!(across.materially_differs(&observe(100, 45, 7, 7)), "different grouping");
    }

    #[test]
    fn exact_review_carries_measured_unknown_transitions_without_cross_account_reuse() {
        use super::super::{CloudConflict, CloudReport, RemoteFile, Review, Target};
        use std::sync::Arc;

        let target = Target {
            app_id: 7, steam_id: 17, install_dir: "fixture/a".into(),
            steam_root: None, config: None, cell_id: 0, prefix_user: None,
        };
        let row = CloudConflict { name: "slot".into(), local_time: 1, local_size: 8,
            cloud_time: 2, cloud_size: 8 };
        let remote = RemoteFile { raw: "slot".into(), sha: "b".repeat(40),
            time: 2, size: 8, size_reported: true };
        let publish = |observation| {
            let mut initial = Review::new(&target, None, None);
            assert!(initial.observe(&row, Path::new("fixture/a/slot"), &"a".repeat(40),
                &remote, None, &[]));
            assert!(!initial.record_restore_observation(observation));
            let mut report = CloudReport { app_id: 7, conflicts: vec![row.clone()], ..Default::default() };
            let reviewed = initial.publish(&mut report).unwrap();
            (reviewed, report)
        };
        let observation = || example().observe_plan(Path::new("local-data"), None, false, |_, _| Some((7, 126)));
        let (reviewed, report) = publish(observation());
        assert_eq!(report.restore_space(), Some(RestoreSpace::Measured { required: 125, available: 126 }));
        let mut answer = Review::new(&target, Some(reviewed), report.review.as_ref());
        assert!(answer.record_restore_observation(None), "known to unknown must refresh");

        let (reviewed, report) = publish(None);
        assert_eq!(report.restore_space(), Some(RestoreSpace::Unknown));
        let mut answer = Review::new(&target, Some(reviewed), report.review.as_ref());
        assert!(!answer.record_restore_observation(None), "stable advisory unknown");

        let (reviewed, report) = publish(None);
        let mut answer = Review::new(&target, Some(reviewed), report.review.as_ref());
        assert!(answer.record_restore_observation(observation()), "unknown to known must refresh");

        let (reviewed, _) = publish(observation());
        let mut answer = Review::new(&target, Some(reviewed), Some(&Arc::new(())));
        assert!(!answer.record_restore_observation(None), "foreign token did not carry capacity");
        let (reviewed, report) = publish(observation());
        let other = Target { steam_id: 18, ..target };
        let mut answer = Review::new(&other, Some(reviewed), report.review.as_ref());
        assert!(!answer.record_restore_observation(None), "foreign account did not carry capacity");
    }

    #[test]
    fn full_review_and_selected_restore_share_the_same_volume_observations() {
        let mut reads = BTreeMap::new();
        let (shown, selected) = example().observe_selection(Path::new("local-data"), Some(&["two".into()]), false, |p, _| {
            *reads.entry(p.to_owned()).or_insert(0) += 1;
            Some((7, 60))
        });
        assert_eq!(reads.len(), 3);
        assert!(reads.into_values().all(|n| n == 1));
        assert_eq!(shown.unwrap().summary(), RestoreSpace::Measured { required: 125, available: 60 });
        assert_eq!(selected, RestoreSpace::Measured { required: 35, available: 60 });
        assert!(!selected.insufficient());
    }


    #[test]
    fn m43h_duplicate_destinations_do_not_publish_a_false_shortage() {
        let mut batch = Batch::default();
        // Two conflict names resolve to one file; the ordinary download has
        // its own target and remains in the selected restore.
        batch.add(Some("alpha"), Path::new("game/state"), Some(50), Some(35));
        batch.add(Some("alias"), Path::new("game/state"), Some(50), Some(35));
        batch.add(None, Path::new("game/companion"), Some(5), None);
        let sample = |_: &Path, _| Some((3, 90));
        let backups = Path::new("rollback");
        let (preview, all) = batch.observe_selection(backups, None, false, sample);
        assert!(preview.is_none(), "overlapping targets must not be priced");
        assert_eq!(all, RestoreSpace::Unknown);
        let (preview, selected) =
            batch.observe_selection(backups, Some(&["alias".into()]), false, sample);
        assert!(preview.is_none(), "choosing a valid subset does not certify the full preview");
        assert_eq!(selected, RestoreSpace::Measured { required: 90, available: 90 });
        assert!(!selected.insufficient());
        let (_, short) = batch.observe_selection(backups, Some(&["alpha".into()]), false, |_, _| Some((3, 89)));
        assert_eq!(short, RestoreSpace::Measured { required: 90, available: 89 });
        assert!(short.insufficient(), "one byte still matters for a valid subset");
    }

    #[test]
    fn m43h_file_directory_collision_is_not_a_capacity_witness_in_either_order() {
        let backups = Path::new("rollback");
        for paths in [["game/state", "game/state/slot"], ["game/state/slot", "game/state"]] {
            let mut batch = Batch::default();
            batch.add(Some("selected"), Path::new(paths[0]), Some(20), None);
            batch.add(None, Path::new(paths[1]), Some(30), None);

            let reads = std::cell::Cell::new(0);
            let (preview, selected) = batch.observe_selection(backups, Some(&["selected".into()]), false, |_, _| {
                reads.set(reads.get() + 1);
                Some((17, 40))
            });
            assert!(preview.is_none()); // Mandatory companion is not filtered.
            assert_eq!(selected, RestoreSpace::Unknown);
            assert_eq!(reads.get(), 0, "reject the impossible plan before probing space");
        }
    }

    #[test]
    fn m43h_verified_capacity_uses_staged_and_backup_bytes_without_wrap_or_credit() {
        let mut batch = Batch::default();
        let a = Path::new("library-a/state");
        let b = Path::new("library-b/state");
        let backups = Path::new("rollback");
        // Model a large logical replacement with no assumption about sparse
        // extent reuse or old bytes becoming free before publication.
        batch.add(None, a, Some(10), Some(u64::MAX - 20));
        batch.add(None, b, Some(10), None);
        let exact = batch.observe_plan(backups, None, false, |_, _| Some((3, u64::MAX))).unwrap();
        assert_eq!(exact.summary(), RestoreSpace::Measured { required: u64::MAX, available: u64::MAX });
        let short = batch.observe_plan(backups, None, false, |p, _| {
            Some((3, if p == backups { u64::MAX - 1 } else { u64::MAX }))
        }).unwrap();
        assert!(short.summary().insufficient());
        assert!(exact.materially_differs(&short), "same-volume one-byte shortage invalidates the receipt");

        batch.add(None, Path::new("library-c/companion"), Some(1), None);
        assert_eq!(batch.observe(backups, |_, _| Some((3, u64::MAX))), None,
            "unrepresentable same-volume total cannot turn into a low measured requirement");
        let alternate = batch.observe(backups, |p, _| Some((if p == Path::new("library-c") { 4 } else { 3 }, u64::MAX)));
        assert_eq!(alternate, Some(RestoreSpace::Measured { required: u64::MAX, available: u64::MAX }));
        assert_eq!(batch.observe(backups, |p, _| (p != backups).then_some((3, u64::MAX))), None,
            "unavailable rollback volume cannot reuse an older reading");
    }

    #[test]
    fn unknown_sizes_or_mounts_do_not_invent_capacity() {
        let backup = Path::new("local-data");
        assert_eq!(example().observe(backup, |_, _| None), None);
        for size in [None, Some(u64::MAX)] {
            let mut b = example();
            b.add(None, Path::new("b/missing"), size, None);
            assert_eq!(b.observe(backup, |_, _| Some((1, u64::MAX))), None);
        }
    }

    #[test]
    fn m44g_equal_volume_totals_do_not_mask_swapped_mounts_or_unknown_unselected_parent() {
        let a = Path::new("fixture/a");
        let b = Path::new("fixture/b");
        let c = Path::new("fixture/companion");
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        batch.add(Some("alpha"), &a.join("slot"), Some(50), Some(10));
        batch.add(Some("beta"), &b.join("slot"), Some(50), Some(10));
        batch.add(None, &c.join("ordinary"), Some(5), None);

        // Equal aggregate requirements and free space do not identify which
        // parent was on which device. Both mounts can swap in one refresh.
        let sample_both = |swapped| {
            batch.observe_plan(backups, None, false, |p, _| {
                Some(if p == a { (if swapped { 8 } else { 7 }, 50) }
                    else if p == b { (if swapped { 7 } else { 8 }, 50) }
                    else if p == c { (9, 5) }
                    else if p == backups { (10, 20) }
                    else { panic!("unexpected restore location") })
            }).unwrap()
        };
        let reviewed = sample_both(false);
        let replaced = sample_both(true);
        assert_eq!(reviewed.totals, replaced.totals);
        assert_eq!(reviewed.summary(), replaced.summary());
        assert!(reviewed.materially_differs(&replaced), "equal per-device totals cannot certify swapped destination mounts");
        assert!(!reviewed.materially_differs(&sample_both(false)));

        // Unknown unselected parent invalidates the full preview, not the
        // price of a valid selected subset. Duplicate names are membership,
        // not two copies; mandatory ordinary transfers remain present.
        let names = ["alpha".into(), "alpha".into()];
        for free in [10, 9] {
            let mut reads = BTreeMap::new();
            let (shown, actual) = batch.observe_selection(backups, Some(&names), false, |p, exists| {
                *reads.entry(p.to_owned()).or_insert(0) += 1;
                assert_eq!(exists, p == a || p == b);
                if p == b { None }
                else if p == a { Some((7, 51)) }
                else if p == c { Some((9, 6)) }
                else if p == backups { Some((10, free)) }
                else { panic!("unexpected restore location") }
            });
            assert!(shown.is_none());
            assert_eq!(actual, RestoreSpace::Measured { required: 10, available: free });
            assert_eq!(actual.insufficient(), free == 9);
            assert_eq!(reads.len(), 4);
            assert!(reads.into_values().all(|n| n == 1), "selected retry must reuse the full-plan samples");
        }
        let (shown, actual) = batch.observe_selection(backups, Some(&names), false, |p, _| {
            (p != b && p != backups).then_some((7, u64::MAX))
        });
        assert!(shown.is_none());
        assert_eq!(actual, RestoreSpace::Unknown, "missing required rollback capacity cannot reuse an earlier sample");
    }

    #[test]
    fn m44g_overflowing_full_preview_does_not_poison_exact_selected_same_volume_cost() {
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        batch.add(Some("alpha"), Path::new("fixture/a/slot"), Some(u64::MAX - 15), Some(11));
        batch.add(Some("beta"), Path::new("fixture/b/slot"), Some(1), None);
        batch.add(None, Path::new("fixture/c/ordinary"), Some(4), None);
        let names = ["alpha".into(), "alpha".into()];
        for free in [u64::MAX, u64::MAX - 1] {
            let mut reads = BTreeMap::new();
            let (shown, actual) = batch.observe_selection(backups, Some(&names), false, |p, _| {
                *reads.entry(p.to_owned()).or_insert(0) += 1;
                Some((7, if p == backups { free } else { u64::MAX }))
            });
            assert!(shown.is_none(), "a full price larger than u64::MAX must stay unknown");
            assert_eq!(actual, RestoreSpace::Measured { required: u64::MAX, available: free });
            assert_eq!(actual.insufficient(), free == u64::MAX - 1);
            assert_eq!(reads.len(), 4);
            assert!(reads.into_values().all(|n| n == 1));
        }
    }

    #[test]
    fn selected_new_files_can_price_an_ancestor_after_the_same_parent_fails_exact_probe() {
        let parent = Path::new("fixture/shared");
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        batch.add(Some("replace"), &parent.join("existing"), Some(50), Some(35));
        batch.add(None, &parent.join("ordinary"), Some(5), None);
        batch.add(Some("cloud-only"), &parent.join("new"), Some(7), None);
        let selected = vec!["cloud-only".into(), "cloud-only".into()];

        for (free, expected) in [
            (Some(12), RestoreSpace::Measured { required: 12, available: 12 }),
            (Some(11), RestoreSpace::Measured { required: 12, available: 11 }),
            (None, RestoreSpace::Unknown),
        ] {
            let mut parent_reads = Vec::new();
            let (shown, actual) = batch.observe_selection(backups, Some(&selected), false, |path, must_exist| {
                if path == backups {
                    assert!(!must_exist);
                    return Some((3, u64::MAX));
                }
                assert_eq!(path, parent);
                parent_reads.push(must_exist);
                if must_exist { None } else { free.map(|available| (3, available)) }
            });
            assert!(shown.is_none(), "a fallback cannot certify the full review");
            assert_eq!(actual, expected);
            assert_eq!(actual.insufficient(), free == Some(11));
            assert_eq!(parent_reads, [true, false]);
        }

        // A valid exact reading is reused; it does not permit a second,
        // potentially larger free-space snapshot for the selected files.
        let mut reads = 0;
        let (shown, actual) = batch.observe_selection(backups, Some(&selected), false, |path, must_exist| {
            if path == backups {
                return Some((3, 20));
            }
            assert_eq!(path, parent);
            assert!(must_exist);
            reads += 1;
            Some((3, 11))
        });
        assert_eq!(shown.unwrap().summary(), RestoreSpace::Measured { required: 97, available: 11 });
        assert_eq!(actual, RestoreSpace::Measured { required: 12, available: 11 });
        assert_eq!(reads, 1);

        // Keeping the replacement selected is not permitted to guess its
        // exact destination capacity from an ancestor.
        let selected = vec!["replace".into()];
        let (shown, actual) = batch.observe_selection(backups, Some(&selected), false, |path, must_exist| {
            if path == backups {
                return Some((3, 100));
            }
            assert_eq!(path, parent);
            assert!(must_exist);
            None
        });
        assert!(shown.is_none());
        assert_eq!(actual, RestoreSpace::Unknown);
    }
    #[test]
    fn m48u_retry_journal_does_not_hide_a_new_only_selected_plan() {
        let replacements = Path::new("fixture/replacements");
        let new_files = Path::new("fixture/new");
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        batch.add(Some("replace"), &replacements.join("old"), Some(20), Some(12));
        batch.add(None, &new_files.join("companion"), Some(5), None);
        batch.add(Some("new"), &new_files.join("slot"), Some(7), None);
        let selected = ["new".to_owned()];

        // An unpriced rollback in the full preview does not hide a real
        // shortage in the new-file-only answer. Every recheck samples fresh.
        for (free, expected) in [
            (Some(11), RestoreSpace::Measured { required: 12, available: 11 }),
            (None, RestoreSpace::Unknown),
            (Some(12), RestoreSpace::Measured { required: 12, available: 12 }),
        ] {
            let mut reads = 0;
            let (shown, actual) = batch.observe_selection(backups, Some(&selected), true, |p, must_exist| {
                assert_eq!(p, new_files, "the discarded replacement and its rollback were not probed");
                assert!(!must_exist);
                reads += 1;
                free.map(|available| (7, available))
            });
            assert!(shown.is_none(), "the unpriced whole plan stays unknown");
            assert_eq!(actual, expected);
            assert_eq!(actual.insufficient(), free == Some(11));
            assert_eq!(reads, 1);
        }

        // Choosing any overwrite, even with ample destination capacity, must not
        // invent a price; the verified journal must still decide reuse.
        let selected = ["replace".to_owned(), "new".to_owned()];
        let (shown, actual) = batch.observe_selection(backups, Some(&selected), true, |_, _| {
            panic!("neither identical whole plan can be priced with an unverified journal")
        });
        assert!(shown.is_none());
        assert_eq!(actual, RestoreSpace::Unknown);

        // With no indicated journal, the complete plan and selected-only
        // plan use shared current observations, not a cached retry reading.
        let selected = ["new".to_owned()];
        let (shown, actual) = batch.observe_selection(backups, Some(&selected), false, |_, _| Some((7, 44)));
        assert_eq!(shown.unwrap().summary(), RestoreSpace::Measured { required: 44, available: 44 });
        assert_eq!(actual, RestoreSpace::Measured { required: 12, available: 44 });
    }


    #[test]
    fn m49w_zero_byte_only_volume_does_not_hide_the_actual_positive_requirement() {
        let data = Path::new("fixture/data");
        let empty = Path::new("fixture/empty");
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        // Existing zero-byte save still needs a rollback entry and exact
        // destination identity; its separate volume has no payload bytes.
        batch.add(Some("empty"), &empty.join("slot"), Some(0), Some(0));
        batch.add(None, &data.join("companion"), Some(7), None);
        batch.add(Some("new"), &data.join("slot"), Some(5), None);
        let selected = ["new".to_owned()];
        let measure = |free, zero_free, target_id| {
            batch.observe_selection(backups, Some(&selected), false, |p, must_exist| {
                if p == empty { assert!(must_exist); Some((target_id, zero_free)) }
                else if p == backups { assert!(!must_exist); Some((2,0)) }
                else if p == data { assert!(!must_exist); Some((3, free)) }
                else { panic!("unexpected parent") }
            })
        };
        for free in [11,12,13,64] {
            let (full, actual) = measure(free,0,1);
            let full = full.unwrap();
            assert_eq!(full.totals.get(&1),Some(&(0,0)));
            assert_eq!(full.totals.get(&2),Some(&(0,0)));
            let expected = RestoreSpace::Measured { required:12, available:free };
            assert_eq!(full.summary(),expected,"zero-only volume must not conceal positive bytes");
            assert_eq!(actual,expected);
            assert_eq!(full.summary().insufficient(),free < 12);
        }
        let reviewed = measure(64,0,1).0.unwrap();
        assert!(!reviewed.materially_differs(&measure(64,4096,1).0.unwrap()),
            "only a zero-byte-volume's available bytes changed");
        assert!(reviewed.materially_differs(&measure(64,0,4).0.unwrap()),
            "zero payload does not erase required parent identity");
        assert!(reviewed.materially_differs(&measure(11,0,1).0.unwrap()));
    }

    #[test]
    fn m49w_empty_only_and_unknown_or_journal_blocking_semantics_are_unchanged() {
        let target = Path::new("fixture/empty");
        let backups = Path::new("fixture/rollback");
        let mut batch = Batch::default();
        batch.add(Some("empty"), &target.join("old"), Some(0), Some(0));
        let mut calls = Vec::new();
        let (full, actual) = batch.observe_selection(backups, None, false, |p, exists| {
            calls.push((p.to_owned(), exists));
            Some(if p == target { (1,0) } else { (2,7) })
        });
        assert_eq!(calls.len(),2);
        assert!(calls.contains(&(target.to_owned(),true)));
        assert!(calls.contains(&(backups.to_owned(),false)));
        let expected = RestoreSpace::Measured{required:0,available:0};
        assert_eq!(full.unwrap().summary(),expected);
        assert_eq!(actual,expected);
        assert!(!actual.insufficient());

        let (full, actual) = batch.observe_selection(backups,None,false,|p,_| {
            (p != target).then_some((2, 0))
        });
        assert!(full.is_none());
        assert_eq!(actual,RestoreSpace::Unknown,"zero-byte replacement is not permission to bypass exact target observation");
        let (full, actual) = batch.observe_selection(backups,None,true,|_,_| {
            panic!("unknown journal must not attempt to price zero-sized replacement")
        });
        assert!(full.is_none());
        assert_eq!(actual,RestoreSpace::Unknown);

        // A zero-byte entry on the *same* volume still contributes its
        // lower free-space reading to the actual staged positive bytes.
        batch.add(None, Path::new("fixture/data/ordinary"), Some(9), None);
        let (full, actual) = batch.observe_selection(backups,None,false,|p,_| {
            Some((7,if p == target {8} else {9}))
        });
        assert_eq!(full.unwrap().summary(),RestoreSpace::Measured{required:9,available:8});
        assert!(actual.insufficient());
    }


    #[test]
    fn m53s_capacity_refresh_compares_to_the_reviewed_snapshot_not_adjacent_samples() {
        use super::super::{CloudConflict, CloudReport, RemoteFile, Review, Target};

        let a = Path::new("fixture/library-a");
        let b = Path::new("fixture/library-b");
        let backups = Path::new("fixture/rollback");
        // Above f64's exact integer range: keep the three-byte companion
        // and the final one-byte shortage, even as multiple probes differ.
        let incoming = 1u64 << 54;
        let required = incoming + 3;
        let step = (1u64 << 40) / 10;
        let mut batch = Batch::default();
        batch.add(Some("alpha"), &a.join("slot"), Some(incoming), Some(97));
        batch.add(None, &b.join("companion"), Some(3), None);
        let names = ["alpha".to_owned()];
        let measure = |available: Option<u64>, b_volume| {
            batch.observe_selection(backups, Some(&names), false, |path, _| {
                if path == a {
                    Some((7, required + 3 * step))
                } else if path == b {
                    available.map(|free| (b_volume, free))
                } else if path == backups {
                    Some((8, 97 + 4 * step))
                } else {
                    panic!("unexpected restore parent");
                }
            })
        };
        let (old, old_space) = measure(Some(required + step), 7);
        let (quiet, quiet_space) = measure(Some(required + step / 2), 7);
        let (exact, exact_space) = measure(Some(required), 7);
        let (old, quiet, exact) = (old.unwrap(), quiet.unwrap(), exact.unwrap());
        assert_eq!(old_space, old.summary());
        assert_eq!(quiet_space, quiet.summary());
        assert!(!old.materially_differs(&quiet));
        assert!(!quiet.materially_differs(&exact));
        assert_eq!(exact_space, RestoreSpace::Measured { required, available: required });
        assert!(!exact_space.insufficient());

        let target = Target {
            app_id: 7, steam_id: 17, install_dir: a.to_owned(),
            steam_root: None, config: None, cell_id: 0, prefix_user: None,
        };
        let row = CloudConflict {
            name: "alpha".into(), local_time: 1, local_size: 97,
            cloud_time: 2, cloud_size: incoming,
        };
        let remote = RemoteFile {
            raw: row.name.clone(), sha: "b".repeat(40), time: 2,
            size: incoming, size_reported: true,
        };
        let mut review = Review::new(&target, None, None);
        assert!(review.observe(&row, &a.join("slot"), &"a".repeat(40), &remote, None, &[]));
        assert!(!review.record_restore_observation(Some(old)));
        let mut report = CloudReport { app_id: 7, conflicts: vec![row], ..Default::default() };
        let reviewed = review.publish(&mut report).unwrap();
        assert_eq!(report.restore_space(), Some(old_space));
        let mut retry = Review::new(&target, Some(reviewed), report.review.as_ref());
        assert!(!retry.record_restore_observation(Some(quiet)), "one quiet refresh must not rearm");
        assert!(retry.record_restore_observation(Some(exact)),
            "the second refresh crossed a display step from the actual review");

        let (short, short_space) = measure(Some(required - 1), 7);
        let (exact, _) = measure(Some(required), 7);
        assert_eq!(short_space, RestoreSpace::Measured { required, available: required - 1 });
        assert!(short_space.insufficient());
        assert!(exact.unwrap().materially_differs(&short.unwrap()));
        let (partitioned, partition_space) = measure(Some(required - 1), 9);
        assert_eq!(partition_space, RestoreSpace::Measured {
            required: incoming, available: required + 3 * step,
        });
        assert!(measure(Some(required), 7).0.unwrap().materially_differs(&partitioned.unwrap()));
        let (unknown, unknown_space) = measure(None, 9);
        assert!(unknown.is_none());
        assert_eq!(unknown_space, RestoreSpace::Unknown);
    }
}
