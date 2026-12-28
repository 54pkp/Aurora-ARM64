use super::*;
use std::{collections::BTreeMap, fs, io::ErrorKind, os::unix::fs::symlink, path::PathBuf};

const APP: model::AppId = 4_000_000_622;
const OTHER: model::AppId = 4_000_000_623;
const NAME: &str = "Synthetic Move";
const SAVE: &[u8] = b"\0save-in-game\xff\x01";
const OLD: &[u8] = b"\0old-prefix-save\xff\x02";
const NEW: &[u8] = b"\0new-prefix-save\xff\x03";
const PREFIX_SAVE: &str = "pfx/drive_c/users/steamuser/Documents/slot.sav";

struct Fixture {
    root: tempfile::TempDir,
    from: PathBuf,
    to: PathBuf,
    game: model::InstalledGame,
}

fn content(lib: &Path) -> PathBuf { lib.join("steamapps/common").join(NAME) }
fn prefix(lib: &Path, app: model::AppId) -> PathBuf { lib.join("steamapps/compatdata").join(app.to_string()) }
fn manifest(lib: &Path) -> PathBuf { lib.join("steamapps").join(format!("appmanifest_{APP}.acf")) }

#[derive(Debug, PartialEq, Eq)]
enum Entry { File(Vec<u8>), Directory, Link(PathBuf) }

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Entry>) {
        assert_eq!(dir.canonicalize().unwrap().as_path(), dir);
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            let relative = p.strip_prefix(root).unwrap().to_owned();
            if m.file_type().is_symlink() {
                out.insert(relative, Entry::Link(fs::read_link(p).unwrap()));
            } else if m.is_dir() {
                out.insert(relative, Entry::Directory);
                walk(root, &p, out);
            } else if m.is_file() {
                assert_eq!(p.canonicalize().unwrap(), p);
                out.insert(relative, Entry::File(fs::read(p).unwrap()));
            } else {
                panic!("unexpected synthetic file type");
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

impl Fixture {
    fn new() -> Self {
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let root = tempfile::Builder::new().prefix("aurora-prefix-move-").tempdir_in(&temp).unwrap();
        assert_eq!(root.path().parent(), Some(temp.as_path()));
        assert_eq!(root.path(), root.path().canonicalize().unwrap().as_path());
        let from = root.path().join("from");
        let to = root.path().join("to");
        fs::create_dir_all(content(&from)).unwrap();
        fs::create_dir_all(to.join("steamapps/common")).unwrap();
        fs::write(content(&from).join("slot.sav"), SAVE).unwrap();
        fs::write(manifest(&from), format!(
            r#""AppState" {{ "appid" "{APP}" "name" "{NAME}" "installdir" "{NAME}" "StateFlags" "4" "SizeOnDisk" "13" }}"#
        )).unwrap();
        let game = local::move_owners(&from).unwrap().into_iter().next().unwrap();
        assert_eq!(game.install_dir, content(&from));
        assert_eq!(game.app_id, APP);
        Self { root, from, to, game }
    }

    fn put(&self, path: &Path, data: &[u8]) {
        let parent = path.parent().unwrap();
        let mut path_check = self.root.path().to_owned();
        for p in parent.strip_prefix(self.root.path()).unwrap().components() {
            let std::path::Component::Normal(name) = p else { panic!("non-normal test path") };
            path_check.push(name);
            match fs::symlink_metadata(&path_check) {
                Ok(m) => assert!(m.is_dir() && !m.file_type().is_symlink()),
                Err(e) if e.kind() == ErrorKind::NotFound => fs::create_dir(&path_check).unwrap(),
                Err(e) => panic!("{e}"),
            }
            assert_eq!(path_check.canonicalize().unwrap(), path_check);
        }
        use std::io::Write;
        fs::OpenOptions::new().write(true).create_new(true).open(path).unwrap().write_all(data).unwrap();
    }

    fn real_selection(&self) -> Selection {
        Selection::selected(
            odin_storage::preview(&self.from, None).unwrap().0,
            odin_storage::preview(&self.to, None).unwrap().0,
        ).unwrap()
    }

    fn worker(&self, selection: Selection) -> Result<local::manage::MoveReport, MoveFailure> {
        run(Ok(selection), &self.game, &self.to, &local::manage::Progress::default())
    }

    fn seed_other_apps(&self) {
        self.put(&prefix(&self.from, OTHER).join(PREFIX_SAVE), OLD);
        self.put(&prefix(&self.to, OTHER).join(PREFIX_SAVE), NEW);
    }
}

#[test]
fn move_prefix_worker_allows_absent_target_app_with_other_prefixes_present() {
    let f = Fixture::new();
    f.seed_other_apps();
    let original_manifest = fs::read(manifest(&f.from)).unwrap();
    let result = f.worker(f.real_selection()).unwrap();
    assert_eq!(result.new_install_dir, content(&f.to));
    assert_eq!(fs::read(result.new_install_dir.join("slot.sav")).unwrap(), SAVE);
    assert_eq!(fs::read(manifest(&f.to)).unwrap(), original_manifest);
    assert!(!content(&f.from).exists() && !manifest(&f.from).exists());
    for (lib, want) in [(&f.from, OLD), (&f.to, NEW)] {
        assert!(!prefix(lib, APP).exists());
        assert_eq!(fs::read(prefix(lib, OTHER).join(PREFIX_SAVE)).unwrap(), want);
    }
    assert_eq!(fs::read_dir(f.to.join("steamapps/common")).unwrap().count(), 1);
}

#[test]
fn move_prefix_worker_refuses_source_destination_both_and_unsafe_entries_without_writes() {
    for case in ["source", "target", "both", "regular", "leaf-link", "parent-link", "invalid-parent"] {
        let f = Fixture::new();
        f.put(&f.root.path().join("third/untouched"), b"neither selected library");
        let src_prefix = prefix(&f.from, APP);
        let dst_prefix = prefix(&f.to, APP);
        let expected = match case {
            "source" | "both" => {
                f.put(&src_prefix.join(PREFIX_SAVE), OLD);
                fs::create_dir(src_prefix.join("pfx/dosdevices")).unwrap();
                symlink("../drive_c", src_prefix.join("pfx/dosdevices/c:")).unwrap();
                if case == "both" {
                    f.put(&dst_prefix.join(PREFIX_SAVE), NEW);
                    BOTH_PREFIXES
                } else { SOURCE_PREFIX }
            }
            "target" => { f.put(&dst_prefix.join(PREFIX_SAVE), NEW); TARGET_PREFIX }
            "regular" => { f.put(&dst_prefix, b"unexpected regular file"); TARGET_PREFIX }
            "leaf-link" => {
                fs::create_dir(dst_prefix.parent().unwrap()).unwrap();
                symlink(f.root.path().join("third/missing"), &dst_prefix).unwrap();
                TARGET_PREFIX
            }
            "parent-link" => {
                symlink(f.root.path().join("third"), dst_prefix.parent().unwrap()).unwrap();
                PREFIX_UNKNOWN
            }
            "invalid-parent" => { f.put(dst_prefix.parent().unwrap(), b"not a directory"); PREFIX_UNKNOWN }
            _ => unreachable!(),
        };
        let selected = f.real_selection();
        let before = snapshot(f.root.path());
        let error = f.worker(selected).err().expect("the checked worker must refuse the move");
        assert_eq!(error.storage, None, "{case}: prefix refusal is not a storage failure");
        assert_eq!(error.into_message(), expected, "{case}");
        assert_eq!(snapshot(f.root.path()), before, "{case}: no changes to file bytes, links, manifests or staging");
    }
}

#[test]
fn move_prefix_worker_refuses_replaced_library_even_at_same_path() {
    let f = Fixture::new();
    let selection = f.real_selection();
    let old = f.root.path().join("verified-target-away");
    fs::rename(&f.to, &old).unwrap();
    f.put(&f.to.join("steamapps/common/new-owner"), b"must not touch the replacement");
    let before = snapshot(f.root.path());
    assert!(f.worker(selection).is_err());
    assert_eq!(snapshot(f.root.path()), before);
}

#[test]
fn move_prefix_after_copy_staging_uses_real_cancel_cleanup_but_preserves_source_change() {
    for lose_source in [false, true] {
        let f = Fixture::new();
        let orig_manifest = fs::read(manifest(&f.from)).unwrap();
        let from = fs::File::open(f.from.join("steamapps")).unwrap();
        let to = fs::File::open(f.to.join("steamapps")).unwrap();
        let progress = local::manage::Progress::default();
        let guard = MovePrefixGuard::new(&from, &to, APP, &progress).unwrap();
        guard.preflight().unwrap();
        let stash = f.root.path().join("source-no-longer-pinned");
        let count = std::cell::Cell::new(0);
        let common = f.to.join("steamapps/common");
        let mover = local::manage::move_game_checked(&f.game, &f.to, &progress, false, |step| {
            if matches!(step, MoveStep::Prepare) {
                count.set(count.get() + 1);
                if count.get() == 2 {
                    let staged: Vec<_> = fs::read_dir(&common).unwrap().map(|e| e.unwrap()).collect();
                    assert_eq!(staged.len(), 1);
                    assert!(staged[0].file_name().to_string_lossy().starts_with(".aurora-move-"));
                    assert_eq!(fs::read(staged[0].path().join("slot.sav")).unwrap(), SAVE);
                    f.put(&prefix(&f.to, APP).join(PREFIX_SAVE), NEW);
                    if lose_source { fs::rename(content(&f.from), &stash).unwrap(); }
                }
            }
            guard.check(step)
        });
        assert_eq!(count.get(), 2);
        assert_eq!(guard.late.get(), Some(TARGET_PREFIX));
        let raw = mover.as_ref().err().unwrap().clone();
        let message = guard.finish(mover).err().unwrap();
        assert_eq!(fs::read(manifest(&f.from)).unwrap(), orig_manifest);
        assert!(!manifest(&f.to).exists() && !content(&f.to).exists());
        assert_eq!(fs::read(prefix(&f.to, APP).join(PREFIX_SAVE)).unwrap(), NEW);
        if lose_source {
            assert_ne!(raw, MOVE_CANCELLED);
            assert_eq!(message, raw, "do not hide the mover's original recovery error");
            assert_eq!(fs::read(stash.join("slot.sav")).unwrap(), SAVE);
            assert_eq!(fs::read_dir(&common).unwrap().count(), 1, "keep verified staging when the source disappeared");
        } else {
            assert_eq!(raw, MOVE_CANCELLED);
            assert_eq!(message, TARGET_PREFIX);
            assert_eq!(fs::read(content(&f.from).join("slot.sav")).unwrap(), SAVE);
            assert!(fs::read_dir(&common).unwrap().next().is_none());
            assert_eq!(fs::read_dir(f.to.join("steamapps")).unwrap().count(), 2, "only common and compatdata, no staged ACF");
        }
    }
}
