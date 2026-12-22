//! An inert contract for M5 Storage library details, not a drive/mount authority.
//! A visible row passes the exact library-root PathBuf from the host's received
//! storage cache. Never parse a localized label, numeric row, drive index or AppId.

use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReadOnlyLibrarySelection {
    receipt: Instant,
    root: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unavailable {
    NoUsableSnapshot,
    SnapshotChanged,
    RootMissing,
    DuplicateRoot,
}

impl ReadOnlyLibrarySelection {
    pub(crate) fn from_visible_row(receipt: Instant, authoritative_root: &Path) -> Self {
        Self {
            receipt,
            root: authoritative_root.to_owned(),
        }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Host supplies Some(receipt) only for the same received and usable
    /// display snapshot. An in-flight/stale/invalidated cache supplies None.
    /// No fall back to the first row, fuzzy labels, paths under the same mount,
    /// a replacement receipt, or a newly inserted device at the same root.
    pub(crate) fn resolve<'a, T>(
        &self,
        usable_receipt: Option<Instant>,
        entries: &'a [T],
        library_root: impl for<'b> Fn(&'b T) -> &'b Path,
    ) -> Result<&'a T, Unavailable> {
        if self.root.as_os_str().is_empty()
            || self.root.components().any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Unavailable::RootMissing);
        }
        let receipt = usable_receipt.ok_or(Unavailable::NoUsableSnapshot)?;
        if receipt != self.receipt {
            return Err(Unavailable::SnapshotChanged);
        }
        let mut matches = entries
            .iter()
            .filter(|entry| library_root(entry) == self.root);
        let entry = matches.next().ok_or(Unavailable::RootMissing)?;
        if matches.next().is_some() {
            return Err(Unavailable::DuplicateRoot);
        }
        Ok(entry)
    }
}

use egui::{Id, Rect, Ui, pos2};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place};
use super::super::paint;
use super::super::steam_skin::{SpPalette, SpTypography};
use super::super::steam_ui::primitives;
use super::STORAGE;

pub(super) fn entry_key(root: &Path) -> String {
    use std::fmt::Write;
    // Injective platform byte spelling; not display() or a filesystem lookup.
    let mut key = String::from("storage-details-");
    for byte in root.as_os_str().as_encoded_bytes() {
        let _ = write!(&mut key, "{byte:02x}");
    }
    key
}

pub(super) fn entry_id(root: &Path) -> Id {
    Id::unique(("bp-set-row", STORAGE, entry_key(root).as_str()))
}

pub(super) fn back_id() -> Id {
    Id::unique(("bp-storage-details", "back"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CachedCopy {
    pub app_id: model::AppId,
    pub name: String,
    pub base_bytes: u64,
    pub install_dir: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GameLine {
    pub app_id: model::AppId,
    pub name: String,
    pub bytes: u64,
}

pub(super) struct DetailView {
    pub library: String,
    pub summary: String,
    pub games: Vec<GameLine>,
}

pub(super) struct BodyResult {
    pub next_y: f32,
    pub back: bool,
}

/// Presentation only; never use this label as a selection key.
fn compact_library_label(path: &Path, full: &str, fits: bool) -> String {
    if fits { return full.to_owned(); }
    let volume = path.strip_prefix("/run/media").ok()
        .and_then(|rest| rest.iter().nth(1))
        .or_else(|| path.file_name())
        .and_then(|part| part.to_str())
        .filter(|name| !name.is_empty() && *name != full);
    volume.map_or_else(|| full.to_owned(), |name| format!("{name} ({full})"))
}

/// No actions are attached to cache rows. The only typed result is Back.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    ui: &Ui, focus: &mut Focus, clip: Rect, origin: f32, s: f32,
    active: bool, requested_root: &Path, view: Option<&DetailView>,
) -> BodyResult {
    let span = clip.x_range();
    let clip = clip.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clip);
    let active = active && ui.is_enabled();
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit_clip = if active { clip } else { Rect::NOTHING };
    let mut y = origin;
    let row = |top, height| super::settings_detail_row(span, top, height, s);
    let crumb = row(y, 52.0);
    let hit = primitives::sp_row_action(
        ui, focus, back_id(), crumb, hit_clip, t!("Storage"), None, Some(icons::CARET_LEFT), false, s,
    );
    y = crumb.bottom();
    let width = (span.max - span.min - 28.0 * s).max(1.0);
    let path = view.map_or_else(|| requested_root.display().to_string(), |v| v.library.clone());
    let font = w::font_bold(SpTypography::FIELD_LABEL * s);
    let path = compact_library_label(requested_root, &path,
        paint::text_width(&painter, &path, font.clone()) <= width);
    let path_h = super::network_details::wrapped_height(&painter, &path, font.clone(), width);
    let meta = w::font(SpTypography::ACTIVITY_META * s);
    let meta_h = view.map_or(0.0, |v| super::network_details::wrapped_height(&painter, &v.summary, meta.clone(), width));
    let header = row(y, 70.0_f32.max((path_h + meta_h) / s + 26.0));
    y = header.bottom();
    let left = header.left() + 14.0 * s;
    paint::wrapped(&painter, pos2(left, header.top() + 10.0 * s), &path, font,
        SpPalette::HIGH_EMPHASIS, width, 2);
    if let Some(view) = view {
        paint::wrapped(&painter, pos2(left, header.top() + 16.0 * s + path_h), &view.summary,
            meta, SpPalette::FIELD_LABEL, width, 2);
        if view.games.is_empty() {
            let rect = row(y, 56.0);
            primitives::sp_row_info(&painter, rect, t!("Installed games"), t!("None found"), s);
            y = rect.bottom();
        }
        for (ordinal, game) in view.games.iter().enumerate() {
            let rect = row(y, 60.0);
            y = rect.bottom();
            let id = Id::unique(("bp-storage-details-game", game.app_id, ordinal));
            let info = focus.item(ui, id, rect, hit_clip, Place::Page);
            if !rect.intersect(clip).is_positive() {
                continue;
            }
            if info.focused {
                focus.hide_ring();
                painter.rect_filled(rect, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_8);
            }
            primitives::sp_row_info(&painter, rect, &game.name, &ui::bytes(game.bytes), s);
        }
    } else {
        let rect = row(y, 60.0);
        primitives::sp_row_info(&painter, rect, t!("Library details"), t!("Unavailable"), s);
        y = rect.bottom();
    }
    BodyResult { next_y: y, back: active && hit.activated }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct GameCopy {
        app_id: u32,
        host_library: PathBuf,
        bytes: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Library {
        display: &'static str,
        path: PathBuf,
        copies: Vec<GameCopy>,
    }

    fn root(lib: &Library) -> &Path {
        lib.path.as_path()
    }

    #[test]
    fn w27b_compact_volume_keeps_mount_identity_before_any_ellipsis() {
        let path = Path::new("/run/media/armada/EG8Y7/SteamLibrary");
        let full = path.to_str().unwrap();
        assert_eq!(compact_library_label(path, full, true), full);
        assert_eq!(compact_library_label(path, full, false), format!("EG8Y7 ({full})"));
        assert_eq!(compact_library_label(Path::new("/"), "/", false), "/");
        assert!(compact_library_label(Path::new("/home/本地库"), "/home/本地库", false).starts_with("本地库 ("));
    }

    fn fixture() -> [Library; 2] {
        let library = |path: &str, unique_id: u32, copy_bytes: u64| {
            let path = PathBuf::from(path);
            Library {
                display: "Steam Library", // deliberately identical translated text
                copies: vec![
                    GameCopy {
                        app_id: 42,
                        host_library: path.clone(),
                        bytes: copy_bytes,
                    },
                    GameCopy {
                        app_id: unique_id,
                        host_library: path.clone(),
                        bytes: 5,
                    },
                ],
                path,
            }
        };
        [
            library("/synthetic/internal/Steam", 100, 10),
            library("/synthetic/sd/Steam", 200, 30),
        ]
    }

    #[test]
    fn m5_storage_details_selects_the_second_library_by_identity_before_and_after_visual_reorder() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        for rows in [
            [internal.clone(), removable.clone()],
            [removable.clone(), internal.clone()],
        ] {
            let resolve = selected.resolve(Some(receipt), &rows, root).unwrap();
            assert_eq!(resolve, &removable);
            assert_eq!(
                resolve
                    .copies
                    .iter()
                    .map(|g| (g.app_id, g.bytes))
                    .collect::<Vec<_>>(),
                [(42, 30), (200, 5)]
            );
            assert!(
                resolve
                    .copies
                    .iter()
                    .all(|g| g.host_library == removable.path)
            );
        }
    }

    #[test]
    fn m5_storage_details_never_retargets_removed_replaced_pending_or_ambiguous_roots() {
        let receipt = Instant::now();
        let [internal, removable] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&removable));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Err(Unavailable::RootMissing)
        );
        assert_eq!(
            selected.resolve(None, std::slice::from_ref(&removable), root),
            Err(Unavailable::NoUsableSnapshot)
        );
        assert_eq!(
            selected.resolve(
                Some(receipt + Duration::from_secs(1)),
                std::slice::from_ref(&removable),
                root
            ),
            Err(Unavailable::SnapshotChanged)
        );
        assert_eq!(
            selected.resolve(Some(receipt), &[removable.clone(), removable.clone()], root),
            Err(Unavailable::DuplicateRoot)
        );
    }

    #[test]
    fn wave32_detail_rejects_ambiguous_parent_segments_even_with_matching_receipt() {
        let receipt = Instant::now();
        let mut rows = fixture();
        rows[0].path = PathBuf::from("card/../other");
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&rows[0]));
        assert_eq!(selected.resolve(Some(receipt), &rows, root), Err(Unavailable::RootMissing));
    }

    #[test]
    fn m5_storage_details_no_special_case_needed_for_one_real_library() {
        let receipt = Instant::now();
        let [internal, _] = fixture();
        let selected = ReadOnlyLibrarySelection::from_visible_row(receipt, root(&internal));
        assert_eq!(
            selected.resolve(Some(receipt), std::slice::from_ref(&internal), root),
            Ok(&internal)
        );
    }

    #[test]
    #[ignore = "negative: match the old 1fa fixed drive_index=0 against the second row"]
    fn historical_fixed_zero_does_not_select_the_requested_second_library() {
        let rows = fixture();
        let clicked_root = root(&rows[1]);
        // 1fa explicitly pairs its single open row with drive_index: 0.
        let old_route_index = 0;
        assert_eq!(root(&rows[old_route_index]), clicked_root);
    }
}
