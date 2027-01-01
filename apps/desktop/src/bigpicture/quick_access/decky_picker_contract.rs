//! Portable portion of the native Decky file picker contract.
//! Linux scope/read-permission validation is still performed by the caller.
use std::path::{Path, PathBuf};

// Presentation receipts are scoped to one native picker visit and load.
// No filesystem authority is conferred by a successful queue completion.
#[derive(Default)]
pub(super) struct PickerEpoch {
    generation: u64,
}
impl PickerEpoch {
    pub(super) fn next(&mut self) -> Option<u64> {
        self.generation = self.generation.checked_add(1)?;
        Some(self.generation)
    }
    pub(super) fn accepts(&self, ticket: u64) -> bool {
        ticket != 0 && ticket == self.generation
    }
}

/// One native host lifetime, with one outstanding modal request. A receipt is
/// never the identity of its row, and a cancelled receipt is not reusable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ModalReceipt {
    pub(super) view: u64,
    pub(super) serial: u64,
}

#[derive(Default)]
pub(super) struct ModalReceiptScope {
    view: Option<u64>,
    serial: PickerEpoch,
    active: Option<ModalReceipt>,
    retired: bool,
    suspended: bool,
}
impl ModalReceiptScope {
    // Bind at actual native runtime creation, even if temporarily suspended.
    // No plugin-provided identifier can switch this one host's token.
    pub(super) fn bind(&mut self, view: u64) -> bool {
        if self.retired || view == 0 || self.view.is_some_and(|bound| bound != view) { return false; }
        self.view = Some(view);
        true
    }
    pub(super) fn permits_view(&self, view: u64) -> bool {
        self.is_live() && self.view == Some(view)
    }
    pub(super) fn retire_view(&mut self, view: u64) -> bool {
        if self.view != Some(view) { return false; }
        self.retire();
        true
    }
    pub(super) fn begin(&mut self, view: u64) -> Option<ModalReceipt> {
        if !self.is_live() || self.active.is_some() || !self.bind(view) { return None; }
        let receipt = ModalReceipt { view, serial: self.serial.next()? };
        self.active = Some(receipt);
        Some(receipt)
    }
    pub(super) fn accepts(&self, receipt: ModalReceipt) -> bool {
        self.is_live() && self.active == Some(receipt)
    }
    pub(super) fn finish(&mut self, receipt: ModalReceipt) -> bool {
        if !self.accepts(receipt) { return false; }
        self.active = None;
        true
    }
    pub(super) fn cancel(&mut self) {
        self.active = None;
    }
    pub(super) fn suspend(&mut self) {
        self.cancel();
        self.suspended = true;
    }
    pub(super) fn resume(&mut self) {
        if !self.retired { self.suspended = false; }
    }
    pub(super) fn retire(&mut self) {
        self.cancel();
        self.retired = true;
    }
    pub(super) fn is_live(&self) -> bool { !self.retired && !self.suspended }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ObjectProof {
    pub(super) mount: u64,
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) directory: bool,
    // File changes invalidate a displayed selection; directory contents
    // changing do not invent a new directory identity.
    pub(super) file_stamp: Option<(u64, i64, i64, i64, i64)>,
}

pub(super) fn mount_point_for(table: &str, mount: u64) -> Option<PathBuf> {
    if mount == 0 { return None; }
    let mut seen = std::collections::HashSet::new();
    let mut selected = None;
    for line in table.lines() {
        let mut fields = line.split_ascii_whitespace();
        let id = fields.next()?.parse::<u64>().ok()?;
        let _parent = fields.next()?.parse::<u64>().ok()?;
        let (major, minor) = fields.next()?.split_once(':')?;
        major.parse::<u32>().ok()?;
        minor.parse::<u32>().ok()?;
        let root = fields.next()?;
        let point = fields.next()?;
        if id == 0 || !seen.insert(id) || !root.starts_with('/') || !point.starts_with('/') { return None; }
        fields.next()?;
        fields.by_ref().find(|f| *f == "-")?;
        fields.next()?; fields.next()?; fields.next()?;
        if fields.next().is_some() { return None; }
        if id == mount {
            selected = Some(PathBuf::from(point.replace("\\040", " ").replace("\\011", "\t")
                .replace("\\012", "\n").replace("\\134", "\\")));
        }
    }
    selected
}

/// Keep the pointer retired through release, even if the row layout becomes
/// stable again while the same button stays down. Gamepad navigation keeps its
/// own focus/press state; this witness never grants a selection.
#[derive(Default)]
pub(super) struct PickerPointer {
    previous: Option<(u64, [f32; 8])>,
    blocked_frame: bool,
    wait_release: bool,
}

impl PickerPointer {
    pub(super) fn allows(
        &mut self,
        frame: u64,
        geometry: [f32; 8],
        scrolling: bool,
        primary_down: bool,
        primary_event: bool,
    ) -> bool {
        let same_frame = self.previous.is_some_and(|(last, _)| last == frame);
        let settled = self.previous.is_some_and(|(last, painted)| {
            (last == frame || last.checked_add(1) == Some(frame)) && painted == geometry
        }) && geometry.iter().all(|x| x.is_finite());
        if !same_frame {
            self.blocked_frame = false;
        }
        if !settled || scrolling {
            self.blocked_frame = true;
            self.wait_release |= primary_down || primary_event;
        }
        let allowed = !self.blocked_frame && !self.wait_release;
        if self.wait_release && !primary_down {
            self.wait_release = false;
            self.blocked_frame = true;
        }
        self.previous = Some((frame, geometry));
        allowed
    }
}

pub(super) fn accepts_folder(selection_type: u8) -> bool {
    selection_type == 1
}

pub(super) fn folder_matches(selection_type: u8, path: &Path) -> bool {
    accepts_folder(selection_type)
        && path.to_str().is_some()
        && std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

pub(super) struct FileRules<'a> {
    pub selection_type: u8,
    pub include_files: bool,
    pub default_hidden: bool,
    pub allow_all_files: bool,
    pub extensions: &'a [String],
}

impl FileRules<'_> {
    pub(super) fn matches(
        &self,
        name: &str,
        path: &Path,
        regex_matches: impl FnOnce() -> bool,
    ) -> bool {
        if self.selection_type != 0
            || !self.include_files
            || name.is_empty()
            || name.chars().any(char::is_control)
            || (!self.default_hidden && name.starts_with('.'))
            || path.to_str().is_none()
            || !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        {
            return false;
        }
        let ext_ok = self.extensions.is_empty()
            || self.allow_all_files
            || self.extensions.iter().any(|ext| {
                let clean = ext.trim_start_matches('.');
                !clean.is_empty()
                    && path.extension().and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case(clean))
            });
        ext_ok && regex_matches()
    }

    /// A scoped canonical path is needed in addition to the displayed row.
    /// This does not grant a filesystem scope; it ensures the current selected
    /// object has the kind, path, filename, and filters that the row promised.
    pub(super) fn selected(
        &self,
        current_dir: &Path,
        listed_name: &str,
        listed_path: &Path,
        listed_is_dir: bool,
        scoped_canonical: &Path,
        regex_matches: impl FnOnce() -> bool,
    ) -> bool {
        !listed_is_dir
            && scoped_canonical == listed_path
            && scoped_canonical.parent() == Some(current_dir)
            && scoped_canonical.file_name().and_then(|name| name.to_str()) == Some(listed_name)
            && self.matches(listed_name, scoped_canonical, regex_matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(ext: &[String]) -> FileRules<'_> {
        FileRules {
            selection_type: 0,
            include_files: true,
            default_hidden: false,
            allow_all_files: false,
            extensions: ext,
        }
    }


    #[test]
    fn m45e_same_name_picker_selection_stays_with_current_view_and_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = std::fs::canonicalize(tmp.path()).unwrap();
        let first_dir = parent.join("first");
        let next_dir = parent.join("next");
        std::fs::create_dir(&first_dir).unwrap();
        std::fs::create_dir(&next_dir).unwrap();
        let displayed_name = "fixture.APK";
        let first_path = first_dir.join(displayed_name);
        let next_path = next_dir.join(displayed_name);
        let other_suffix = next_dir.join("fixture.zip");
        std::fs::write(&first_path, b"inert fixture").unwrap();
        std::fs::write(&next_path, b"inert fixture").unwrap();
        std::fs::write(&other_suffix, b"inert fixture").unwrap();

        let mut first = ModalReceiptScope::default();
        assert!(first.bind(17) && first.permits_view(17));
        let old = first.begin(17).unwrap();
        first.cancel();
        let reopened = first.begin(17).unwrap();
        assert_ne!(old, reopened); // same plugin, new picker request
        assert!(!first.finish(old) && first.accepts(reopened));
        assert!(!first.retire_view(31) && first.accepts(reopened));
        assert!(first.retire_view(17));
        first.resume();
        assert!(!first.permits_view(17) && !first.finish(reopened));

        let mut next = ModalReceiptScope::default();
        assert!(next.bind(31) && next.permits_view(31) && !next.permits_view(17));
        let current = next.begin(31).unwrap();
        assert_eq!(old.serial, current.serial); // local request counter restarts
        assert!(!next.finish(old) && !next.finish(reopened) && next.accepts(current));

        let extensions = ["apk".to_string()];
        let file = rules(&extensions);
        assert!(!file.selected(&next_dir, displayed_name, &first_path, false, &first_path, || true));
        assert!(!file.selected(&next_dir, displayed_name, &next_path, false, &first_path, || true));
        assert!(!file.selected(&next_dir, "fixture.zip", &other_suffix, false, &other_suffix, || true));
        assert!(!folder_matches(0, &next_dir) && !folder_matches(1, &next_path));
        assert!(folder_matches(1, &next_dir));
        assert!(file.selected(&next_dir, displayed_name, &next_path, false, &next_path, || true));
        assert!(next.finish(current));
        assert!(!next.finish(current));
    }

    #[test]
    fn m45e_reordered_rows_at_same_geometry_retire_the_active_contact() {
        let geometry = [0., 0., 480., 720., 0., 480., 0., 1.];
        let mut pointer = PickerPointer::default();
        assert!(!pointer.allows(1, geometry, false, false, false));
        assert!(pointer.allows(2, geometry, false, true, true));
        // A changed snapshot is passed as scrolling by NativeModalHub even
        // when its rows have identical bounds and the pointer hasn't moved.
        assert!(!pointer.allows(3, geometry, true, true, false));
        assert!(!pointer.allows(3, geometry, false, true, false)); // another paint pass
        assert!(!pointer.allows(4, geometry, false, true, false));
        assert!(!pointer.allows(5, geometry, false, false, true)); // old release
        assert!(!pointer.allows(5, geometry, false, false, true));
        assert!(pointer.allows(6, geometry, false, true, true)); // fresh contact
    }

    #[test]
    fn w52_native_modal_receipt_is_bound_to_one_request_and_view() {
        let mut old = ModalReceiptScope::default();
        assert!(old.begin(0).is_none());
        let first = old.begin(7).unwrap();
        assert!(old.accepts(first));
        assert!(old.begin(7).is_none() && old.begin(8).is_none());
        old.cancel(); // B, or a lost response channel
        assert!(!old.finish(first));
        assert!(old.begin(8).is_none()); // a different host must get its own hub
        let second = old.begin(7).unwrap();
        assert_ne!(first, second);
        assert!(!old.finish(first));
        assert!(old.finish(second) && !old.finish(second));
        let hidden = old.begin(7).unwrap();
        old.suspend();
        assert!(!old.accepts(hidden) && old.begin(7).is_none());
        old.resume();
        let fresh = old.begin(7).unwrap();
        assert!(!old.finish(hidden) && old.accepts(fresh));
        assert!(!old.retire_view(8));
        assert!(old.retire_view(7));
        old.resume();
        assert!(!old.accepts(fresh) && old.begin(7).is_none());

        let mut replacement = ModalReceiptScope::default();
        let new = replacement.begin(8).unwrap();
        assert!(replacement.accepts(new) && !replacement.accepts(fresh));
    }

    #[test]
    fn w52_picker_mount_proof_distinguishes_unmount_replacement_and_escaped_name() {
        let old = r"1 0 8:1 / / rw - ext4 /dev/fake rw
20 1 8:2 / /mnt/My\040Drive rw - ext4 /dev/fake rw";
        let next = r"1 0 8:1 / / rw - ext4 /dev/fake rw
21 1 8:2 / /mnt/My\040Drive rw - ext4 /dev/fake rw";
        let path=PathBuf::from("/mnt/My Drive");
        assert_eq!(mount_point_for(old,20),Some(path.clone()));
        assert_eq!(mount_point_for(next,20),None);
        assert_eq!(mount_point_for(next,21),Some(path));
        assert_eq!(mount_point_for("1 0 8:1 / / rw - ext4 /dev/fake rw",20),None);
        assert_eq!(mount_point_for(&format!("{next}\n{next}"),21),None);
        assert_eq!(mount_point_for("21 1 invalid / /mnt/old rw - ext4 /dev/fake rw",21),None);
        let mut visit=PickerEpoch::default();
        let first=visit.next().unwrap();
        let second=visit.next().unwrap();
        assert!(!visit.accepts(first) && visit.accepts(second));
    }

    #[test]
    fn w52_new_modal_receipt_waits_for_old_contact_release() {
        let geometry = [0., 0., 100., 100., 0., 100., 0., 1.];
        let mut witness = PickerPointer::default(); // fresh receipt
        assert!(!witness.allows(10, geometry, true, true, false));
        assert!(!witness.allows(11, geometry, false, true, false));
        assert!(!witness.allows(12, geometry, false, false, true));
        assert!(!witness.allows(12, geometry, false, false, true));
        assert!(witness.allows(13, geometry, false, true, true));
    }

    #[test]
    fn picker_pointer_retires_motion_until_release_and_next_fresh_frame() {
        let geometry = [100.0, 20.0, 560.0, 880.0, 112.0, 548.0, 24.0, 1.42];
        let mut moved = geometry;
        moved[6] -= 10.0;
        let mut p = PickerPointer::default();
        assert!(!p.allows(1, geometry, false, false, false));
        assert!(p.allows(2, geometry, false, true, true));
        assert!(!p.allows(3, moved, true, true, false));
        // Moving out and back can't make the original contact live again.
        assert!(!p.allows(4, geometry, false, true, false));
        assert!(!p.allows(5, geometry, false, false, true));
        assert!(!p.allows(5, geometry, false, false, true));
        assert!(p.allows(6, geometry, false, false, true));
        // An unobserved visit gap may not keep a prior frame's input witness.
        assert!(!p.allows(9, geometry, false, false, true));
        assert!(p.allows(10, geometry, false, false, true));
    }

    #[test]
    fn p04a03_picker_contract_file_mode_rejects_folder_and_stale_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let folder = home.join("agy-test-folder");
        let sample = home.join("agy-test-local.apk");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&sample, b"inert dummy, not an APK").unwrap();
        let ext = vec!["apk".into()];
        let req = rules(&ext);
        assert!(req.selected(&home, "agy-test-local.apk", &sample, false, &sample, || true));
        assert!(!req.selected(&home, "agy-test-folder", &folder, true, &folder, || true));
        assert!(!accepts_folder(0));
        assert!(!folder_matches(0, &folder));
        assert!(folder_matches(1, &folder));
        assert!(!folder_matches(1, &sample));
        let folder_request = FileRules { selection_type: 1, ..rules(&ext) };
        assert!(!folder_request.selected(&home, "agy-test-local.apk", &sample, false, &sample, || true));
        std::fs::remove_file(&sample).unwrap();
        std::fs::create_dir(&sample).unwrap();
        assert!(!req.selected(&home, "agy-test-local.apk", &sample, false, &sample, || true));
    }

    #[test]
    fn p04a03_picker_contract_selected_file_rechecks_scope_and_filters() {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        let other = home.join("other");
        std::fs::create_dir(&other).unwrap();
        let sample = home.join("agy-test-local.APK");
        let hidden = home.join(".agy-test-hidden.apk");
        let wrong = home.join("agy-test-other.zip");
        for p in [&sample, &hidden, &wrong] {
            std::fs::write(p, b"inert").unwrap();
        }
        let ext = vec!["apk".into()];
        let req = rules(&ext);
        assert!(req.selected(&home, "agy-test-local.APK", &sample, false, &sample, || true));
        assert!(!req.selected(&other, "agy-test-local.APK", &sample, false, &sample, || true));
        assert!(!req.selected(&home, "agy-test-other.zip", &sample, false, &sample, || true));
        assert!(!req.selected(&home, "agy-test-local.APK", &sample, false, &wrong, || true));
        assert!(!req.selected(&home, "agy-test-local.APK", &sample, false, &sample, || false));
        assert!(!req.matches("agy-test-other.zip", &wrong, || true));
        assert!(!req.matches(".agy-test-hidden.apk", &hidden, || true));
        let show_hidden = FileRules { default_hidden: true, ..rules(&ext) };
        assert!(show_hidden.matches(".agy-test-hidden.apk", &hidden, || true));
        let no_files = FileRules { include_files: false, ..rules(&ext) };
        assert!(!no_files.matches("agy-test-local.APK", &sample, || true));
        std::fs::remove_file(&sample).unwrap();
        assert!(!req.selected(&home, "agy-test-local.APK", &sample, false, &sample, || true));
    }
}
