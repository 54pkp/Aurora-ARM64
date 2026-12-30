//! Local restore preflight. Download temporaries live next to their final
//! saves until the entire batch can be published. Rollback copies live below
//! the local application state directory, which can be on a different mount.
use model::RestoreSpace;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Piece {
    selection: Option<String>,
    parent: PathBuf,
    incoming: Option<u64>,
    backup: Option<u64>,
}

#[derive(Default)]
pub(super) struct Batch(Vec<Piece>);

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
            parent: path.parent().unwrap_or(Path::new("")).to_path_buf(),
            incoming,
            backup,
        });
    }

    // Keep ordinary downloads even when the user chooses local for some
    // individual conflicts. Their temporaries are staged in this same batch.
    pub(super) fn select(&mut self, names: &[String]) {
        self.0
            .retain(|p| p.selection.as_ref().is_none_or(|n| names.contains(n)));
    }

    pub(super) async fn measure(self, account: u64, app: model::AppId) -> RestoreSpace {
        tokio::task::spawn_blocking(move || {
            let backups = crate::store::local_data_dir_for_read()
                .join("cloud-backups")
                .join(app.to_string());
            if self.0.iter().any(|e| e.backup.is_some()) {
                // An existing journal may reuse an already paid-for copy. Only
                // the normal, validated journal code can decide that. Do not
                // deny a retry based on a speculative second copy.
                let journal = backups.join(format!("retry-download-{account}.json"));
                if !matches!(std::fs::symlink_metadata(journal),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                {
                    return RestoreSpace::Unknown;
                }
            }
            self.observe(&backups, volume)
                .unwrap_or(RestoreSpace::Unknown)
        })
        .await
        .unwrap_or(RestoreSpace::Unknown)
    }

    fn observe(
        self,
        backups: &Path,
        mut sample: impl FnMut(&Path, bool) -> Option<(u64, u64)>,
    ) -> Option<RestoreSpace> {
        // Count bytes without assuming that equal amounts of free space
        // identify the same volume, or that replacing an old file frees it now.
        let mut parents = BTreeMap::<PathBuf, (u64, bool)>::new();
        for p in self.0 {
            let dest = parents.entry(p.parent).or_default();
            dest.0 = dest.0.checked_add(p.incoming?)?;
            dest.1 |= p.backup.is_some();
            if let Some(size) = p.backup {
                let rollback = parents.entry(backups.to_owned()).or_default();
                rollback.0 = rollback.0.checked_add(size)?;
            }
        }
        let mut totals = BTreeMap::<u64, (u64, u64)>::new();
        for (parent, (need, exists)) in parents {
            let (id, free) = sample(&parent, exists)?;
            let entry = totals.entry(id).or_insert((0, free));
            entry.0 = entry.0.checked_add(need)?;
            entry.1 = entry.1.min(free);
        }
        let (required, available) = totals
            .into_values()
            .min_by_key(|&(need, free)| i128::from(free) - i128::from(need))?;
        Some(RestoreSpace::Measured {
            required,
            available,
        })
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
    fn unknown_sizes_or_mounts_do_not_invent_capacity() {
        let backup = Path::new("local-data");
        assert_eq!(example().observe(backup, |_, _| None), None);
        for size in [None, Some(u64::MAX)] {
            let mut b = example();
            b.add(None, Path::new("b/missing"), size, None);
            assert_eq!(b.observe(backup, |_, _| Some((1, u64::MAX))), None);
        }
    }
}
