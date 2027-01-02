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

    fn admit_picker(&mut self, id: AppId, soundtrack: bool, needed: impl FnOnce() -> bool) -> bool {
        // A PICS refresh can resolve the kind without reopening the detail.
        // A prior game-copy choice must not keep the soundtrack page covered.
        if soundtrack {
            if self.active(id) {
                *self = Self::default();
            }
            return false;
        }
        if !self.active(id) {
            if !needed() {
                return false;
            }
            *self = Self { app: Some(id), picked: None };
        }
        true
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
    if crate::builtin::is_soundtrack_app(&app.state, &app.local, id) {
        return false;
    }
    needs_game_picker(ctx, app, id)
}

fn needs_game_picker(ctx: &egui::Context, app: &SteamApp, id: AppId) -> bool {
    if multiple(app, id) {
        return true;
    }
    let owner = app.state.steam_id;
    !app.demo && owner != 0
        && ctx.data(|d| d.get_temp::<bool>(prompt_key(owner, id)).unwrap_or(false))
        && app.local.installations.iter().any(|game| game.app_id == id)
}

// A release can arrive several frames after a card was replaced at the
// same path. Keep a widget ID only for one uninterrupted volume identity.
fn copy_epoch<V: PartialEq>(previous: Option<&(u64, u64, V)>, frame: u64, volume: &V) -> u64 {
    previous.filter(|(seen, _, old)| {
        (*seen..=seen.saturating_add(1)).contains(&frame) && old == volume
    }).map_or(frame, |(_, first, _)| *first)
}

fn can_activate(bp: &BigPicture, ui: &Ui, stable: bool, exiting: bool) -> bool {
    stable && ui.is_enabled() && !bp.focus.moved && !exiting
        && super::handoff::focused(ui.ctx())
        && !bp.launch_overlay_blocks_background()
        && bp.menu.is_none() && bp.quick_access.is_none()
        && !bp.osk_open() && !bp.cloud_conflict.is_open() && !bp.pin_modal_open()
        && !bp.is_lock_screen_active() && !bp.activate_product.is_open()
        && bp.game_gear_menu.is_none() && bp.library_filter_drawer.is_none()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
}

// Recheck pass validity after the actual row painter as well as at entry.
fn row_activated(bp: &BigPicture, ui: &Ui, can_activate: bool, activated: bool) -> bool {
    can_activate && activated && !bp.focus.moved && ui.is_enabled()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
}

// Keep the logical focus/volume keys stable, but never lend their pointer
// contact or warm-list receipt to a new page visit or login/viewport.
fn picker_visit(owner: SteamId, app: AppId, login: u64, visit: u64, viewport: egui::ViewportId) -> Id {
    Id::unique(("bp-slot-visit", owner, app, login, visit, viewport))
}

fn picker_row_pointer_current(ui: &Ui, owner: Id, rect: Rect, active: bool,
    response: Option<&egui::Response>) -> bool {
    let clicked = response.is_some_and(|r| r.clicked());
    let primary = response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
    let down = response.is_some_and(|r| r.is_pointer_button_down_on());
    // Even an inactive row must retire its contact. A replacement rect, a
    // partially clipped row, a crossed/duplicated primary edge, or an old
    // press from another visit is not permission to select a copy.
    let (pointer_ok, _) = super::steam_ui::primitives::visible_selection_pointer(
        ui, owner, rect, ui.clip_rect(), active, primary, down);
    !clicked || pointer_ok
}

fn guarded_row_activated(bp: &BigPicture, ui: &Ui, owner: Id, rect: Rect,
    allowed: bool, hit: &super::focus::Hit) -> bool {
    let active = row_activated(bp, ui, allowed, true)
        && ui.is_visible() && !ui.is_sizing_pass();
    // compact_row's Steam skin keeps a 44pt minimum hit target. Observe
    // that exact geometry, not its clipped Response or pre-adjusted height.
    let rect = if super::steam_skin_switch::is_steam_skin_ctx(ui.ctx()) && rect.height() < 44.0 {
        Rect::from_min_size(rect.min, vec2(rect.width(), 44.0))
    } else { rect };
    let pointer_current = picker_row_pointer_current(ui, owner, rect, active, hit.response.as_ref());
    active && hit.activated && pointer_current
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
    let soundtrack = crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, id);
    if !bp.slot.admit_picker(id, soundtrack, || needs_game_picker(ui.ctx(), f.app, id)) {
        return None;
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
    type Seen = (u64, u64, Option<LibraryId>);
    let frame = ui.ctx().cumulative_frame_nr();
    let visit = picker_visit(owner, id, f.app.state.launch_epoch, bp.page_focus_epoch, ui.ctx().viewport_id());
    let key_for = |game: &InstalledGame| Id::unique(("bp-copy", owner, id, &game.library, &game.install_dir));
    let mut visible = Vec::new();
    for game in local::odin_verify::manual_targets(id, &f.app.local.installations) {
        if owner == 0 || f.app.state.phase != client::state::Phase::LoggedIn {
            continue;
        }
        let key = key_for(game);
        let stamp = key.with("shown-copy");
        let last = ui.ctx().data(|data| data.get_temp::<Seen>(stamp));
        // Probe at most once per uninterrupted appearance, including failures.
        let volume = play_identity(odin_storage::scanned_library(&game.library), || {
            match &last {
                Some((old, _, value)) if old.saturating_add(1) >= frame => value.clone(),
                _ => LibraryId::for_launch(&game.library).ok(),
            }
        });
        let first = copy_epoch(last.as_ref(), frame, &volume);
        ui.ctx().data_mut(|data| data.insert_temp(stamp, (frame, first, volume.clone())));
        let Some(volume) = volume else { continue };
        visible.push((game, key.with(first), stamp, volume, frame > first));
    }
    visible.sort_by(|a, b| a.0.library.cmp(&b.0.library));
    let keys: Vec<_> = visible.iter().map(|row| row.1).collect();
    let stable = ui.ctx().data_mut(|data| {
        let stamp = visit.with("bp-copy-list");
        let old = data.get_temp::<(u64, u64, Vec<Id>)>(stamp);
        let first = copy_epoch(old.as_ref(), frame, &keys);
        data.insert_temp(stamp, (frame, first, keys));
        frame > first
    });
    if !stable {
        ui.ctx().request_repaint();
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
    if visible.len() == 1 {
        y = paint::wrapped(ui.painter(), pos2(left, y),
            t!("Only one copy is listed. Select it or reconnect the other drive and recheck storage."),
            w::font(19.0 * s), f.t.text, width, usize::MAX).bottom() + 16.0 * s;
    }
    let mut can_activate = can_activate(bp, ui, stable, f.app.exiting);
    let back = Id::unique(("slot-back", owner, id));
    bp.preferred = Some(back);
    let back_rect = Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
    let hit = screens::compact_row(
        bp,
        ui,
        f,
        back,
        back_rect,
        icons::X,
        t!("Back"),
        "",
    );
    if guarded_row_activated(bp, ui, visit.with(back), back_rect, can_activate, &hit) {
        bp.back(f.now);
        return Some(y - top + 80.0 * s);
    }
    y += 76.0 * s;
    if owner != 0 && f.app.state.phase == client::state::Phase::LoggedIn
        && f.app.local.steam_root.is_absolute() && client::store::preview_root().is_none()
    {
        let refresh_id = Id::unique(("slot-refresh", owner, id));
        let refresh_rect = Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
        let refresh = screens::compact_row(
            bp, ui, f, refresh_id,
            refresh_rect,
            icons::DRIVES, t!("Recheck storage"), "",
        );
        y += 76.0 * s;
        if guarded_row_activated(bp, ui, visit.with(refresh_id), refresh_rect, can_activate, &refresh) {
            can_activate = false;
            ui.ctx().data_mut(|data| {
                for game in local::odin_verify::manual_targets(id, &f.app.local.installations) {
                    data.remove::<Seen>(key_for(game).with("shown-copy"));
                }
            });
            // Keep this visit in the picker even if only one copy remains.
            bp.focus.current = Some(refresh_id);
            screens::forget_folder_check(ui.ctx());
            f.actions.push(extensions::Action::ReloadLocal);
            ui.ctx().request_repaint();
        }
    }
    let count = visible.len();
    for (game, key, stamp, volume, shown) in visible {
        let location = crate::builtin::library::install_storage::location(
            &game.library, &f.app.local.steam_root, Some(volume.mount_point()),
        );
        let primary = count > 1 && f.app.local.games.iter().any(|row| {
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
        let size = if game.size_on_disk == 0 { String::new() } else { ui::bytes(game.size_on_disk) };
        let copy_rect = Rect::from_min_size(pos2(left, y), vec2(width, 58.0 * s));
        let hit = screens::compact_row(
            bp,
            ui,
            f,
            key,
            copy_rect,
            icons::DRIVES,
            &label,
            &size,
        );
        y += 80.0 * s;
        if guarded_row_activated(bp, ui, visit.with(key), copy_rect, can_activate && shown, &hit) {
            bp.focus.pause_frame();
            bp.focus.current = None;
            if volume.check_launch(&game.install_dir).is_ok() {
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
    fn m49g_late_soundtrack_kind_retires_only_its_game_copy_visit() {
        let mut slot = Slot::<u64>::default();
        assert!(slot.admit_picker(42, false, || true));
        assert!(slot.active(42));
        slot.picked = Some(Pick { owner: 7, root: "/sd".into(), dir: "/sd/game".into(), volume: 3 });

        // Browsing another soundtrack cannot adopt or erase this choice.
        assert!(!slot.admit_picker(43, true, || panic!("soundtrack copy discovery")));
        assert!(slot.active(42));
        assert_eq!(slot.picked.as_ref().map(|pick| pick.volume), Some(3));

        // Confirming this AppID as music in-place must expose its real page
        // immediately, without selecting a replacement game volume.
        assert!(!slot.admit_picker(42, true, || panic!("soundtrack copy discovery")));
        assert!(!slot.active(42));
        assert!(slot.picked.is_none());
        assert!(!slot.admit_picker(42, true, || panic!("soundtrack copy discovery")));

        // A later ordinary game visit is genuinely fresh.
        assert!(!slot.admit_picker(42, false, || false));
        assert!(slot.admit_picker(42, false, || true));
        assert!(slot.active(42));
        assert!(slot.picked.is_none());
        assert!(slot.admit_picker(42, false, || panic!("unchanged active game visit")));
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
fn w53_slot_gate_fences_back_and_copy_activation_on_first_frame_and_under_guide_or_launch_modal() {
    use super::focus::Place;
    // Run the same copy_epoch, activation gate and Focus::item hit producer
    // that compact_row uses. No real drive, app launch, or ReloadLocal is needed
    // to test admission to Back/Recheck/copy actions.
    for lang in ["en-US", "zh-CN"] {
        for zoom in [1.0_f32, 1.5] {
            for (index, label) in ["Back", "Recheck storage", "Installed"].into_iter().enumerate() {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                ctx.set_zoom_factor(zoom);
                ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
                let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0) / zoom);
                let row = Rect::from_min_size(pos2(28.0, 70.0 + 76.0 * index as f32), vec2(300.0, 58.0));
                let key = Id::new(("w53-slot-action", index));
                let mut bp = BigPicture::default();
                bp.active = true;
                bp.focus.current = Some(key);
                let keys = vec![key];
                let mut old = None;
                let pointer = |pressed| egui::Event::PointerButton {
                    pos: row.center(), button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                for (n, case) in ["first", "warm", "guide-down", "guide-up",
                    "launch-down", "launch-up", "unfocused", "disabled", "moved",
                    "exiting", "discard", "warm", "fresh"].into_iter().enumerate() {
                    bp.guide_chord_sheet = case.starts_with("guide-");
                    bp.launch_dialog = case.starts_with("launch-");
                    let events = if case.ends_with("-down") {
                        vec![egui::Event::PointerMoved(row.center()), pointer(true)]
                    } else if case.ends_with("-up") {
                        vec![pointer(false)]
                    } else { Vec::new() };
                    let mut admissions = Vec::new();
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(view), time: Some(1.0 + n as f64 / 10.0),
                        events, focused: case != "unfocused", ..Default::default()
                    }, |ui| {
                        let frame = ctx.cumulative_frame_nr();
                        let first = copy_epoch(old.as_ref(), frame, &keys);
                        old = Some((frame, first, keys.clone()));
                        let stable = frame > first;
                        if case == "disabled" { ui.disable(); }
                        bp.focus.begin(ui, None, case != "warm");
                        if case == "moved" { bp.focus.moved = true; }
                        let admitted = can_activate(&bp, ui, stable, case == "exiting");
                        let hit = bp.focus.item(ui, key, row, ui.clip_rect(), Place::Page);
                        ui.painter().text(row.center(), egui::Align2::CENTER_CENTER,
                            i18n::tr_for_code(lang, label), egui::FontId::proportional(18.0),
                            egui::Color32::WHITE);
                        // Discard after entry, before consuming the actual row hit.
                        if case == "discard" && ctx.current_pass_index() == 0 {
                            ctx.request_discard("w53 slot stale sizing pass");
                        }
                        let owner = picker_visit(7, 42, 3, 1, ctx.viewport_id()).with(key);
                        let active = guarded_row_activated(&bp, ui, owner, row, admitted, &hit);
                        admissions.push((ctx.current_pass_index(), ctx.will_discard(), admitted, active));
                        bp.focus.end(&[key], key);
                    });
                    textures.finish(&mut out);
                    if case == "fresh" {
                        assert!(admissions.iter().any(|(_, _, permitted, hit)| *permitted && *hit), "{label} did not accept fresh A");
                    } else {
                        assert!(admissions.iter().all(|(_, _, _, hit)| !*hit), "{label}: {case}");
                    }
                    if matches!(case, "first" | "guide-down" | "guide-up" | "launch-down" | "launch-up"
                        | "unfocused" | "disabled" | "moved" | "exiting") {
                        assert!(admissions.iter().all(|(_, _, permitted, _)| !*permitted), "{case}");
                    }
                    if case == "discard" {
                        assert!(admissions.iter().any(|(_, discarded, _, _)| *discarded));
                        assert!(admissions.iter().any(|(pass, _, permitted, _)| *pass > 0 && !*permitted));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn picker_rejects_same_path_replacement() {
    let row = Id::unique("same-path");
    let old = copy_epoch(Some(&(8, 3, 12)), 9, &12);
    let swapped = copy_epoch(Some(&(9, old, 12)), 10, &13);
    let release = copy_epoch(Some(&(10, swapped, 13)), 11, &13);
    assert_eq!(old, 3);
    assert_eq!(swapped, 10);
    assert_eq!(swapped, release);
    assert_ne!(row.with(old), row.with(release));
    assert_eq!(copy_epoch(Some(&(11, release, 13)), 13, &13), 13);
}

#[cfg(test)]
#[test]
fn picker_requires_an_unchanged_row_layout_before_accepting_input() {
    let both = (20, 16, vec![1, 2]);
    let only = vec![2];
    assert_eq!(copy_epoch(Some(&both), 21, &only), 21);
    let reflow = (21, 21, only.clone());
    assert_eq!(copy_epoch(Some(&reflow), 21, &only), 21);
    assert_eq!(copy_epoch(Some(&reflow), 22, &only), 21);
    assert_eq!(copy_epoch(Some(&reflow), 22, &both.2), 22);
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

#[cfg(test)]
#[test]
fn m50q_slot_pointer_press_never_crosses_geometry_visibility_or_visit() {
    use egui::{Event, Modifiers, PointerButton, RawInput, Sense};
    for (index, label) in ["Back", "Recheck storage", "Installed"].into_iter().enumerate() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_size(pos2(30.0, 80.0), vec2(280.0, 58.0));
        let moved = rect.translate(vec2(12.0, 0.0));
        let point = rect.center();
        let widget = Id::unique(("m50q-slot-row", index));
        let visit = picker_visit(7, 42, 3, 10, egui::ViewportId::ROOT);
        let next = picker_visit(7, 42, 3, 11, egui::ViewportId::ROOT);
        let old_owner = visit.with(widget);
        let new_owner = next.with(widget);
        let button = |pressed| Event::PointerButton { pos: point,
            button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let down = || vec![Event::PointerMoved(point), button(true)];
        let up = || vec![button(false)];
        let mut frame = |bounds: Rect, owner, active, events| {
            let mut result = (false, false);
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0))),
                focused: true, events, ..Default::default()
            }, |ui| {
                let response = ui.interact(bounds, widget, Sense::click());
                let clicked = response.clicked();
                let current = picker_row_pointer_current(ui, owner, bounds, active, Some(&response));
                result = (clicked, active && clicked && current);
            });
            textures.finish(&mut out);
            result
        };
        frame(rect, old_owner, true, vec![]);
        frame(rect, old_owner, true, down());
        let reflow = frame(moved, old_owner, true, up());
        assert!(reflow.0, "{label}: same logical widget actually clicked after reflow");
        assert!(!reflow.1, "{label}: reflow cannot borrow old down");
        frame(rect, old_owner, true, vec![]);
        frame(rect, old_owner, true, down());
        assert_eq!(frame(rect, old_owner, true, up()), (true, true), "{label}: fresh tap");
        frame(rect, old_owner, true, down());
        frame(rect, old_owner, false, vec![]); // guide/menu/launch cover
        assert!(!frame(rect, old_owner, true, up()).1, "{label}: cover retired contact");
        frame(rect, old_owner, true, vec![]);
        frame(rect, old_owner, true, down());
        assert!(!frame(rect, new_owner, true, up()).1, "{label}: route visit retired contact");
        frame(rect, new_owner, true, vec![]);
        frame(rect, new_owner, true, down());
        assert_eq!(frame(rect, new_owner, true, up()), (true, true), "{label}: fresh visit tap");
        frame(rect, new_owner, true, down());
        assert!(!frame(rect, new_owner, true, vec![button(false), button(true), button(false)]).1,
            "{label}: competing double contact cannot duplicate an action");
    }
}

#[cfg(test)]
#[test]
fn m50q_slot_visit_fences_list_warmth_even_when_copy_keys_unchanged() {
    let ctx = egui::Context::default();
    let a = picker_visit(7, 42, 3, 10, egui::ViewportId::ROOT).with("bp-copy-list");
    let b = picker_visit(7, 42, 3, 11, egui::ViewportId::ROOT).with("bp-copy-list");
    let login = picker_visit(7, 42, 4, 10, egui::ViewportId::ROOT).with("bp-copy-list");
    let viewport = picker_visit(7, 42, 3, 10, egui::ViewportId::from_hash_of("new viewport")).with("bp-copy-list");
    let keys = vec![Id::unique("same path and volume")];
    ctx.data_mut(|data| data.insert_temp(a, (8u64, 7u64, keys.clone())));
    for scope in [b, login, viewport] {
        let old = ctx.data(|d| d.get_temp::<(u64,u64,Vec<Id>)>(scope));
        assert_eq!(copy_epoch(old.as_ref(), 9, &keys), 9);
    }
    let old = ctx.data(|d| d.get_temp::<(u64,u64,Vec<Id>)>(a));
    assert_eq!(copy_epoch(old.as_ref(), 9, &keys), 7);
}
