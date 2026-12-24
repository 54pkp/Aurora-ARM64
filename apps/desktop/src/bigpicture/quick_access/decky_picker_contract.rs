//! Portable portion of the native Decky file picker contract.
//! Linux scope/read-permission validation is still performed by the caller.
use std::path::Path;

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
