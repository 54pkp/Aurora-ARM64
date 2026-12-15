use super::{LibraryId, Space, StorageError::*, configured_roots, mount};
use std::path::{Path, PathBuf};

fn path(suffix: &str) -> PathBuf {
    Path::new(if cfg!(windows) { "X:/" } else { "/" }).join(suffix)
}

fn card() -> LibraryId {
    LibraryId {
        root: path("home/alias"),
        canonical: path("run/media/user/Card/Library"),
        boot: "first-boot".into(),
        mount: 31,
        unique_mount: Some(598275),
        session_only: false,
        mount_point: path("run/media/user/Card"),
        device: 179,
        root_inode: 37,
        apps_inode: 53,
    }
}

#[test]
fn picker_preserves_missing_card_without_selecting_a_replacement() {
    let root = path("home/local");
    let old = path("media/old");
    let new = path("media/New");
    let extra = path("media/extra");
    let selected = path("media/prior");
    let doc = vdf::parse(&format!(
        r#""libraryfolders" {{ "0" "{}" "1" {{ "path" "{}" }} "metadata" "/ignored" "2" "relative" }}"#,
        old.display(),
        new.display()
    ))
    .unwrap();
    let text = format!("{}\n{}\n{}\nrelative\n", old.display(), extra.display(), path("media/../unsafe").display());
    let roots = configured_roots(&root, Some(&doc), &text, Some(&selected));
    assert_eq!(roots, [root.clone(), old, new, extra, selected.clone()]);
    assert_eq!(configured_roots(&root, None, "", Some(&selected)), [root, selected]);
}

#[test]
fn identity_survives_queue_roundtrip_but_rejects_remount_or_replacement() {
    let expected = card();
    let current: LibraryId = serde_json::from_slice(&serde_json::to_vec(&expected).unwrap()).unwrap();
    assert_eq!(expected.check(expected.root(), &current), Ok(()));
    assert_eq!(expected.check(&path("home/local"), &current), Err(LibraryChanged));
    for changed in [
        LibraryId { boot: "another-boot".into(), ..card() },
        LibraryId { mount: 32, ..card() },
        LibraryId { unique_mount: Some(598276), ..card() },
        LibraryId { mount_point: path("run"), ..card() },
        LibraryId { canonical: path("home/local"), ..card() },
        LibraryId { device: 2, ..card() },
        LibraryId { root_inode: 38, ..card() },
        LibraryId { apps_inode: 54, ..card() },
    ] {
        assert_eq!(expected.check(expected.root(), &changed), Err(LibraryChanged));
    }
}

#[test]
fn open_fd_disambiguates_stacked_and_similarly_named_mounts() {
    let table = br"10 1 8:1 / / rw - ext4 /dev/example rw
20 10 0:7 / /run rw - tmpfs tmpfs rw
31 20 179:1 / /run/media/u/SD\040Card rw,nosuid shared:8 master:4 - exfat /dev/a rw
32 20 179:1 / /run/media/u/SD\040Card ro - exfat /dev/a rw
33 20 179:2 / /run/media/u/SD\040Card2 rw - ext4 /dev/b ro,nosuid";
    let id = mount::fd_mount_id(b"pos:\t0\nmnt_id:\t31\nino:\t55\n").unwrap();
    assert_eq!(mount::mount_point(table, id).unwrap(), b"/run/media/u/SD Card");
    assert_eq!(mount::mount_point(table, 10).unwrap(), b"/");
    assert_eq!(mount::mount_point(table, 32), Err(ReadOnly));
    assert_eq!(mount::mount_point(table, 33), Err(ReadOnly));
    assert_eq!(mount::mount_point(table, 34), Err(IdentityUnknown));
}

#[test]
fn mount_fields_are_bytes_and_escapes_are_decoded_once() {
    let table = b"31 20 0:1 / /a\\134040\\011\\012\xff rw - tmpfs none rw";
    assert_eq!(mount::mount_point(table, 31).unwrap(), b"/a\\040\t\n\xff");
}

#[test]
fn malformed_or_ambiguous_mounts_fail_closed() {
    for info in ["ino: 4", "mnt_id: 3\nmnt_id: 5", "mnt_id:\t", "mnt_id: -1"] {
        assert_eq!(mount::fd_mount_id(info.as_bytes()), Err(IdentityUnknown));
    }
    for row in [
        "31 1 1:2 / /sd rw",
        "31 1 1:2 / /sd rw - ext4 s",
        "31 1 1:2 / /sd rw -  s rw",
        "31 1 1:2 / /sd rw - ext4  rw",
        "31 1 1:2 / /sd rw - ext4 s rw\n31 1 1:2 / /sd rw - ext4 s rw",
        "31 1 1:2 / /sd unknown - ext4 s rw",
        "31 1 1:2 / /sd\\04 rw - ext4 s rw",
        "31 1 1:2 / /sd\\777 rw - ext4 s rw",
        "31 1 1:2 / /sd\0 rw - ext4 s rw",
    ] {
        assert_eq!(mount::mount_point(row.as_bytes(), 31), Err(IdentityUnknown), "{row}");
    }
}

#[test]
fn full_and_unknown_are_not_success_sentinels() {
    let space = Space { available: 0, allocation_unit: 4096 };
    assert_eq!(space.require_peak(Some(0)), Err(Full));
    let space = Space { available: 10, ..space };
    assert_eq!(space.require_peak(None), Err(SizeUnknown));
    assert_eq!(space.require_peak(Some(10)), Ok(()));
    assert_eq!(space.require_peak(Some(11)), Err(Insufficient { required: 11, available: 10 }));
    assert_eq!(Space { allocation_unit: 0, ..space }.require_staging([1], 0), Err(SpaceUnknown));
}

#[test]
fn only_whole_rewritten_files_count_with_individual_rounding_and_reserve() {
    // Two one-byte changes in different files require two allocated blocks.
    let space = Space { available: 8192 + 128, allocation_unit: 4096 };
    assert_eq!(space.require_staging([1, 0, 1], 128), Ok(8320));
    assert_eq!(space.require_staging([1, 4096], 129), Err(Insufficient { required: 8321, available: 8320 }));
    // Equal-length replacement still needs space alongside the old file.
    assert_eq!(space.require_staging([16384], 0), Err(Insufficient { required: 16384, available: 8320 }));
}

#[test]
fn capacity_calculation_does_not_wrap() {
    let space = Space { available: u64::MAX, allocation_unit: 4096 };
    assert_eq!(space.require_staging([u64::MAX], 0), Err(SizeOverflow));
    assert_eq!(space.require_staging([4096], u64::MAX), Err(SizeOverflow));
    assert_eq!(space.require_staging([u64::MAX - 4095, 1], 0), Err(SizeOverflow));
}

#[test]
fn a_leftover_directory_on_an_ancestor_is_not_the_card() {
    let sd = Path::new("/run/media/user/SD");
    let root = sd.join("Library");
    for parent in ["/", "/run"] {
        assert_eq!(mount::check_location(&root, Path::new(parent), None), Err(Unavailable));
    }
    assert_eq!(mount::check_location(&root, sd, Some(sd)), Ok(()));
    assert_eq!(mount::check_location(&root, Path::new("/run/media/user/S"), None), Err(LibraryChanged));
    assert_eq!(mount::check_location(Path::new("/mnt/library"), Path::new("/"), None), Err(Unavailable));
    assert_eq!(mount::check_location(Path::new("/home/user/Steam"), Path::new("/"), None), Ok(()));
    assert_eq!(mount::check_location(Path::new("/custom/library"), Path::new("/"), Some(Path::new("/custom"))), Err(LibraryChanged));
}

#[test]
fn installation_intention_cannot_silently_change() {
    use super::GameTarget::{Existing, Fresh};
    assert_eq!(Fresh.check(true), Err(Occupied));
    assert_eq!(Existing.check(false), Err(GameMissing));
    assert_eq!(Fresh.check(false), Ok(()));
    assert_eq!(Existing.check(true), Ok(()));
    assert!(card().can_restore());
    assert!(!LibraryId { unique_mount: None, ..card() }.can_restore());
}

#[test]
fn unknown_allocation_unit_is_not_a_full_disk() {
    assert_eq!(Space::measured(0, 0), Err(SpaceUnknown));
    assert_eq!(Space { available: 0, allocation_unit: 0 }.require_peak(Some(1)), Err(SpaceUnknown));
    assert_eq!(Space::measured(0, 4096).unwrap().require_peak(Some(1)), Err(Full));
}

#[test]
fn restored_legacy_mount_id_cannot_authorize_a_write() {
    let live = LibraryId { unique_mount: None, session_only: true, ..card() };
    assert_eq!(live.check(live.root(), &live), Ok(()));
    let restored: LibraryId = serde_json::from_slice(&serde_json::to_vec(&live).unwrap()).unwrap();
    assert_eq!(restored.check(live.root(), &live), Err(ConfirmationRequired));
}

#[test]
fn capacity_probe_errors_cannot_fall_back_to_cached_free_bytes() {
    use std::io::ErrorKind;
    for (kind, reason) in [
        (ErrorKind::PermissionDenied, PermissionDenied),
        (ErrorKind::ReadOnlyFilesystem, ReadOnly),
        (ErrorKind::NotFound, SpaceUnknown),
        (ErrorKind::Other, SpaceUnknown),
    ] {
        assert_eq!(Space::from_probe(Err(kind.into())), Err(reason));
    }
    assert_eq!(Space::from_probe(Ok((10, 4096))).unwrap().available, 10);
}

#[test]
fn redirected_children_and_same_device_bind_mounts_are_not_originals() {
    let expected = path("home/library/steamapps/common");
    let redirected = path("media/other");
    let inode = Some((179, 20));
    assert_eq!(mount::check_directory(inode, inode, &expected, &expected), Ok(()));
    assert_eq!(mount::check_directory(None, inode, &expected, &redirected), Err(UnsafeDirectory));
    assert_eq!(mount::check_directory(inode, Some((179, 21)), &expected, &expected), Err(LibraryChanged));
    assert_eq!(mount::check_directory(inode, inode, &expected, &redirected), Err(LibraryChanged));
    assert_eq!(mount::check_child((31, 179), (31, 179)), Ok(()));
    assert_eq!(mount::check_child((31, 179), (32, 179)), Err(LibraryChanged));
    assert_eq!(mount::check_child((31, 179), (31, 180)), Err(LibraryChanged));
}
