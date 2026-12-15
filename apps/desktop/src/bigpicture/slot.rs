//! An explicit installation is scoped to this visit, never a global preference.
use super::{BigPicture, Frame, Page, SteamApp, paint, screens};
use crate::builtin::library::MainAction;
use egui::{Id, Rect, Ui, pos2, vec2};
use i18n::t;
use local::odin_storage::{self, GameTarget, LibraryId, StorageError};
use model::{AppId, InstalledGame, SteamId};
use std::path::PathBuf;
use ui::{icons, widgets as w};

pub(super) struct Slot<V = LibraryId> {
    app: Option<AppId>,
    picked: Option<Pick<V>>,
}

struct Pick<V> {
    owner: SteamId,
    root: PathBuf,
    dir: PathBuf,
    volume: V,
}

impl<V> Default for Slot<V> {
    fn default() -> Self {
        Self {
            app: None,
            picked: None,
        }
    }
}

impl<V: PartialEq> Slot<V> {
    pub(super) fn retire(&mut self) {
        // A vanished selection must not silently turn into the remaining copy.
        self.picked = None;
    }

    // Settings can open Manage directly for pending cloud saves. A previous
    // game's visit must not supply that page with a silent copy selection.
    fn leave_visit(&mut self, stack: &[Page]) {
        if stack.is_empty() || matches!(stack, [Page::Settings]) {
            self.retire();
        }
    }

    pub(super) fn active(&self, id: AppId) -> bool {
        self.app == Some(id)
    }

    fn resolve<'a>(
        &self,
        id: AppId,
        owner: SteamId,
        rows: &'a [InstalledGame],
        scan: impl FnOnce(&std::path::Path) -> Option<V>,
    ) -> Option<&'a InstalledGame> {
        let pick = self.picked.as_ref()?;
        if !self.active(id) || owner == 0 || pick.owner != owner {
            return None;
        }
        let game = local::odin_verify::manual_targets(id, rows)
            .find(|g| g.library == pick.root && g.install_dir == pick.dir)?;
        (scan(&game.library).as_ref() == Some(&pick.volume)).then_some(game)
    }
}

// Install discovery also checks write access and space. Only those failures
// permit a separate read-only identity. Missing/replaced drives stay missing.
fn play_identity<V>(scan: Result<V, StorageError>, read: impl FnOnce() -> Option<V>) -> Option<V> {
    match scan {
        Ok(volume) => Some(volume),
        Err(StorageError::ReadOnly | StorageError::PermissionDenied | StorageError::SpaceUnknown) => read(),
        Err(_) => None,
    }
}

impl Slot {
    pub(super) fn selected<'a>(&self, app: &'a SteamApp, id: AppId) -> Option<&'a InstalledGame> {
        self.resolve(id, app.state.steam_id, &app.local.installations, |root| {
            play_identity(odin_storage::scanned_library(root), || {
                self.picked.as_ref().map(|pick| pick.volume.clone())
            })
        })
    }

    pub(super) fn volume_for_action(
        &self, app: &SteamApp, id: AppId, action: MainAction,
    ) -> Result<Option<LibraryId>, ()> {
        if !self.active(id) || !matches!(action, MainAction::Play | MainAction::Update) {
            return Ok(None);
        }
        if action == MainAction::Update {
            return self.valid_now(app, id).then_some(None).ok_or(());
        }
        let game = self.selected(app, id).ok_or(())?;
        let volume = &self.picked.as_ref().ok_or(())?.volume;
        volume.check_launch(&game.install_dir).map_err(|_| ())?;
        Ok(Some(volume.clone()))
    }

    pub(super) fn valid_now(&self, app: &SteamApp, id: AppId) -> bool {
        if !self.active(id) {
            return true;
        }
        self.selected(app, id)
            .zip(self.picked.as_ref())
            .is_some_and(|(game, pick)| present(game, &pick.volume))
    }
}

fn present(game: &InstalledGame, volume: &LibraryId) -> bool {
    let Some(folder) = game.install_dir.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    odin_storage::recheck(&game.library, Some(volume))
        .and_then(|lib| lib.check_game(folder, GameTarget::Existing))
        .is_ok_and(|file| file.is_some())
}

pub(super) fn multiple(app: &SteamApp, id: AppId) -> bool {
    !app.demo
        && app
            .local
            .installations
            .iter()
            .filter(|g| g.app_id == id)
            .nth(1)
            .is_some()
}

// A visit resets Slot, not the fact that this user saw multiple copies.
// Store only an in-memory prompt flag, never a destination or mount ID.
fn prompt_key(owner: SteamId, id: AppId) -> Id {
    Id::unique(("bp-copy-reselect", owner, id))
}

pub(super) fn needs_picker(ctx: &egui::Context, app: &SteamApp, id: AppId) -> bool {
    if multiple(app, id) {
        return true;
    }
    let owner = app.state.steam_id;
    !app.demo && owner != 0
        && ctx.data(|d| d.get_temp::<bool>(prompt_key(owner, id)).unwrap_or(false))
        && app.local.installations.iter().any(|game| game.app_id == id)
}

// A card can be replaced under the same path while the picker stays open.
fn shown_copy<V: PartialEq>(previous: Option<(u64, V)>, frame: u64, volume: &V) -> bool {
    previous.is_some_and(|(seen, old)| seen.saturating_add(1) == frame && &old == volume)
}

pub(super) fn gate(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32) -> Option<f32> {
    let id = match bp.page() {
        Page::Game(id)
        | Page::GameManage(id)
        | Page::GameLanguage(id)
        | Page::Compatibility(id) => id,
        _ => {
            bp.slot.leave_visit(&bp.stack);
            return None;
        }
    };
    if !bp.slot.active(id) {
        if !needs_picker(ui.ctx(), f.app, id) {
            return None;
        }
        bp.slot = Slot {
            app: Some(id),
            picked: None,
        };
    }
    if bp.slot.selected(f.app, id).is_some() {
        return None;
    }
    bp.slot.retire();
    bp.manage = Default::default();
    bp.compat_cache = None;
    bp.odin_display_cache = None;
    let owner = f.app.state.steam_id;
    let several = multiple(f.app, id);
    if several && owner != 0 {
        ui.ctx().data_mut(|d| d.insert_temp(prompt_key(owner, id), true));
    }
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1040.0 * s);
    let mut y = top + 24.0 * s;
    screens::heading(ui, f, &mut y, t!("Choose an installed copy"));
    let title = f.app.state.app_name(id).filter(|name| !name.trim().is_empty())
        .or_else(|| f.app.local.games.iter().find(|game| game.app_id == id).map(|game| game.name.as_str()));
    if let Some(name) = title.filter(|name| !name.trim().is_empty()) {
        y = paint::wrapped(ui.painter(), pos2(left, y), name, w::font(24.0 * s),
            f.t.text, width, 2).bottom() + 10.0 * s;
    }
    y = paint::wrapped(ui.painter(), pos2(left, y), t!("This choice applies to this visit. Branch and DLC preferences are shared across copies."),
        w::font(19.0 * s), f.t.text_dim, width, usize::MAX).bottom() + 16.0 * s;
    if !several && f.app.local.installations.iter().any(|game| game.app_id == id) {
        y = paint::wrapped(ui.painter(), pos2(left, y),
            t!("Only one copy is listed. Select it or reconnect the other drive and recheck storage."),
            w::font(19.0 * s), f.t.text, width, usize::MAX).bottom() + 16.0 * s;
    }
    let back = Id::unique(("slot-back", owner, id));
    bp.preferred = Some(back);
    if screens::compact_row(
        bp,
        ui,
        f,
        back,
        Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s)),
        icons::X,
        t!("Back"),
        "",
    )
    .activated
    {
        bp.back(f.now);
        return Some(y - top + 80.0 * s);
    }
    y += 76.0 * s;
    // A rescan must retire every previously shown identity, even when the
    // replacement card uses the same path and is itself read-only.
    type Seen = (u64, Option<LibraryId>);
    let key_for = |game: &InstalledGame| Id::unique(("bp-copy", owner, id, &game.library, &game.install_dir));
    let can_activate = ui.is_enabled()
        && super::handoff::focused(ui.ctx())
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none();
    let mut count = 0;
    for game in local::odin_verify::manual_targets(id, &f.app.local.installations) {
        if owner == 0 || f.app.state.phase != client::state::Phase::LoggedIn {
            continue;
        }
        let key = key_for(game);
        let stamp = key.with("shown-copy");
        let frame = ui.ctx().cumulative_frame_nr();
        let last = ui.ctx().data(|data| data.get_temp::<Seen>(stamp));
        // Probe at most once per uninterrupted appearance, including failures.
        let volume = play_identity(odin_storage::scanned_library(&game.library), || {
            match &last {
                Some((old, value)) if old.saturating_add(1) >= frame => value.clone(),
                _ => LibraryId::for_launch(&game.library).ok(),
            }
        });
        let shown = shown_copy(last, frame, &volume);
        ui.ctx().data_mut(|data| data.insert_temp(stamp, (frame, volume.clone())));
        let Some(volume) = volume else { continue };
        count += 1;
        let location = crate::builtin::library::install_storage::location(
            &game.library, &f.app.local.steam_root, Some(volume.mount_point()),
        );
        let primary = several && f.app.local.games.iter().any(|row| {
            row.app_id == id && row.library == game.library && row.install_dir == game.install_dir
        });
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            &game.install_dir.display().to_string(),
            w::font(19.0 * s),
            f.t.text,
            width,
            usize::MAX,
        )
        .bottom()
            + 6.0 * s;
        let label = if game.state == model::InstallState::UpdateRequired {
            t!("Update required")
        } else {
            t!("Installed")
        };
        let label = if primary {
            format!("{} · {label} · {location}", t!("Default copy"))
        } else {
            format!("{label} · {location}")
        };
        let label = label.as_str();
        let hit = screens::compact_row(
            bp,
            ui,
            f,
            key,
            Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s)),
            icons::DRIVES,
            label,
            &ui::bytes(game.size_on_disk),
        );
        y += 80.0 * s;
        if hit.activated && can_activate {
            bp.focus.pause_frame();
            bp.focus.current = None;
            if shown && volume.check_launch(&game.install_dir).is_ok() {
                bp.slot.picked = Some(Pick {
                    owner,
                    root: game.library.clone(),
                    dir: game.install_dir.clone(),
                    volume,
                });
                if !several {
                    ui.ctx().data_mut(|d| d.remove::<bool>(prompt_key(owner, id)));
                }
            } else {
                ui.ctx().data_mut(|data| data.remove::<Seen>(stamp));
                f.actions.push(extensions::Action::Toast(
                    t!("Install folder unavailable").into(),
                ));
            }
            ui.ctx().request_repaint();
            return Some(y - top);
        }
    }
    if count == 0 {
        screens::heading(ui, f, &mut y, t!("Install folder unavailable"));
    }
    if owner != 0 && f.app.state.phase == client::state::Phase::LoggedIn
        && f.app.local.steam_root.is_absolute() && client::store::preview_root().is_none()
    {
        let refresh = screens::compact_row(
            bp, ui, f, Id::unique(("slot-refresh", owner, id)),
            Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s)),
            icons::DRIVES, t!("Recheck storage"), "",
        );
        y += 76.0 * s;
        if refresh.activated && can_activate {
            ui.ctx().data_mut(|data| {
                for game in local::odin_verify::manual_targets(id, &f.app.local.installations) {
                    data.remove::<Seen>(key_for(game).with("shown-copy"));
                }
            });
            // Keep this visit in the picker even if only one copy remains.
            bp.focus.pause_frame();
            bp.focus.current = None;
            screens::forget_folder_check(ui.ctx());
            f.actions.push(extensions::Action::ReloadLocal);
            ui.ctx().request_repaint();
        }
    }
    Some(y - top + 32.0 * s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(root: &str) -> InstalledGame {
        let library = PathBuf::from(root);
        InstalledGame {
            app_id: 42,
            name: "同名".into(),
            install_dir: library.join("steamapps/common/Same"),
            library,
            size_on_disk: 1,
            last_updated: Some(5),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        }
    }

    #[test]
    fn home_manage_starts_a_new_visit_without_resetting_nested_management() {
        let mut bp = BigPicture::default();
        bp.slot.app = Some(42);
        bp.open(Page::GameManage(42), 1.0);
        assert!(!bp.slot.active(42));
        bp.back(2.0);
        bp.open(Page::Game(42), 3.0);
        bp.slot.app = Some(42);
        bp.open(Page::GameManage(42), 4.0);
        assert!(bp.slot.active(42));
    }

    #[test]
    fn manual_slot_never_falls_back_to_the_other_volume() {
        let a = game("/internal");
        let mut b = game("/sd");
        b.state = model::InstallState::UpdateRequired;
        let mut slot = Slot {
            app: Some(42),
            picked: Some(Pick {
                owner: 7,
                root: b.library.clone(),
                dir: b.install_dir.clone(),
                volume: 9,
            }),
        };
        let scan = |_: &std::path::Path| Some(9);
        for pair in [[a.clone(), b.clone()], [b.clone(), a.clone()]] {
            let picked = slot.resolve(42, 7, &pair, scan).unwrap();
            assert_eq!(picked.install_dir, b.install_dir);
            assert_eq!(picked.state, model::InstallState::UpdateRequired);
            assert!(slot.resolve(42, 8, &pair, scan).is_none());
            assert!(slot.resolve(42, 7, &pair, |_| Some(10)).is_none());
            assert!(slot.resolve(42, 7, &pair, |_| None).is_none());
            assert!(slot.resolve(43, 7, &pair, scan).is_none());
        }
        assert!(slot.resolve(42, 7, &[a], scan).is_none());
        assert!(slot.resolve(42, 7, &[b.clone(), b.clone()], scan).is_none());
        let mut changed = b.clone();
        changed.install_dir.set_file_name("Different");
        assert!(slot.resolve(42, 7, &[changed], scan).is_none());
        slot.retire();
        assert!(slot.active(42));
        assert!(slot.resolve(42, 7, &[b], scan).is_none());
    }
}

#[cfg(test)]
#[test]
fn picker_rejects_same_path_replacement() {
    assert!(!shown_copy(Some((8, 12)), 9, &13));
    assert!(shown_copy(Some((9, 13)), 10, &13));
}

#[cfg(test)]
#[test]
fn settings_does_not_reuse_a_finished_visit() {
    let mut slot = Slot {
        app: Some(42),
        picked: Some(Pick { owner: 7, root: "/sd".into(), dir: "/sd/game".into(), volume: 3 }),
    };
    slot.leave_visit(&[Page::Game(42), Page::GameManage(42), Page::Settings]);
    assert!(slot.picked.is_some());
    slot.leave_visit(&[Page::Settings]);
    assert!(slot.picked.is_none());
    assert!(slot.active(42));
}

#[cfg(test)]
#[test]
fn only_write_or_space_failures_allow_a_read_only_probe() {
    assert_eq!(play_identity(Err(StorageError::ReadOnly), || Some(7)), Some(7));
    assert_eq!(play_identity(Err(StorageError::PermissionDenied), || Some(8)), Some(8));
    assert_eq!(play_identity(Ok(4), || panic!("already known")), Some(4));
    for error in [StorageError::Unavailable, StorageError::LibraryChanged, StorageError::UnsafeDirectory] {
        assert_eq!(play_identity::<u64>(Err(error), || panic!("do not replace")), None);
    }
}
