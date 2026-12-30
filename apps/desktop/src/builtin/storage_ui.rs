//! Shared modals and progress panels for moving, backing up, and restoring games.

use client::Command;
use egui::{Align, Layout, Ui, vec2};
use extensions::{Action, Ctx};
use i18n::t;
use local::manage::BackupInfo;
#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
use local::manage::available_space;
use model::{AppId, InstalledGame, art};
use std::path::{Path, PathBuf};
use ui::{Theme, icons, widgets as w};

/// Modal state for moving, backing up, or restoring a game.
pub(super) enum StorageDialog {
    Move(MoveDialog),
    Backup(BackupDialog),
    Restore(RestoreDialog),
}

impl StorageDialog {
    pub(super) fn show(&mut self, ui: &Ui, t: &Theme, ctx: &mut Ctx, salt: &str) -> bool {
        match self {
            StorageDialog::Move(d) => d.show(ui, t, ctx, salt),
            StorageDialog::Backup(d) => d.show(ui, t, ctx, salt),
            StorageDialog::Restore(d) => d.show(ui, t, ctx, salt),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod volumes {
    use super::*;
    use super::super::library::install_storage::{self, Picker, Probe};
    use local::odin_storage::{LibraryId, StorageError};

    // Do not walk up to the parent filesystem for a removed card. An initial
    // suggestion may use the largest volume, but a refresh never changes it.
    fn default_volume<'a>(
        rows: &'a [(PathBuf, Probe)],
        libraries: &[PathBuf],
    ) -> Option<&'a (PathBuf, Probe)> {
        rows.iter()
            .filter(|(path, probe)| libraries.contains(path) && probe.is_ok())
            .max_by_key(|(_, probe)| probe.as_ref().ok().map(|(_, space)| space.available))
    }

    fn pinned_bytes(rows: &[(PathBuf, Probe)], path: &Path, selected: &Result<LibraryId, StorageError>) -> Result<u64, StorageError> {
        let (_, probe) = rows.iter().find(|(p, _)| p == path).ok_or(StorageError::Unavailable)?;
        let (id, space) = probe.as_ref().map_err(|e| *e)?;
        if selected.as_ref().ok() != Some(id) {
            return Err(StorageError::LibraryChanged);
        }
        space.require_peak(Some(0))?;
        Ok(space.available)
    }

    // An explicit press is the only live read here. The queued operation
    // still performs its own checks. Never dispatch from a refresh callback.
    pub(super) fn confirm(
        ui: &Ui, ctx: &mut Ctx, picker: &mut Picker, path: &Path, selected: &Result<LibraryId, StorageError>,
        required: Option<u64>,
    ) -> bool {
        let checked = (|| {
            let rows = picker.rows.get().ok_or(StorageError::SpaceUnknown)?;
            let shown = pinned_bytes(rows, path, selected)?;
            let id = selected.as_ref().map_err(|e| *e)?;
            let live = local::odin_storage::recheck(path, Some(id))?.space();
            live.require_peak(required)?;
            Ok::<_, StorageError>(live.available == shown)
        })();
        match checked {
            Ok(true) => return true,
            Ok(false) => ctx.toast(t!("Free space changed. Check the new value and confirm again.")),
            Err(error) => ctx.toast(install_storage::message(error)),
        }
        let mut choice = path.to_owned();
        picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut choice, true);
        false
    }

    pub(super) fn draw(
        ui: &mut Ui, t: &Theme, ctx: &Ctx, picker: &mut Picker,
        libraries: &[PathBuf], dest: &mut Option<PathBuf>, selected: &mut Result<LibraryId, StorageError>,
    ) -> Option<u64> {
        let again = w::button(ui, t, Some(icons::DRIVES), t!("Recheck storage"), w::Kind::Ghost, w::Size::Sm).clicked();
        let mut path = dest.clone().unwrap_or_default();
        picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut path, again);
        let Some(rows) = picker.rows.get() else {
            ui.label(w::text(t!("Checking storage…"), 13.0, t.text_dim));
            return None;
        };
        if dest.is_none() && let Some((root, probe)) = default_volume(rows, libraries) {
            *dest = Some(root.clone());
            *selected = probe.as_ref().map(|(id, _)| id.clone()).map_err(|e| *e);
        }
        for (root, probe) in rows.iter().filter(|(root, _)| libraries.contains(root)) {
            let folder = install_storage::destination(root, &ctx.local.steam_root, probe);
            let label = format!("{folder}   ·   {}", install_storage::label(probe));
            let marked = dest.as_ref() == Some(root)
                && probe.as_ref().is_ok_and(|(id, _)| selected.as_ref().ok() == Some(id));
            if ui.radio(marked, label).clicked() {
                *dest = Some(root.clone());
                *selected = probe.as_ref().map(|(id, _)| id.clone()).map_err(|e| *e);
            }
        }
        match pinned_bytes(rows, dest.as_deref()?, selected) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                ui.label(w::text(install_storage::message(e), 13.0, t.away));
                None
            }
        }
    }
}

pub(super) struct MoveDialog {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    picker: super::library::install_storage::Picker,
    game: InstalledGame,
    name: String,
    libraries: Vec<PathBuf>,
    dest: Option<PathBuf>,
    shader_cache_bytes: u64,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    source: Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    target: Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn source_current(game: &InstalledGame, rows: &[InstalledGame]) -> bool {
    let mut copies = rows.iter().filter(|g| g.app_id == game.app_id && g.library == game.library);
    copies.next().is_some_and(|g| {
        g.install_dir == game.install_dir && g.size_on_disk == game.size_on_disk
            && g.last_updated == game.last_updated && g.state == game.state
    }) && copies.next().is_none()
}

// The move worker tries rename first and checks the full peak (including
// workshop files) before falling back to copying. Installed bytes alone are
// not an additional space requirement for a move on the same mount.
fn move_space_ok(free: Option<u64>, installed: u64, may_rename: bool) -> bool {
    free.is_some_and(|bytes| bytes > 0 && (may_rename || bytes >= installed))
}

/// Minimum free-space estimate including safety headroom for cross-mount moves.
fn move_preflight_required_bytes(installed: u64, may_rename: bool) -> Option<u64> {
    if may_rename || installed == 0 {
        return Some(0);
    }
    let margin = (installed / 20).clamp(
        64 * 1024 * 1024,
        local::storage_breakdown::DEFAULT_MOVE_SAFETY_MARGIN_BYTES.max(512 * 1024 * 1024),
    );
    installed.checked_add(margin)
}

fn format_shader_cache_row(bytes: u64) -> Option<String> {
    (bytes > 0).then(|| format!("{}  ·  {}", t!("Shader cache"), ui::bytes(bytes)))
}

fn app_shader_cache_bytes(library: &Path, app_id: AppId) -> u64 {
    let dir = library
        .join("steamapps")
        .join("shadercache")
        .join(app_id.to_string());
    local::storage_breakdown::dir_size_no_symlinks(&dir)
}

impl MoveDialog {
    pub(super) fn new(game: InstalledGame, name: String, ctx: &Ctx) -> Self {
        let libraries: Vec<PathBuf> = ctx
            .local
            .libraries
            .iter()
            .filter(|l| !overlapping_move_library(l, &game.library))
            .cloned()
            .collect();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dest: Option<PathBuf> = None;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let dest = libraries
            .iter()
            .max_by_key(|l| available_space(l).unwrap_or(0))
            .cloned();
        let shader_cache_bytes = app_shader_cache_bytes(&game.library, game.app_id);
        Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            picker: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            source: local::odin_storage::scanned_library(&game.library),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: dest.as_deref().ok_or(local::odin_storage::StorageError::Unavailable)
                .and_then(local::odin_storage::scanned_library),
            game, name, libraries, dest, shader_cache_bytes,
        }
    }

    fn show(&mut self, ui: &Ui, t: &Theme, ctx: &mut Ctx, salt: &str) -> bool {
        let app = self.game.app_id;
        let blocked = storage_block(ctx.state, app);
        let need = self.game.size_on_disk;
        let mut go = false;
        let mut close = false;

        w::modal(ui.ctx(), egui::Id::unique(("move-game", salt, app))).show(ui.ctx(), |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(140.0, 65.0), egui::Sense::hover());
                w::image_or_skeleton(ui, t, r, &art::header(app), t.corner_small());
                ui.vertical(|ui| {
                    ui.label(w::text(t!("Move install folder"), 13.0, t.text_dim));
                    ui.label(w::text_bold(&self.name, 19.0, t.text));
                });
            });
            ui.add_space(10.0);
            ui.label(w::text(t!("Current folder:"), 12.5, t.text_dim));
            ui.add(egui::Label::new(w::text(self.game.install_dir.display().to_string(), 12.5, t.text).monospace()).wrap());
            ui.add_space(10.0);
            ui.label(w::text_medium(t!("Destination library folder"), 12.5, t.text_dim));
            if self.libraries.is_empty() {
                ui.label(w::text(t!("No other library folders configured yet. Add one below."), 13.0, t.text_faint));
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                let mut picked_dest = self.dest.clone().unwrap_or_default();
                for lib in &self.libraries {
                    let free = available_space(lib);
                    let label = format!(
                        "{}   ·   {}",
                        lib.display(),
                        t!("{size} free", size = free.map(ui::bytes).unwrap_or_else(|| "?".into()))
                    );
                    if w::radio_value(ui, t, &mut picked_dest, lib.clone(), w::text(label, 13.5, t.text)).changed() {
                        self.dest = Some(picked_dest.clone());
                    }
                }
            }
            if w::button(ui, t, Some(icons::FOLDER), t!("Choose another folder…"), w::Kind::Ghost, w::Size::Sm).clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    if overlapping_move_library(&p, &self.game.library)
                        || overlapping_move_library(&p, &self.game.install_dir)
                    {
                        ctx.toast(t!("Choose a different library folder."));
                    } else {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        match local::odin_storage::register_restore_library(&p) {
                            Ok(id) => {
                                self.target = Ok(id);
                                ctx.act(Action::ReloadLocal);
                                apply_destination_choice(&mut self.libraries, &mut self.dest, p, true);
                            }
                            Err(e) => {
                                ctx.toast(super::library::install_storage::message(e));
                            }
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        match local::add_library(&p) {
                            Ok(()) => {
                                ctx.act(Action::ReloadLocal);
                                apply_destination_choice(&mut self.libraries, &mut self.dest, p, true);
                            }
                            Err(e) => {
                                ctx.toast(format!("{}: {e}", p.display()));
                            }
                        }
                    }
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let free = volumes::draw(ui, t, ctx, &mut self.picker, &self.libraries, &mut self.dest, &mut self.target);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let free = self.dest.as_deref().and_then(available_space);
            ui.add_space(8.0);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let may_rename = self.source.as_ref().ok().zip(self.target.as_ref().ok())
                .is_some_and(|(from, to)| from.shares_rename_domain(to));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let may_rename = false;
            if need > 0 {
                let label = if may_rename {
                    format!("{}  ·  {}", t!("Size on disk"), ui::bytes(need))
                } else {
                    let display_need = move_preflight_required_bytes(need, false).unwrap_or(need);
                    t!("Space required: {size}", size = ui::bytes(display_need))
                };
                ui.label(w::text(label, 13.0, t.text));
            }
            if let Some(shader_line) = format_shader_cache_row(self.shader_cache_bytes) {
                ui.label(w::text(shader_line, 12.5, t.text_dim));
            }
            let enough_space = move_preflight_required_bytes(need, may_rename)
                .is_some_and(|required| move_space_ok(free, required, may_rename));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if self.dest.is_some() && free.is_none() {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("This library is offline")), 13.0, t.away));
            }
            if free.is_some() && !enough_space {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("Not enough free space on this drive.")), 13.0, t.danger));
            }
            if let Some(reason) = blocked {
                ui.label(w::text(format!("{}  {}", icons::WARNING, reason), 13.0, t.away));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let can = (!client::STANDALONE_ARM || free.is_some())
                    && self.dest.is_some() && enough_space && blocked.is_none();
                if ui.add_enabled_ui(can, |ui| w::button(ui, t, Some(icons::DRIVES), t!("Move"), w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    go = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });

        if go && let Some(dest_library) = self.dest.clone() {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !source_current(&self.game, &ctx.local.installations)
                || self.source.is_err()
                || local::odin_storage::scanned_library(&self.game.library) != self.source
            {
                ctx.toast(t!("Storage or session changed. Review the move again."));
                return false;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if self.target.is_err() || local::odin_storage::scanned_library(&dest_library) != self.target {
                ctx.toast(t!("Storage or session changed. Review the move again."));
                let mut choice = dest_library.clone();
                self.picker.refresh(ui, ctx.state.steam_id, &ctx.local.steam_root, &ctx.local.libraries, &mut choice, true);
                return true;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if library_contains_game(ctx.local.installations.iter(), app, &dest_library) {
                ctx.toast(t!("This game is already installed in this library folder."));
                return true;
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let same_mount_preflight = self.source.as_ref().ok().zip(self.target.as_ref().ok())
                .is_some_and(|(from, to)| from.shares_rename_domain(to));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !volumes::confirm(
                ui,
                ctx,
                &mut self.picker,
                &dest_library,
                &self.target,
                move_preflight_required_bytes(need, same_mount_preflight),
            ) {
                return true;
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let same_mount_preflight = false;
            let running_apps: Vec<AppId> = ctx.state.playing.into_iter().chain(ctx.state.launching).collect();
            // Even when no second copy is needed, a rename must not skip
            // the read-only, retained-prefix, or unknown-volume checks.
            if let Err(reason) = local::storage_breakdown::preflight_move_game_at_selection(
                &self.game, &dest_library, &running_apps, None,
                same_mount_preflight.then_some(16 * 1024 * 1024),
            ) {
                ctx.toast(t!("Move preflight check failed: {reason}", reason = reason));
                return true;
            }
            ctx.send(Command::MoveGame {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                selection: self.source.clone().and_then(|from| {
                    client::odin_storage::Selection::selected(from, self.target.clone()?)
                }),
                game: self.game.clone(), dest_library,
            });
            return false;
        }
        !close
    }
}

pub(super) struct BackupDialog {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    free: Option<u64>,
    game: InstalledGame,
    name: String,
    folder: Option<PathBuf>,
    target: Option<PathBuf>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    source: Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    selection: Result<local::odin_storage::BackupFolder, local::odin_storage::StorageError>,
}

impl BackupDialog {
    pub(super) fn new(game: InstalledGame, name: String) -> Self {
        Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            source: local::odin_storage::scanned_library(&game.library),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection: Err(local::odin_storage::StorageError::Unavailable),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            free: None,
            game, name, folder: None, target: None,
        }
    }

    fn compute_target(base: &Path, name: &str, app_id: AppId) -> PathBuf {
        let sub = safe_backup_folder_name(name, app_id);
        let candidate = base.join(&sub);
        if !candidate.exists() {
            return candidate;
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        base.join(format!("{sub}-{stamp}"))
    }

    fn show(&mut self, ui: &Ui, t: &Theme, ctx: &mut Ctx, salt: &str) -> bool {
        let app = self.game.app_id;
        let blocked = storage_block(ctx.state, app);
        let need = self.game.size_on_disk;
        let mut go = false;
        let mut close = false;

        w::modal(ui.ctx(), egui::Id::unique(("backup-game", salt, app))).show(ui.ctx(), |ui| {
            ui.set_width(520.0);
            ui.label(w::text(icons::PACKAGE, 26.0, t.accent));
            ui.label(w::text_bold(t!("Back up {name}", name = self.name), 19.0, t.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(w::text(t!("Creates a verified copy of the game files and manifest so you can restore it later without re-downloading."), 13.0, t.text_dim)).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::FOLDER), t!("Choose backup folder…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            self.free = None;
                            self.selection = local::odin_storage::BackupFolder::select(&p);
                            if let Err(error) = &self.selection {
                                self.target = None;
                                self.folder = None;
                                ctx.toast(super::library::install_storage::message(*error));
                                return;
                            }
                        }
                        // Query exactly the selected directory, never the next accessible parent.
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { self.free = fs4::available_space(&p).ok(); }
                        self.target = Some(Self::compute_target(&p, &self.name, app));
                        self.folder = Some(p);
                    }
                }
                if let Some(f) = &self.folder {
                    ui.add(egui::Label::new(w::text(f.display().to_string(), 12.5, t.text).monospace()).truncate());
                } else {
                    ui.label(w::text(t!("No folder chosen"), 12.5, t.text_faint));
                }
            });
            if let Some(target) = &self.target {
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(t!("Backup will be saved to: {path}", path = target.display()), 12.0, t.text_dim)).wrap());
            }
            ui.add_space(8.0);
            if need > 0 {
                ui.label(w::text(t!("Space required: {size}", size = ui::bytes(need)), 13.0, t.text));
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let free = {
                if let Some(folder) = &self.folder {
                    if w::button(ui, t, Some(icons::DRIVES), t!("Recheck storage"), w::Kind::Ghost, w::Size::Sm).clicked() {
                        self.free = fs4::available_space(folder).ok();
                    }
                    if self.free.is_none() {
                        ui.label(w::text(t!("Free space is unknown"), 13.0, t.away));
                    }
                }
                self.free
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let free = self.folder.as_deref().and_then(available_space);
            if let Some(avail) = free {
                ui.label(w::text(t!("Available space: {size}", size = ui::bytes(avail)), 12.5, t.text_dim));
            }
            let enough_space = free.is_none_or(|avail| avail >= need);
            if !enough_space {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("Not enough free space on this drive.")), 13.0, t.danger));
            }
            if let Some(reason) = blocked {
                ui.label(w::text(format!("{}  {}", icons::WARNING, reason), 13.0, t.away));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let can = self.target.is_some() && enough_space && blocked.is_none()
                    && (!client::STANDALONE_ARM || free.is_some_and(|bytes| bytes > 0));
                if ui.add_enabled_ui(can, |ui| w::button(ui, t, Some(icons::PACKAGE), t!("Back up"), w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    go = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });

        if go && let Some(dest_dir) = self.target.clone() {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let selection = match (&self.source, &self.selection) {
                (Ok(source), Ok(folder)) if source_current(&self.game, &ctx.local.installations)
                    && local::odin_storage::scanned_library(&self.game.library).as_ref() == Ok(source) =>
                    (source.clone(), folder.clone()),
                (Err(e), _) | (_, Err(e)) => {
                    ctx.toast(super::library::install_storage::message(*e));
                    return true;
                }
                _ => {
                    ctx.toast(t!("Storage changed. Select the library again."));
                    return false;
                }
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let now = self.folder.as_deref().and_then(|folder| fs4::available_space(folder).ok());
                if now != self.free || now.is_none() {
                    self.free = now;
                    ctx.toast(if now.is_some() {
                        t!("Free space changed. Check the new value and confirm again.")
                    } else {
                        t!("Free space is unknown")
                    });
                    return true;
                }
            }
            ctx.send(Command::BackupGame {
                game: self.game.clone(), dest_dir,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                selection,
            });
            return false;
        }
        !close
    }
}

pub(super) struct RestoreDialog {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    picker: super::library::install_storage::Picker,
    backup_dir: Option<PathBuf>,
    inspected: Option<Result<BackupInfo, String>>,
    libraries: Vec<PathBuf>,
    dest_library: Option<PathBuf>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    selection: Result<local::odin_storage::LibraryId, local::odin_storage::StorageError>,
}

impl RestoreDialog {
    pub(super) fn new(ctx: &Ctx) -> Self {
        let libraries = ctx.local.libraries.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let dest_library: Option<PathBuf> = None;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let dest_library = libraries
            .iter()
            .max_by_key(|l| available_space(l).unwrap_or(0))
            .cloned();
        Self {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            picker: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            selection: dest_library.as_deref().ok_or(local::odin_storage::StorageError::Unavailable)
                .and_then(local::odin_storage::scanned_library),
            backup_dir: None, inspected: None, libraries, dest_library,
        }
    }

    fn show(&mut self, ui: &Ui, t: &Theme, ctx: &mut Ctx, salt: &str) -> bool {
        let restoring = ctx.state.restoring.is_some();
        let mut go = false;
        let mut close = false;

        w::modal(ui.ctx(), egui::Id::unique(("restore-backup", salt))).show(ui.ctx(), |ui| {
            ui.set_width(540.0);
            ui.label(w::text(icons::RESTORE, 26.0, t.accent));
            ui.label(w::text_bold(t!("Restore game backup"), 19.0, t.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(w::text(t!("Choose an Aurora backup folder or a Steam backup folder containing appmanifest and game files."), 13.0, t.text_dim)).wrap());
            ui.add_space(10.0);

            ui.label(w::text_medium(t!("Backup folder"), 12.5, t.text_dim));
            ui.horizontal(|ui| {
                if w::button(ui, t, Some(icons::FOLDER), t!("Choose backup folder…"), w::Kind::Secondary, w::Size::Sm).clicked() {
                    if let Some(p) = rfd::FileDialog::new().pick_folder() {
                        self.inspected = Some(local::manage::inspect_backup(&p));
                        self.backup_dir = Some(p);
                    }
                }
                if let Some(p) = &self.backup_dir {
                    ui.add(egui::Label::new(w::text(p.display().to_string(), 12.5, t.text).monospace()).truncate());
                } else {
                    ui.label(w::text(t!("No folder chosen"), 12.5, t.text_faint));
                }
            });

            if let Some(res) = &self.inspected {
                ui.add_space(8.0);
                match res {
                    Ok(info) => {
                        w::panel(t).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(w::text_semibold(&info.name, 14.5, t.text));
                                if info.is_aurora {
                                    w::pill(ui, t!("Aurora backup"), t.play, t.play.gamma_multiply(0.15));
                                } else {
                                    w::pill(ui, t!("Steam backup"), t.accent, t.accent.gamma_multiply(0.15));
                                }
                            });
                            let detail = if info.total_bytes > 0 {
                                format!("AppID {}  ·  {}  ·  {}", info.app_id, info.install_dir, ui::bytes(info.total_bytes))
                            } else {
                                format!("AppID {}  ·  {}", info.app_id, info.install_dir)
                            };
                            ui.label(w::text(detail, 12.5, t.text_dim));
                        });
                    }
                    Err(e) => {
                        ui.add(egui::Label::new(w::text(format!("{}  {}", icons::WARNING, i18n::tr_dyn(e)), 13.0, t.danger)).wrap());
                    }
                }
            }

            ui.add_space(10.0);
            ui.label(w::text_medium(t!("Restore to library folder"), 12.5, t.text_dim));
            if self.libraries.is_empty() {
                ui.label(w::text(t!("No library folders configured yet. Add one below."), 13.0, t.text_faint));
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                let mut picked_lib = self.dest_library.clone().unwrap_or_default();
                for lib in &self.libraries {
                    let free = available_space(lib);
                    let label = format!(
                        "{}   ·   {}",
                        lib.display(),
                        t!("{size} free", size = free.map(ui::bytes).unwrap_or_else(|| "?".into()))
                    );
                    if w::radio_value(ui, t, &mut picked_lib, lib.clone(), w::text(label, 13.5, t.text)).changed() {
                        self.dest_library = Some(picked_lib.clone());
                    }
                }
            }
            if w::button(ui, t, Some(icons::FOLDER), t!("Choose another folder…"), w::Kind::Ghost, w::Size::Sm).clicked() {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    match local::odin_storage::register_restore_library(&p) {
                        Ok(id) => {
                            self.selection = Ok(id);
                            ctx.act(Action::ReloadLocal);
                            apply_destination_choice(&mut self.libraries, &mut self.dest_library, p, true);
                        }
                        Err(e) => {
                            ctx.toast(super::library::install_storage::message(e));
                        }
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    match local::add_library(&p) {
                        Ok(()) => {
                            ctx.act(Action::ReloadLocal);
                            apply_destination_choice(&mut self.libraries, &mut self.dest_library, p, true);
                        }
                        Err(e) => {
                            ctx.toast(format!("{}: {e}", p.display()));
                        }
                    }
                }
            }

            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let free = volumes::draw(ui, t, ctx, &mut self.picker, &self.libraries, &mut self.dest_library, &mut self.selection);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let free = self.dest_library.as_deref().and_then(available_space);
            let info_ok = self.inspected.as_ref().and_then(|r| r.as_ref().ok());
            let already_installed = info_ok.is_some_and(|info| {
                self.dest_library.as_ref().is_some_and(|lib| {
                    // The library grid deduplicates by AppId, storage operations must not.
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let rows = ctx.local.installations.iter().chain(&ctx.local.games);
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let rows = ctx.local.games.iter();
                    library_contains_game(rows, info.app_id, lib)
                })
            });
            let blocked = info_ok.filter(|_| client::STANDALONE_ARM)
                .and_then(|info| storage_block(ctx.state, info.app_id));
            if let Some(reason) = blocked {
                ui.label(w::text(format!("{}  {}", icons::WARNING, reason), 13.0, t.away));
            }
            let need = info_ok.map_or(0, |i| i.total_bytes);
            let enough_space = free.is_none_or(|avail| avail >= need);
            if !enough_space {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("Not enough free space on this drive.")), 13.0, t.danger));
            }
            if already_installed {
                ui.label(w::text(format!("{}  {}", icons::WARNING, t!("This game is already installed in this library folder.")), 13.0, t.away));
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let can = (!client::STANDALONE_ARM || free.is_some())
                    && info_ok.is_some() && self.dest_library.is_some() && enough_space && !already_installed && !restoring && blocked.is_none();
                if ui.add_enabled_ui(can, |ui| w::button(ui, t, Some(icons::RESTORE), t!("Restore"), w::Kind::Primary, w::Size::Md)).inner.clicked() {
                    go = true;
                }
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md).clicked() {
                    close = true;
                }
            });
        });

        if go && let (Some(backup_dir), Some(dest_library)) = (self.backup_dir.clone(), self.dest_library.clone()) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let selection = match (&self.selection, self.inspected.as_ref().and_then(|r| r.as_ref().ok())) {
                (Ok(id), Some(info)) => (id.clone(), info.clone()),
                (Err(e), _) => {
                    ctx.toast(super::library::install_storage::message(*e));
                    return true;
                }
                _ => return true,
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !volumes::confirm(
                ui,
                ctx,
                &mut self.picker,
                &dest_library,
                &self.selection,
                Some(selection.1.total_bytes),
            ) {
                return true;
            }
            ctx.send(Command::RestoreGame {
                backup_dir, dest_library,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                selection,
            });
            return false;
        }
        !close
    }
}

pub(super) fn move_progress_panel(ui: &mut Ui, t: &Theme, ctx: &Ctx, app_id: AppId, p: &client::state::TransferProgress) {
    let pct = (p.fraction() * 100.0).round() as u32;
    transfer_progress_panel(ui, t, &t!("Moving install folder… {pct}%", pct = pct), p.done_bytes, p.total_bytes, p.fraction(), || {
        ctx.send(Command::CancelMove { app_id });
    });
}

pub(super) fn backup_progress_panel(ui: &mut Ui, t: &Theme, ctx: &Ctx, app_id: AppId, p: &client::state::TransferProgress) {
    let pct = (p.fraction() * 100.0).round() as u32;
    transfer_progress_panel(ui, t, &t!("Backing up game files… {pct}%", pct = pct), p.done_bytes, p.total_bytes, p.fraction(), || {
        ctx.send(Command::CancelBackup { app_id });
    });
}

fn transfer_progress_panel(ui: &mut Ui, t: &Theme, label: &str, done: u64, total: u64, frac: f32, on_cancel: impl FnOnce()) {
    w::panel(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(w::text_semibold(label, 14.0, t.accent));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::X), t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    on_cancel();
                }
                ui.label(w::text(format!("{} / {}", ui::bytes(done), ui::bytes(total)), 12.5, t.text_dim));
            });
        });
        w::progress(ui, t, frac, ui.available_width());
    });
}

pub(super) fn restore_progress_card(ui: &mut Ui, t: &Theme, ctx: &Ctx, p: &client::state::RestoreProgress) {
    let pct = (p.fraction() * 100.0).round() as u32;
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(w::text_semibold(t!("Restoring {name}… {pct}%", name = p.name, pct = pct), 14.5, t.accent));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::button(ui, t, Some(icons::X), t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    ctx.send(Command::CancelRestore);
                }
                ui.label(w::text(format!("{} / {}", ui::bytes(p.done_bytes), ui::bytes(p.total_bytes)), 12.5, t.text_dim));
            });
        });
        ui.add_space(4.0);
        w::progress(ui, t, p.fraction(), ui.available_width());
    });
}

// Rejected commands used to close the dialog and discard a chosen backup.
fn storage_block(state: &client::State, app: AppId) -> Option<&'static str> {
    if state.playing == Some(app) || (client::STANDALONE_ARM && state.launching == Some(app)) {
        return Some(t!("Close the game first."));
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if state.download_held(app) {
            return Some(t!("Review the pending task in Downloads first."));
        }
        if state.held.worker().is_some_and(|(id, _)| id == app) {
            return Some(t!("Wait for the download to finish first."));
        }
        if state.cloud_syncing.contains(&app) {
            return Some(t!("Syncing Steam Cloud…"));
        }
        if state.restoring.as_ref().is_some_and(|r| r.app_id == app) {
            return Some(t!("Busy"));
        }
    }
    if state.download_queue.contains(&app) || state.downloads.get(&app)
        .is_some_and(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
    {
        return Some(t!("Wait for the download to finish first."));
    }
    (state.moving.contains_key(&app) || state.backing_up.contains_key(&app)).then(|| t!("Busy"))
}

fn apply_destination_choice(
    libraries: &mut Vec<PathBuf>,
    dest: &mut Option<PathBuf>,
    candidate: PathBuf,
    accepted: bool,
) {
    if !accepted {
        return;
    }
    if !libraries.iter().any(|l| same_move_library(l, &candidate)) {
        libraries.push(candidate.clone());
    }
    *dest = Some(candidate);
}

fn library_contains_game<'a>(mut rows: impl Iterator<Item = &'a InstalledGame>, app: AppId, root: &Path) -> bool {
    rows.any(|g| g.app_id == app && same_move_library(&g.library, root))
}

fn same_move_library(a: &Path, b: &Path) -> bool {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) { a == b } else { same_lib(a, b) }
}

fn overlapping_move_library(a: &Path, b: &Path) -> bool {
    if same_move_library(a, b) {
        return true;
    }
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        a.starts_with(b) || b.starts_with(a)
    } else {
        let parts = |p: &Path| -> Vec<String> {
            p.to_string_lossy()
                .to_lowercase()
                .replace('\\', "/")
                .split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .map(String::from)
                .collect()
        };
        let (pa, pb) = (parts(a), parts(b));
        !pa.is_empty() && !pb.is_empty() && (pa.starts_with(&pb) || pb.starts_with(&pa))
    }
}

fn same_lib(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().to_lowercase().replace('/', "\\");
    norm(a).trim_end_matches('\\') == norm(b).trim_end_matches('\\')
}

fn safe_backup_folder_name(name: &str, app_id: AppId) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (c as u32) < 0x20 { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        format!("app_{app_id}")
    } else {
        format!("{trimmed} ({app_id})")
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[test]
fn move_does_not_substitute_remaining_copy() {
    let copy = |root: &str| InstalledGame {
        app_id: 42, name: String::new(), library: root.into(),
        install_dir: Path::new(root).join("steamapps/common/Game"),
        size_on_disk: 10, last_updated: None, last_update_bytes: None,
        last_played: None, playtime_minutes: None, state: model::InstallState::Installed,
    };
    let sd = copy("/sd");
    assert!(source_current(&sd, &[copy("/internal"), copy("/sd")]));
    assert!(!source_current(&sd, &[copy("/internal")]));
}

#[cfg(test)]
#[test]
fn rename_is_not_blocked_by_a_full_copy_estimate() {
    assert!(move_space_ok(Some(1024), 4096, true));
    assert!(!move_space_ok(Some(1024), 4096, false));
    assert!(move_space_ok(Some(4096), 4096, false));
    for same_mount in [true, false] {
        assert!(!move_space_ok(None, 0, same_mount));
        assert!(!move_space_ok(Some(0), 0, same_mount));
    }
}

#[cfg(test)]
#[test]
fn move_rejects_same_and_overlapping_libraries() {
    assert!(overlapping_move_library(Path::new("/mnt/sd/Steam"), Path::new("/mnt/sd/Steam")));
    assert!(overlapping_move_library(Path::new("/mnt/sd/Steam"), Path::new("/mnt/sd/Steam/")));
    assert!(overlapping_move_library(Path::new("/mnt/sd/Steam"), Path::new("/mnt/sd/Steam/sub")));
    assert!(overlapping_move_library(Path::new("/mnt/sd/Steam/sub"), Path::new("/mnt/sd/Steam")));
    assert!(!overlapping_move_library(Path::new("/mnt/sd/Steam"), Path::new("/mnt/sd/Steam2")));
    assert!(!overlapping_move_library(Path::new("/mnt/internal/Steam"), Path::new("/mnt/sd/Steam")));
}

#[cfg(test)]
#[test]
fn move_preflight_headroom_and_shader_cache_formatting() {
    let gib = 1024 * 1024 * 1024u64;
    assert_eq!(move_preflight_required_bytes(4 * gib, true), Some(0));
    assert_eq!(move_preflight_required_bytes(0, false), Some(0));
    let req = move_preflight_required_bytes(gib, false).expect("finite headroom");
    assert!(req > gib);
    assert_eq!(move_preflight_required_bytes(u64::MAX, false), None);

    assert_eq!(format_shader_cache_row(0), None);
    let row = format_shader_cache_row(256 * 1024 * 1024).expect("non-zero shader cache");
    assert!(row.contains(t!("Shader cache")));
}

#[cfg(test)]
#[test]
fn failed_destination_registration_preserves_existing_target_selection() {
    let original = PathBuf::from("/mnt/sd/SteamLibrary");
    let failed = PathBuf::from("/mnt/readonly/BadLibrary");
    let mut libraries = vec![original.clone()];
    let mut dest = Some(original.clone());

    apply_destination_choice(&mut libraries, &mut dest, failed.clone(), false);
    assert_eq!(libraries, vec![original.clone()]);
    assert_eq!(dest, Some(original.clone()));

    let added = PathBuf::from("/mnt/usb/SteamLibrary");
    apply_destination_choice(&mut libraries, &mut dest, added.clone(), true);
    assert_eq!(libraries, vec![original, added.clone()]);
    assert_eq!(dest, Some(added));
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
#[test]
fn restore_waits_for_the_matching_game_only() {
    let mut state = client::State::default();
    state.cloud_syncing.insert(42);
    assert!(storage_block(&state, 42).is_some());
    assert!(storage_block(&state, 7).is_none());
    state.cloud_syncing.clear();
    state.download_queue = vec![42];
    assert!(storage_block(&state, 42).is_some());
    state.download_queue.clear();
    assert!(storage_block(&state, 42).is_none());
}
