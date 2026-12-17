//! Controller-first per-game Manage & Properties page for Big Picture / Steam Deck Game Mode:
//! Favorite, Hide, Verify files, Steam Cloud status & sync/conflicts, In-game overlay,
//! Updates policy, Betas/Versions, DLC toggles, Move install folder, and confirmed Uninstall.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod progress;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod family_copy;

use super::focus::{Focus, Place};
use super::nav_sound::{self, Cue};
use super::paint::{self, Kind};
use super::screens::{button, compact_row, heading, with_library};
use super::steam_skin::SpPalette;
use super::steam_skin_modals::{self, SteamModalPalette};
use super::{BigPicture, Frame, Page};
use client::Command;
use egui::{Align2, Color32, Id, Rect, Stroke, StrokeKind, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use ui::{icons, widgets as w};

/// Tabs in the Steam Game Mode Game -> Properties sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum GamePropertyTab {
    #[default]
    General,
    Compatibility,
    Updates,
    InstalledFiles,
    Betas,
}

impl GamePropertyTab {
    const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Compatibility => 1,
            Self::Updates => 2,
            Self::InstalledFiles => 3,
            Self::Betas => 4,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::General => t!("General"),
            Self::Compatibility => t!("Compatibility"),
            Self::Updates => t!("Updates"),
            Self::InstalledFiles => t!("Installed files"),
            Self::Betas => t!("Betas"),
        }
    }
}

/// Preview of a pending beta/version branch switch before touching any game files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BetaSwitchPreview {
    pub app_id: AppId,
    pub from_branch: String,
    pub from_build: u64,
    pub to_branch: String,
    pub to_build: u64,
    pub to_description: String,
    pub target_path: PathBuf,
    pub current_bytes: u64,
    pub estimated_target_bytes: u64,
}

fn build_beta_switch_preview(
    app_id: AppId,
    owned: &model::OwnedApp,
    installed_branch: &str,
    installed_build: u64,
    target_branch: &str,
    installed: &model::InstalledGame,
    installed_depots: &[local::manage::InstalledDepot],
) -> Option<BetaSwitchPreview> {
    if target_branch == installed_branch {
        return None;
    }
    let branch = owned.branches.iter().find(|b| b.name == target_branch && !b.password)?;
    let depot_sum: u64 = installed_depots.iter().fold(0u64, |acc, d| acc.saturating_add(d.size));
    let current_bytes = if depot_sum > 0 { depot_sum } else { installed.size_on_disk };
    let estimated_target_bytes: u64 = owned
        .depots
        .iter()
        .filter(|d| !d.shared_install && !d.low_violence && d.is_global_realm())
        .filter(|d| d.dlc_app.is_none() || installed_depots.iter().any(|x| x.dlc_app == d.dlc_app))
        .filter_map(|d| d.manifest(target_branch).filter(|m| m.0 != 0).map(|m| m.1))
        .fold(0u64, |acc, size| acc.saturating_add(size));
    Some(BetaSwitchPreview {
        app_id,
        from_branch: installed_branch.to_owned(),
        from_build: installed_build,
        to_branch: branch.name.clone(),
        to_build: branch.build_id,
        to_description: branch.description.clone(),
        target_path: installed.install_dir.clone(),
        current_bytes,
        estimated_target_bytes,
    })
}

/// One DLC item scheduled to be installed or removed by a pending DLC plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DlcPlanItem {
    pub dlc_id: AppId,
    pub name: String,
    pub bytes: u64,
}

/// Preview of pending DLC additions and removals before touching any game files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DlcChangePlan {
    pub app_id: AppId,
    pub target_path: PathBuf,
    pub to_install: Vec<DlcPlanItem>,
    pub to_remove: Vec<DlcPlanItem>,
    pub add_bytes: u64,
    pub remove_bytes: u64,
}

impl DlcChangePlan {
    pub fn has_changes(&self) -> bool {
        !self.to_install.is_empty() || !self.to_remove.is_empty()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_dlc_change_plan(
    app_id: AppId,
    owned: Option<&model::OwnedApp>,
    dlcs: &[(AppId, String)],
    installed_depots: &[local::manage::InstalledDepot],
    enabled_dlc: &BTreeSet<AppId>,
    disabled_dlc: &BTreeSet<AppId>,
    branch: &str,
    installed: &model::InstalledGame,
) -> DlcChangePlan {
    let mut to_install = Vec::new();
    let mut to_remove = Vec::new();
    for (dlc_id, name) in dlcs {
        let has_content = owned.is_some_and(|o| o.depots.iter().any(|x| x.dlc_app == Some(*dlc_id)));
        let is_installed = installed_depots.iter().any(|x| x.dlc_app == Some(*dlc_id));
        let want_on = if has_content {
            (is_installed && !disabled_dlc.contains(dlc_id)) || enabled_dlc.contains(dlc_id)
        } else {
            !disabled_dlc.contains(dlc_id)
        };
        let manifest_bytes: u64 = owned
            .map(|o| {
                o.depots
                    .iter()
                    .filter(|x| x.dlc_app == Some(*dlc_id))
                    .filter_map(|x| x.manifest(branch).filter(|m| m.0 != 0).map(|m| m.1))
                    .fold(0u64, |acc, s| acc.saturating_add(s))
            })
            .unwrap_or(0);
        let installed_bytes: u64 = installed_depots
            .iter()
            .filter(|x| x.dlc_app == Some(*dlc_id))
            .fold(0u64, |acc, x| acc.saturating_add(x.size));
        if want_on && !is_installed && has_content {
            to_install.push(DlcPlanItem {
                dlc_id: *dlc_id,
                name: name.clone(),
                bytes: manifest_bytes,
            });
        } else if !want_on && is_installed {
            to_remove.push(DlcPlanItem {
                dlc_id: *dlc_id,
                name: name.clone(),
                bytes: if installed_bytes > 0 { installed_bytes } else { manifest_bytes },
            });
        }
    }
    let add_bytes = to_install.iter().fold(0u64, |acc, item| acc.saturating_add(item.bytes));
    let remove_bytes = to_remove.iter().fold(0u64, |acc, item| acc.saturating_add(item.bytes));
    DlcChangePlan {
        app_id,
        target_path: installed.install_dir.clone(),
        to_install,
        to_remove,
        add_bytes,
        remove_bytes,
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod move_ui;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) mod install;
mod runtime_ui;

pub(super) struct LaunchEdit {
    pub(super) app: AppId,
    owner: model::SteamId,
    pub(super) text: String,
}

impl LaunchEdit {
    pub(super) fn submitted(self, owner: model::SteamId, app: AppId) -> Option<String> {
        (self.owner == owner && self.app == app).then_some(self.text)
    }
}

#[cfg(test)]
mod launch_tests {
    use super::LaunchEdit;

    #[test]
    fn launch_draft_is_bound_to_owner_and_title() {
        let draft = || LaunchEdit { app: 100, owner: 7, text: "-novid".into() };
        assert_eq!(draft().submitted(7, 100).as_deref(), Some("-novid"));
        assert_eq!(draft().submitted(7, 200), None);
        assert_eq!(draft().submitted(8, 100), None);
    }
}

// The controller has no private-code flow. A hidden duplicate still makes
// a branch name ambiguous. Preserve the original display order.
fn version_rows<'a>(branches: &'a [model::Branch], installed: &str, chosen: &str) -> Vec<&'a model::Branch> {
    let mut counts = std::collections::HashMap::new();
    if client::STANDALONE_ARM {
        for b in branches {
            *counts.entry(b.name.as_str()).or_insert(0usize) += 1;
        }
    }
    let mut rows: Vec<_> = branches.iter().filter(|b| {
        !b.password && (!client::STANDALONE_ARM || (b.build_id != 0 && !b.name.is_empty()
            && b.name.trim() == b.name && counts.get(b.name.as_str()) == Some(&1)))
    }).collect();
    // A saved beta can disappear. Leave the sole remaining release reachable.
    if rows.len() == 1 && (!client::STANDALONE_ARM || (installed == chosen && chosen == rows[0].name)) {
        rows.clear();
    }
    rows
}

fn switch_id(id: AppId, installed: &(u64, String), chosen: &str, rows: &[&model::Branch]) -> Option<Id> {
    if !client::STANDALONE_ARM {
        return Some(Id::unique(("bp-manage-beta-apply", id)));
    }
    let release = rows.iter().find(|b| b.name == chosen)?;
    Some(Id::unique(("bp-manage-beta-apply", id, installed, chosen, release.build_id)))
}

#[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
mod version_tests {
    use super::*;

    fn row(name: &str, build_id: u64) -> model::Branch {
        model::Branch { name: name.into(), build_id, ..Default::default() }
    }

    #[test]
    fn switch_only_targets_a_visible_unique_build() {
        let private = model::Branch { password: true, ..row("beta", 7) };
        let branches = [row("public", 1), row("beta", 6), private, row("old", 0),
            row(" bad", 4), row("", 5), row("test", 8)];
        let rows = version_rows(&branches, "public", "gone");
        assert_eq!(rows.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["public", "test"]);
        let installed = (1, "public".to_owned());
        for invalid in ["gone", "beta", "old", " bad", ""] {
            assert!(switch_id(42, &installed, invalid, &rows).is_none());
        }
        let target = switch_id(42, &installed, "test", &rows).unwrap();
        assert_ne!(Some(target), switch_id(42, &installed, "test", &[&row("test", 9)]));
        assert_ne!(Some(target), switch_id(42, &(2, "public".into()), "test", &rows));
    }

    #[test]
    fn a_retired_beta_can_be_reset_to_the_only_remaining_release() {
        let branches = [row("public", 1)];
        assert!(version_rows(&branches, "public", "public").is_empty());
        let rows = version_rows(&branches, "public", "retired");
        assert_eq!(rows.len(), 1);
        assert!(switch_id(42, &(1, "public".into()), "retired", &rows).is_none());
        let rows = version_rows(&branches, "retired", "public");
        assert!(switch_id(42, &(2, "retired".into()), "public", &rows).is_some());
    }
}

/// Cached filesystem probes for the currently open Manage page (avoids per-frame I/O).
#[derive(Default)]
pub struct ManageState {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    review: Option<move_ui::Review>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    next_focus: Option<Id>,
    pub(super) launch: Option<LaunchEdit>,
    pub app_id: Option<AppId>,
    cache_key: Option<(AppId, Option<(PathBuf, PathBuf)>, u64, Option<u64>, Vec<PathBuf>, bool)>,
    probed_at: Option<Instant>,
    pub installed_build: (u64, String),
    pub installed_language: Option<String>,
    pub installed_depots: Vec<local::manage::InstalledDepot>,
    pub move_targets: Vec<(PathBuf, Option<u64>)>,
    pub confirm_uninstall: bool,
    uninstall_focus: Option<Id>,
    restore_focus: Option<Id>,
    beta_return_focus: Option<Id>,
    pub beta_preview: Option<BetaSwitchPreview>,
    pub dlc_plan: Option<DlcChangePlan>,
    pub cleanup_plan: Option<local::manage::CleanupPlan>,
    pub cloud_checked: bool,
    family_details: Option<(model::SteamId, AppId)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    family_copy: family_copy::Panel,
    runtime: runtime_ui::Panel,
    property_tab: GamePropertyTab,
}

impl ManageState {
    pub fn refresh_if_needed(
        &mut self,
        app_id: AppId,
        installed: Option<&model::InstalledGame>,
        libraries: &[PathBuf],
        busy: bool,
    ) {
        let app_changed = self.app_id != Some(app_id);
        if !app_changed && self.probed_at.is_some_and(|t| t.elapsed() < Duration::from_secs(10))
            && self.cache_key.as_ref().is_some_and(|(app, paths, size, stamp, roots, was_busy)| {
                *app == app_id && *was_busy == busy && roots.as_slice() == libraries
                    && *size == installed.map_or(0, |g| g.size_on_disk)
                    && *stamp == installed.and_then(|g| g.last_updated)
                    && paths.as_ref().map(|(root, dir)| (root, dir)) == installed.map(|g| (&g.library, &g.install_dir))
            })
        {
            return;
        }
        let key = (
            app_id,
            installed.map(|g| (g.library.clone(), g.install_dir.clone())),
            installed.map_or(0, |g| g.size_on_disk),
            installed.and_then(|g| g.last_updated),
            libraries.to_vec(),
            busy,
        );
        if app_changed {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { self.review = None; self.next_focus = None; }
            self.app_id = Some(app_id);
            self.confirm_uninstall = false;
            self.uninstall_focus = None;
            self.restore_focus = None;
            self.beta_return_focus = None;
            self.beta_preview = None;
            self.dlc_plan = None;
            self.cleanup_plan = None;
            self.cloud_checked = false;
            self.family_details = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.family_copy.clear_view();
            self.runtime.clear();
            self.property_tab = GamePropertyTab::General;
        } else {
            self.runtime.invalidate();
        }
        self.cache_key = Some(key);
        self.probed_at = Some(Instant::now());
        if let Some(g) = installed {
            self.installed_build = local::manage::installed_build(g);
            self.installed_language = client::ipc::manifest_info(g.app_id, &g.install_dir).0;
            self.installed_depots = local::manage::installed_depots(g);
            self.move_targets = libraries
                .iter()
                .filter(|lib| **lib != g.library)
                .map(|lib| {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let free = None;
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let free = local::manage::available_space(lib);
                    (lib.clone(), free)
                })
                .collect();
        } else {
            self.installed_build = (0, "public".into());
            self.installed_language = None;
            self.installed_depots.clear();
            self.move_targets.clear();
            self.beta_preview = None;
            self.dlc_plan = None;
            self.cleanup_plan = None;
        }
    }

    /// Cancel any armed inline confirmation (uninstall, cleanup, DLC plan, or
    /// beta switch preview) and restore safe focus to its triggering control.
    /// Returns `true` when an inline confirmation was dismissed so callers
    /// (e.g. `BigPicture::back()`) stay on the Manage page instead of exiting
    /// with destructive flags left armed.
    pub(crate) fn cancel_inline_confirm(&mut self, focus: &mut Focus) -> bool {
        if self.confirm_uninstall {
            self.confirm_uninstall = false;
            self.property_tab = GamePropertyTab::InstalledFiles;
            if let Some(id) = self.app_id {
                let target = Id::unique(("bp-manage-uninst", id));
                self.uninstall_focus = Some(target);
                focus.current = Some(target);
                focus.by_pointer = false;
                focus.moved = true;
            }
            return true;
        }
        if let Some(plan) = self.cleanup_plan.take() {
            let _ = local::manage::execute_cleanup(&plan, false);
            let target = match plan.scope {
                local::manage::CleanupScope::ShaderCache => Id::unique(("bp-manage-clean-shader", plan.app_id)),
                local::manage::CleanupScope::CompatPrefix => Id::unique(("bp-manage-clean-compat", plan.app_id)),
            };
            self.restore_focus = Some(target);
            focus.current = Some(target);
            focus.by_pointer = false;
            focus.moved = true;
            return true;
        }
        if let Some(plan) = self.dlc_plan.take() {
            let target = Id::unique(("bp-manage-dlc-apply", plan.app_id));
            self.restore_focus = Some(target);
            focus.current = Some(target);
            focus.by_pointer = false;
            focus.moved = true;
            return true;
        }
        if let Some(preview) = self.beta_preview.take() {
            let target = self
                .beta_return_focus
                .take()
                .unwrap_or_else(|| Id::unique(("bp-manage-beta", preview.app_id, &preview.to_branch)));
            self.restore_focus = Some(target);
            focus.current = Some(target);
            focus.by_pointer = false;
            focus.moved = true;
            return true;
        }
        false
    }
}

fn notify_locked(bp: &BigPicture, f: &mut Frame, message: &str) {
    nav_sound::play_with_policy(Cue::Back, bp.nav_sound_policy(f.app));
    f.actions.push(extensions::Action::Toast(message.to_owned()));
}

fn busy_message() -> &'static str {
    t!("Another operation is in progress. Please wait.")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod retry;

fn dlc_rows<'a>(apps: impl Iterator<Item = &'a model::OwnedApp>, id: AppId) -> Vec<(AppId, String)> {
    let mut rows: Vec<_> = apps
        .filter(|d| d.is_dlc() && d.parent == Some(id))
        .map(|d| (d.app_id, d.name.clone()))
        .collect();
    rows.sort_by(|a, b| model::cmp_ignore_case(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

fn auto_update_label(mode: u8) -> &'static str {
    match mode {
        1 => t!("Only update when I launch it"),
        2 => t!("High priority: update before other games"),
        _ => t!("Always keep this game updated"),
    }
}

fn steam_manage_tab_colors(focused: bool, active: bool) -> (Color32, Color32) {
    if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else if active {
        (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS)
    } else {
        (Color32::TRANSPARENT, SpPalette::GREYNEUTRAL_11)
    }
}

fn suppress_manage_tab_ring(focus: &mut Focus, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        focus.hide_ring();
    }
}

fn background_dl_label(mode: u8) -> &'static str {
    match mode {
        1 => t!("Always allow"),
        2 => t!("Never allow"),
        _ => t!("Use the global setting"),
    }
}

pub fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    let s = f.s;
    let steam_skin = f.is_steam_skin();
    let (c_text, c_dim, c_faint, c_play, c_away) = if steam_skin {
        (
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_12,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::PLAY_GREEN,
            SpPalette::AMBER,
        )
    } else {
        (f.t.text, f.t.text_dim, f.t.text_faint, f.t.play, f.t.away)
    };
    let modal_palette = SteamModalPalette::steam_deck();
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).min(1040.0 * s);
    let mut y = top + 20.0 * s;

    bp.bg_want = Some(id);
    if crate::builtin::is_soundtrack_app(&f.app.state, &f.app.local, id) {
        // Soundtracks are read-only audio content. Never expose Verify, Move,
        // Backup, Shortcut or Uninstall on them, even if an old route opens this page.
        let copy = crate::builtin::music_copy(&f.app.state, &f.app.local, id);
        let name = f
            .app
            .state
            .app_name(id)
            .map(String::from)
            .or_else(|| copy.as_ref().map(|g| g.name.clone()))
            .unwrap_or_else(|| format!("App {id}"));
        heading(ui, f, &mut y, &t!("Manage {game}", game = name));
        if let Some(g) = &copy {
            y = paint::wrapped(
                ui.painter(), pos2(left, y),
                &format!("{}  ·  {}", ui::bytes(g.size_on_disk), g.install_dir.display()),
                w::font(18.0 * s), c_dim, width, usize::MAX,
            ).bottom() + 18.0 * s;
            let browse_id = Id::unique(("bp-manage-browse", id));
            bp.preferred = Some(browse_id);
            let (rect, hit) = button(bp, ui, f, browse_id, pos2(left, y), 0.0, Some(icons::FOLDER), t!("Browse files"), Kind::Secondary, None);
            if hit.activated {
                local::open_folder(&g.install_dir);
            }
            y = rect.bottom() + 18.0 * s;
        }
        y = paint::wrapped(
            ui.painter(), pos2(left, y),
            t!("Soundtracks are downloaded in Steam. Aurora only browses their files."),
            w::font(18.0 * s), c_dim, width, usize::MAX,
        ).bottom() + 18.0 * s;
        return y - top + 40.0 * s;
    }
    let installed = bp.installation(f.app, id).cloned();
    // Cloud reports are keyed only by AppId. Do not apply the default copy's
    // report or expose additional destructive actions on a secondary copy.
    let secondary = installed.as_ref().is_some_and(|g| !f.app.local.games.iter()
        .any(|row| row.app_id == id && row.library == g.library && row.install_dir == g.install_dir));
    let owned = f.app.state.apps.as_ref().and_then(|a| a.get(&id)).cloned();
    let name = f
        .app
        .state
        .app_name(id)
        .map(String::from)
        .or_else(|| installed.as_ref().map(|g| g.name.clone()))
        .unwrap_or_else(|| format!("App {id}"));

    let (snap, op_busy, launch_pending) = with_library(f.app, f.actions, |lib, cx| {
        let snapshot = lib.game_manage_snapshot(id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let snapshot = {
            let mut value = snapshot;
            if !installed.as_ref().is_some_and(|g| lib.checked_copy(g)) {
                value.verify_report = None;
            }
            value
        };
        (snapshot, lib.is_app_busy(cx, id), lib.launch_dialog_pending())
    })
    .unwrap_or_default();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let op_busy = op_busy || f.app.state.download_held(id)
        || f.app.state.restoring.as_ref().is_some_and(|job| job.app_id == id);
    let running = f.app.state.playing == Some(id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let defer_copy = bp.slot.active(id) && (op_busy || launch_pending || f.app.state.launching == Some(id));
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let defer_copy = false;
    let offline_apply = client::STANDALONE_ARM && !f.app.state.online();
    bp.manage.refresh_if_needed(id, installed.as_ref(), &f.app.local.libraries, op_busy);

    heading(ui, f, &mut y, &t!("Manage {game}", game = name));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if progress::show(bp, ui, f, id, &mut y, width) {
        return y - top;
    }
    if let Some(g) = &installed {
        let subtitle = format!(
            "{}  ·  {}",
            ui::bytes(g.size_on_disk),
            g.install_dir.display()
        );
        y = paint::wrapped(ui.painter(), pos2(left, y), &subtitle, w::font(18.0 * s), c_dim, width, usize::MAX).bottom() + 18.0 * s;
    }

    let row_h = (58.0 * s).max(44.0);
    let row_step = row_h + (8.0 * s).max(6.0);

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if retry::show(bp, ui, f, id, snap.verify_report.is_some_and(|(_, _, healthy)| !healthy), op_busy, &mut y, width) {
        return y - top;
    }

    const STEAM_MANAGE_TABS: [GamePropertyTab; 5] = [
        GamePropertyTab::General,
        GamePropertyTab::Compatibility,
        GamePropertyTab::Updates,
        GamePropertyTab::InstalledFiles,
        GamePropertyTab::Betas,
    ];
    let has_inline_confirm = bp.manage.confirm_uninstall
        || bp.manage.cleanup_plan.is_some()
        || bp.manage.beta_preview.is_some()
        || bp.manage.dlc_plan.is_some();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let has_move_review = bp.manage.review.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let has_move_review = false;

    if steam_skin {
        if !has_inline_confirm && !has_move_review && bp.manage.launch.is_none() {
            let cur_idx = STEAM_MANAGE_TABS
                .iter()
                .position(|&tab| tab == bp.manage.property_tab)
                .unwrap_or(0);
            if f.lt {
                let next_idx = (cur_idx + STEAM_MANAGE_TABS.len() - 1) % STEAM_MANAGE_TABS.len();
                bp.manage.property_tab = STEAM_MANAGE_TABS[next_idx];
                bp.focus.current = None;
                ui.ctx().request_repaint();
            } else if f.rt {
                let next_idx = (cur_idx + 1) % STEAM_MANAGE_TABS.len();
                bp.manage.property_tab = STEAM_MANAGE_TABS[next_idx];
                bp.focus.current = None;
                ui.ctx().request_repaint();
            }
        }
        let bar_h = (46.0 * s).max(44.0);
        let bar_rect = Rect::from_min_size(pos2(left, y), vec2(width, bar_h));
        let bar_r = paint::radius(4.0 * s);
        ui.painter()
            .rect_filled(bar_rect, bar_r, SpPalette::GREYNEUTRAL_4);
        ui.painter().rect_stroke(
            bar_rect,
            bar_r,
            Stroke::new(1.0, SpPalette::GREYNEUTRAL_8),
            StrokeKind::Inside,
        );
        let tab_gap = 6.0 * s;
        let pad_x = 6.0 * s;
        let pad_y = 4.0 * s;
        let count = STEAM_MANAGE_TABS.len() as f32;
        let tab_w = ((bar_rect.width() - 2.0 * pad_x - tab_gap * (count - 1.0)) / count).max(44.0);
        for (idx, tab) in STEAM_MANAGE_TABS.into_iter().enumerate() {
            let tx = bar_rect.left() + pad_x + idx as f32 * (tab_w + tab_gap);
            let trect = Rect::from_min_size(
                pos2(tx, bar_rect.top() + pad_y),
                vec2(tab_w, (bar_rect.height() - 2.0 * pad_y).max(36.0)),
            );
            let tab_id = Id::unique(("bp-manage-prop-tab", id, tab.index()));
            let hit = bp.focus.item(ui, tab_id, trect, ui.clip_rect(), Place::Page);
            suppress_manage_tab_ring(&mut bp.focus, steam_skin, hit.focused);
            let active = bp.manage.property_tab == tab;
            let tr = paint::radius(4.0 * s);
            let (fill, ink) = steam_manage_tab_colors(hit.focused, active);
            if fill != Color32::TRANSPARENT {
                ui.painter().rect_filled(trect, tr, fill);
            }
            if active && !hit.focused {
                let ul = Rect::from_min_max(
                    pos2(trect.left() + 8.0 * s, (trect.bottom() - 2.5 * s).max(trect.top())),
                    pos2((trect.right() - 8.0 * s).max(trect.left() + 8.0 * s), trect.bottom()),
                );
                if ul.is_positive() {
                    ui.painter()
                        .rect_filled(ul, paint::radius(1.5), SpPalette::BLUE_8);
                }
            }
            paint::line(
                ui.painter(),
                trect.center(),
                Align2::CENTER_CENTER,
                tab.title(),
                if active || hit.focused {
                    w::font_semibold(14.5 * s)
                } else {
                    w::font(14.5 * s)
                },
                ink,
                (trect.width() - 10.0 * s).max(1.0),
            );
            if hit.activated {
                bp.manage.property_tab = tab;
                ui.ctx().request_repaint();
            }
        }
        y = bar_rect.bottom() + 14.0 * s;
    }

    let active_tab = bp.manage.property_tab;
    let show_general = !steam_skin || active_tab == GamePropertyTab::General;
    let show_compat = !steam_skin || active_tab == GamePropertyTab::Compatibility;
    let show_updates = !steam_skin || active_tab == GamePropertyTab::Updates;
    let show_betas = !steam_skin || active_tab == GamePropertyTab::Betas || bp.manage.beta_preview.is_some();
    let show_dlc = !steam_skin || active_tab == GamePropertyTab::General || bp.manage.dlc_plan.is_some();
    let show_installed = !steam_skin
        || active_tab == GamePropertyTab::InstalledFiles
        || bp.manage.confirm_uninstall
        || bp.manage.cleanup_plan.is_some()
        || has_move_review;

    let fav_id = Id::unique(("bp-manage-fav", id));
    if show_general {
        bp.preferred = Some(fav_id);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if installed.is_none() && !op_busy && !launch_pending
        && install::entry(bp, ui, f, id, &mut y, width)
    {
        return y - top;
    }

    // ---- General & Quick toggles ----
    if show_general {
    heading(ui, f, &mut y, t!("General"));
    if compact_row(
        bp,
        ui,
        f,
        fav_id,
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        icons::STAR,
        t!("Favorite"),
        if snap.favorite { t!("On") } else { t!("Off") },
    )
    .activated
    {
        with_library(f.app, f.actions, |lib, cx| lib.toggle_favorite(cx, id));
        bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
    }
    y += row_step;

    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-hidden", id)),
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        icons::EYE_SLASH,
        t!("Hide this game"),
        if snap.hidden { t!("Hidden") } else { t!("Visible") },
    )
    .activated
    {
        with_library(f.app, f.actions, |lib, cx| lib.toggle_hidden(cx, id));
        bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
    }
    y += row_step;

    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-overlay", id)),
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        icons::STACK,
        t!("In-game overlay"),
        if snap.overlay_on { t!("On") } else { t!("Off") },
    )
    .activated
    {
        with_library(f.app, f.actions, |lib, _| lib.set_game_overlay(id, !snap.overlay_on));
    }
    y += row_step;

    let edit_id = Id::unique(("bp-launch-options", id));
    let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    let editing = bp.manage.launch.is_some();
    let hit = compact_row(bp, ui, f, edit_id, rect, icons::TAG,
        if editing { "" } else { t!("Launch options") },
        if editing { "" } else { t!("Keyboard") });
    if let Some(draft) = &bp.manage.launch {
        bp.osk.field_rect = Some(rect);
        let inner = Rect::from_min_max(pos2(left + 52.0 * s, y + 8.0 * s),
            pos2(rect.right() - 18.0 * s, rect.bottom() - 8.0 * s));
        super::osk::paint_single_line_field(ui.painter(), inner, &draft.text, t!("Launch options"),
            w::font_semibold(21.0 * s), &f.t, f.now, true, bp.osk.caret, bp.osk.selected_all);
    } else if hit.activated
        && let Some(text) = with_library(f.app, f.actions, |lib, _| lib.game_launch_options(id).to_owned())
    {
        bp.osk.reset_focus();
        bp.osk.sync_target(edit_id, &text);
        bp.manage.launch = Some(LaunchEdit { app: id, owner: f.app.state.steam_id, text });
        ui.ctx().request_repaint();
    }
    y += row_step;

    if !snap.language.is_empty() || bp.manage.installed_language.is_some() || owned.as_ref().is_some_and(|app| {
        !app.supported_languages.is_empty() || !client::game_language::choices(app).is_empty()
    }) {
        let target = if snap.language.is_empty() { bp.manage.installed_language.as_deref() } else { Some(snap.language.as_str()) };
        let status = target.map(super::game_language::label).unwrap_or_else(|| t!("Keep game language")).to_owned();
        if compact_row(
            bp, ui, f, Id::unique(("bp-manage-language", id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::GLOBE, t!("Game language"), &status,
        ).activated {
            bp.open(Page::GameLanguage(id), f.now);
        }
        y += row_step;
    }

    if !f.app.demo && id != 0 && let Some(owner) = super::identity::viewer(&f.app.state) {
        let key = (owner, id);
        let open = bp.manage.family_details == Some(key);
        let can_select = client::STANDALONE_ARM && f.app.state.online();
        let row_status = if open {
            t!("Close").to_string()
        } else if let Some(conflict) = super::identity::conflict_notice(&f.app.state, id) {
            conflict.title
        } else if let Some(badge) = super::identity::borrowed_badge(&f.app.state, id) {
            badge.pill
        } else if can_select {
            t!("View copies").to_string()
        } else {
            t!("Read only").to_string()
        };
        if compact_row(bp, ui, f, Id::unique(("family-source", key)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::USERS, t!("Steam Family"), &row_status).activated {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            bp.manage.family_copy.clear_view();
            bp.manage.family_details = (!open).then_some(key);
        }
        y += row_step;
        if bp.manage.family_details == Some(key) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let note = bp.manage.family_copy.summary(&f.app.state, id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let note = super::identity::family_note(&f.app.state, id);
            y = paint::wrapped(ui.painter(), pos2(left, y), &note, w::font(19.0 * s),
                c_dim, width, usize::MAX).bottom() + 16.0 * s;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            family_copy::show(bp, ui, f, key, &mut y, left, width);
        }
    } else {
        bp.manage.family_details = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        bp.manage.family_copy.clear_view();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && f.app.state.steam_id != 0 {
        let owner = f.app.state.steam_id;
        if compact_row(bp, ui, f, Id::unique(("local-groups", owner, id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::TAG, t!("Local collections"), if snap.hidden { t!("Hidden") } else { t!("Visible") }).activated {
            bp.open(Page::LocalCollections(owner, id), f.now);
        }
        y += row_step;
        if bp.workshop.has(id) || owned.as_ref().is_some_and(|a| a.categories.contains(&30)) {
            if compact_row(bp, ui, f, Id::unique(("ws-history", owner, id)),
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                icons::CUBE, t!("Workshop activity"), t!("Read only")).activated {
                bp.open(Page::Workshop(owner, id, None), f.now);
            }
            y += row_step;
        }
    }
    }

    if show_compat {
    if let Some(g) = installed.as_ref().filter(|_| !f.app.demo) {
        let ctrl_label = match client::app_controller(id) {
            1 => t!("Enable Steam Input"),
            2 => t!("Disable Steam Input"),
            _ => t!("Use the default settings"),
        };
        if compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-controller", id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::CONTROLLER,
            t!("Steam Input"),
            ctrl_label,
        )
        .activated
        {
            bp.open(Page::Controller(id), f.now);
        }
        y += row_step;

        #[cfg(target_os = "linux")]
        {
            if let Some(missing_tool) = owned
                .as_ref()
                .and_then(|app| client::launch_mode_peek(app, &g.install_dir))
                .as_ref()
                .and_then(|mode| match mode {
                    client::LaunchMode::NoSteam { reason } => client::missing_compat_tool_name(reason),
                    _ => None,
                })
                .map(|raw| raw.trim().chars().filter(|c| !c.is_control()).take(96).collect::<String>())
                .filter(|name| !name.is_empty())
                && client::app_proton(id).is_some()
            {
                let compat_busy = op_busy || running || f.app.state.launching == Some(id);
                let hit = compact_row(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-reset-compat", id)),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    icons::REFRESH,
                    t!("Reset compatibility preference"),
                    &missing_tool,
                );
                y += row_step;
                if hit.activated {
                    if compat_busy {
                        notify_locked(
                            bp,
                            f,
                            if running { t!("Close the game first.") } else { busy_message() },
                        );
                    } else {
                        match client::runtime_config::set_compat_tool(id, None) {
                            Ok(_) => {
                                bp.manage.runtime.invalidate();
                                bp.compat_cache = None;
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                {
                                    client::odin_display::forget_launch_preview(id, &g.install_dir);
                                    bp.odin_display_cache = None;
                                }
                                f.actions.push(extensions::Action::Toast(
                                    t!("Reset compatibility preference").into(),
                                ));
                                ui.ctx().request_repaint();
                            }
                            Err(err) => {
                                f.actions.push(extensions::Action::Toast(t!(
                                    "Compatibility tool could not be saved: {err}",
                                    err = err.to_string()
                                )));
                            }
                        }
                    }
                }
            }
            runtime_ui::show(
                bp,
                ui,
                f,
                id,
                g,
                owned.as_ref(),
                op_busy || running || f.app.state.launching == Some(id),
                &mut y,
                left,
                width,
            );
        }
        #[cfg(not(target_os = "linux"))]
        let _ = g;
    }
    }

    if show_general {
    if let Some(notice) = super::remote_play::game_notice(
        owned.as_ref().map_or(&[], |a| a.categories.as_slice()),
    ) {
        y = paint::wrapped(
            ui.painter(),
            pos2(left, y),
            notice,
            w::font(18.0 * s),
            c_dim,
            width,
            usize::MAX,
        )
        .bottom()
            + 16.0 * s;
    }

    // ---- Steam Cloud ----
    if secondary {
        y = paint::wrapped(ui.painter(), pos2(left, y), t!("Cloud management, moving and uninstalling use the default copy."),
            w::font(19.0 * s), c_dim, width, usize::MAX).bottom() + 16.0 * s;
    } else if let Some(cloud_cfg) = owned.as_ref().and_then(|o| o.cloud.as_ref()) {
        y += 14.0 * s;
        heading(ui, f, &mut y, t!("Steam Cloud"));
        let live = (!f.app.demo || crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&f.app.state);
        let pending = f.app.state.cloud_pending.contains(&id);
        let global_on = f.app.prefs.cloud;
        let cloud_on = !snap.cloud_off;
        let mut checking = false;
        if let Some(g) = &installed
            && global_on && cloud_on
            && live && !launch_pending && !op_busy && !running && f.app.state.launching != Some(id) && f.app.state.restoring.is_none()
            // The direct Home shortcut is local. Leave explicit Refresh available.
            && !bp.direct_home_manage(id)
            && !bp.manage.cloud_checked
            && !f.app.state.cloud.contains_key(&id)
            && !f.app.state.cloud_syncing.contains(&id)
        {
            checking = true;
            bp.manage.cloud_checked = true;
            f.app.client.send(Command::CloudSync {
                app_id: id,
                install_dir: g.install_dir.clone(),
                mode: client::cloud::Mode::Check,
                keep_local: vec![],
                keep_cloud: vec![],
                then_launch: None,
            });
        }
        let report = f.app.state.cloud.get(&id).cloned();
        let syncing = f.app.state.cloud_syncing.contains(&id);
        if compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-cloud-toggle", id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::CLOUD_CHECK,
            t!("Keep saves in sync with Steam Cloud"),
            if !cloud_on { t!("Off") } else if !global_on { t!("On (global sync off)") } else { t!("On") },
        )
        .activated
        {
            with_library(f.app, f.actions, |lib, cx| lib.set_game_cloud(cx, id, !cloud_on));
        }
        y += row_step;

        let quota = report.as_ref().map(|r| r.quota_bytes).filter(|q| *q > 0).unwrap_or(cloud_cfg.quota);
        let used = report.as_ref().map(|r| ui::bytes(r.cloud_bytes)).unwrap_or_else(|| "—".into());
        let notice = crate::offline_ui::cloud_notice(live, syncing, pending, report.as_ref());
        let attention = notice.is_some();
        let summary = if let Some(summary) = notice {
            summary
        } else if !global_on {
            t!("Automatic Steam Cloud sync is off in Settings.").to_string()
        } else if let Some(r) = &report {
            if r.uploaded > 0 || r.downloaded > 0 {
                t!("Synced {when}: {up} up, {down} down", when = ui::ago(r.finished), up = r.uploaded, down = r.downloaded)
            } else {
                format!("{used} / {} · {}", ui::bytes(quota), t!("{n} files in the cloud · checked {when}", n = r.cloud_files, when = ui::ago(r.finished)))
            }
        } else {
            format!("{used} / {}", ui::bytes(quota))
        };
        paint::line(
            ui.painter(),
            pos2(left + 4.0 * s, y),
            Align2::LEFT_TOP,
            &summary,
            w::font(18.0 * s),
            if attention { c_away } else { c_dim },
            width,
        );
        y += 34.0 * s;

        if let Some(g) = &installed {
            let cloud_locked = checking || !live || launch_pending || syncing || op_busy || running
                || f.app.state.launching == Some(id) || f.app.state.restoring.is_some();
            let cloud_locked_msg = || {
                if running {
                    t!("Close the game first.")
                } else if syncing || checking {
                    t!("Syncing…")
                } else if !live {
                    t!("Go online to sync Steam Cloud saves.")
                } else {
                    busy_message()
                }
            };
            let (_, refresh) = button(
                bp, ui, f, Id::unique(("bp-manage-cloud-check", id)), pos2(left, y), 0.0,
                Some(icons::REFRESH), t!("Refresh cloud files"),
                if cloud_locked { Kind::Muted } else { Kind::Secondary }, None,
            );
            if refresh.activated {
                if cloud_locked {
                    notify_locked(bp, f, cloud_locked_msg());
                } else {
                    f.app.client.send(Command::CloudSync {
                        app_id: id,
                        install_dir: g.install_dir.clone(),
                        mode: client::cloud::Mode::Check,
                        keep_local: vec![],
                        keep_cloud: vec![],
                        then_launch: None,
                    });
                }
            }
            y += 88.0 * s;
            let cloud_locked = cloud_locked || (refresh.activated && !cloud_locked);
            let sync_label = if syncing {
                t!("Syncing…")
            } else if running {
                t!("Close the game first.")
            } else {
                t!("Sync now")
            };
            let (r, sync_hit) = button(
                bp,
                ui,
                f,
                Id::unique(("bp-manage-cloud-sync", id)),
                pos2(left, y),
                0.0,
                Some(icons::REFRESH),
                sync_label,
                if cloud_locked { Kind::Muted } else { Kind::Secondary },
                None,
            );
            if sync_hit.activated {
                if cloud_locked {
                    notify_locked(bp, f, cloud_locked_msg());
                } else {
                    f.app.client.send(Command::CloudSync {
                        app_id: id,
                        install_dir: g.install_dir.clone(),
                        mode: client::cloud::Mode::Sync,
                        keep_local: vec![],
                        keep_cloud: vec![],
                        then_launch: None,
                    });
                }
            }
            let bx = r.right() + 16.0 * s;
            if let Some(rep) = report.as_ref().filter(|r| !r.conflicts.is_empty() && r.errors.is_empty() && r.review.is_some()) {
                let (_, review_hit) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-cloud-review", id)),
                    pos2(bx, y),
                    0.0,
                    Some(icons::WARNING),
                    t!("Review conflict"),
                    if cloud_locked { Kind::Muted } else { Kind::Primary },
                    None,
                );
                if review_hit.activated {
                    if cloud_locked {
                        notify_locked(bp, f, cloud_locked_msg());
                    } else {
                        let drive = super::cloud_conflict::DriveLocation::for_install(f.app, &g.install_dir);
                        bp.cloud_conflict.open_manual(
                            f.app.state.steam_id,
                            id,
                            g.install_dir.clone(),
                            rep.clone(),
                            drive,
                            ui.ctx().cumulative_frame_nr(),
                        );
                        ui.ctx().request_repaint();
                    }
                }
            }
            y += 88.0 * s;
            if let Some(receipt) = client::cloud::latest_backup(id, f.app.state.steam_id) {
                let (_, restore_hit) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-cloud-rollback", id)),
                    pos2(left, y),
                    0.0,
                    Some(icons::REFRESH),
                    t!("Restore last rollback backup"),
                    if cloud_locked { Kind::Muted } else { Kind::Secondary },
                    None,
                );
                if restore_hit.activated {
                    if cloud_locked {
                        notify_locked(bp, f, cloud_locked_msg());
                    } else {
                        match client::cloud::restore_from_backup(&receipt) {
                            Ok(outcome) => {
                                f.actions.push(extensions::Action::Toast(
                                    t!(
                                        "Restored {n} local save files from rollback backup.",
                                        n = outcome.restored_files
                                    )
                                    .into(),
                                ));
                                ui.ctx().request_repaint();
                            }
                            Err(err) => {
                                f.actions.push(extensions::Action::Toast(
                                    t!("Could not restore rollback backup: {err}", err = err).into(),
                                ));
                            }
                        }
                    }
                }
                y += 88.0 * s;
            }
            if let Some(rep) = report.as_ref().filter(|r| !r.conflicts.is_empty() && r.errors.is_empty() && r.review.is_some()) {
                let drive = super::cloud_conflict::DriveLocation::for_install(f.app, &g.install_dir);
                let conflict_line = if rep.conflicts.len() == 1 {
                    format!("{} · {}", t!("1 conflicting file · Review before syncing"), drive.label())
                } else {
                    format!("{} · {}", t!("{n} conflicting files · Review before syncing", n = rep.conflicts.len()), drive.label())
                };
                paint::line(
                    ui.painter(),
                    pos2(left + 4.0 * s, y),
                    Align2::LEFT_TOP,
                    &conflict_line,
                    w::font(17.5 * s),
                    c_away,
                    width,
                );
                y += 30.0 * s;
            }
        }
    }
    }

    // ---- Updates & Betas ----
    if show_updates {
    y += 14.0 * s;
    heading(ui, f, &mut y, t!("Updates"));
    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-auto-upd", id)),
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        icons::DOWNLOAD,
        t!("Automatic updates"),
        auto_update_label(snap.auto_update),
    )
    .activated
    {
        let next = (snap.auto_update + 1) % 3;
        with_library(f.app, f.actions, |lib, _| lib.set_game_auto_update(id, next));
    }
    y += row_step;

    if compact_row(
        bp,
        ui,
        f,
        Id::unique(("bp-manage-bg-dl", id)),
        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
        icons::CLOCK,
        t!("Background downloads"),
        background_dl_label(snap.background),
    )
    .activated
    {
        let next = (snap.background + 1) % 3;
        with_library(f.app, f.actions, |lib, _| lib.set_game_background_downloads(id, next));
    }
    y += row_step;
    }

    // Public / passwordless betas.
    if show_betas {
    if let Some(o) = &owned {
        let installed_branch = crate::builtin::library::display_branch("", &bp.manage.installed_build.1);
        let chosen = crate::builtin::library::display_branch(&snap.branch, installed_branch);
        let public_branches = version_rows(&o.branches, installed_branch, chosen);
        if !public_branches.is_empty() {
            y += 14.0 * s;
            heading(ui, f, &mut y, t!("Versions & betas"));
            let switch = (chosen != installed_branch)
                .then(|| switch_id(id, &bp.manage.installed_build, chosen, &public_branches)).flatten();
            let installed_branch = installed_branch.to_owned();
            let chosen = chosen.to_owned();
            let mut picked = false;
            for branch in &public_branches {
                let label = if branch.name == "public" {
                    t!("None (default version)").to_string()
                } else if !branch.description.is_empty() {
                    format!("{} · {}", branch.name, branch.description)
                } else {
                    branch.name.clone()
                };
                let selected = chosen == branch.name;
                let status = if installed.is_some() && bp.manage.installed_build.0 != 0 && branch.name == installed_branch {
                    t!("Installed")
                } else if selected {
                    t!("Selected")
                } else {
                    ""
                };
                if compact_row(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-beta", id, &branch.name)),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    if selected { icons::CHECK } else { icons::BRANCH },
                    &label,
                    status,
                )
                .activated && !picked && (!client::STANDALONE_ARM || (!bp.focus.moved && !bp.launch_dialog))
                {
                    picked = true;
                    let target = branch.name.clone();
                    with_library(f.app, f.actions, |lib, _| lib.set_game_branch(id, target));
                }
                y += row_step;
            }
            if let (Some(g), Some(switch)) = (&installed, switch) {
                let switch_btn_id = switch.with((&g.library, &g.install_dir));
                let preview_active = bp
                    .manage
                    .beta_preview
                    .as_ref()
                    .is_some_and(|p| p.app_id == id && p.to_branch == chosen && p.target_path == g.install_dir);
                let beta_label = if defer_copy {
                    t!("Busy")
                } else if offline_apply {
                    t!("Go online to apply changes")
                } else {
                    t!("Switch now")
                };
                if preview_active {
                    let preview = bp.manage.beta_preview.clone().unwrap();
                    let inner_w = width - 40.0 * s;
                    let cancel_w = paint::pill_width(ui, true, t!("Cancel"), s);
                    let confirm_w = paint::pill_width(ui, true, beta_label, s);
                    let stack_btns = cancel_w + 18.0 * s + confirm_w > inner_w;
                    let panel_h = if stack_btns { 328.0 * s } else { 244.0 * s };
                    let panel = Rect::from_min_size(pos2(left, y + 6.0 * s), vec2(width, panel_h));
                    if steam_skin {
                        steam_skin_modals::paint_inline_confirm_card(ui.painter(), panel, s, false, &modal_palette);
                    } else {
                        ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.surface);
                        ui.painter().rect_stroke(
                            panel,
                            paint::radius(14.0 * s),
                            egui::Stroke::new(1.5 * s, f.t.accent.gamma_multiply(0.65)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let inner = panel.shrink(20.0 * s);
                    ui.painter().text(
                        inner.left_top(),
                        Align2::LEFT_TOP,
                        t!("Confirm branch switch (preview)"),
                        w::font_bold(22.0 * s),
                        c_text,
                    );
                    let transition = format!(
                        "{} (#{}) → {} (#{})",
                        preview.from_branch, preview.from_build, preview.to_branch, preview.to_build
                    );
                    paint::line(
                        ui.painter(),
                        inner.left_top() + vec2(0.0, 32.0 * s),
                        Align2::LEFT_TOP,
                        &transition,
                        w::font_semibold(18.0 * s),
                        c_text,
                        inner.width(),
                    );
                    let path_line = format!(
                        "{}: {}",
                        t!("Target path"),
                        preview.target_path.display()
                    );
                    paint::line(
                        ui.painter(),
                        inner.left_top() + vec2(0.0, 58.0 * s),
                        Align2::LEFT_TOP,
                        &path_line,
                        w::font(17.0 * s),
                        c_dim,
                        inner.width(),
                    );
                    let size_line = format!(
                        "{}: {} · {}: {}",
                        t!("Current size"),
                        ui::bytes(preview.current_bytes),
                        t!("Estimated target size"),
                        if preview.estimated_target_bytes > 0 {
                            ui::bytes(preview.estimated_target_bytes)
                        } else {
                            "—".into()
                        }
                    );
                    paint::line(
                        ui.painter(),
                        inner.left_top() + vec2(0.0, 84.0 * s),
                        Align2::LEFT_TOP,
                        &size_line,
                        w::font(17.0 * s),
                        c_dim,
                        inner.width(),
                    );
                    paint::line(
                        ui.painter(),
                        inner.left_top() + vec2(0.0, 110.0 * s),
                        Align2::LEFT_TOP,
                        t!("Cancel touches zero files. Switching branches never touches saves, shared runtimes, or other games."),
                        w::font(16.0 * s),
                        c_faint,
                        inner.width(),
                    );
                    let cancel_y = if stack_btns {
                        inner.bottom() - 156.0 * s
                    } else {
                        inner.bottom() - 72.0 * s
                    };
                    let cancel_id = Id::unique(("bp-manage-beta-cancel", id));
                    let (r, cancel) = button(
                        bp,
                        ui,
                        f,
                        cancel_id,
                        pos2(inner.left(), cancel_y),
                        0.0,
                        Some(icons::X),
                        t!("Cancel"),
                        Kind::Secondary,
                        None,
                    );
                    let confirm_pos = if stack_btns {
                        pos2(inner.left(), r.bottom() + 12.0 * s)
                    } else {
                        pos2(r.right() + 18.0 * s, cancel_y)
                    };
                    let (_, confirm) = button(
                        bp,
                        ui,
                        f,
                        switch.with((&g.library, &g.install_dir, "confirm")),
                        confirm_pos,
                        0.0,
                        Some(icons::DOWNLOAD),
                        beta_label,
                        if defer_copy || offline_apply { Kind::Muted } else { Kind::Primary },
                        None,
                    );
                    if cancel.activated {
                        bp.manage.cancel_inline_confirm(&mut bp.focus);
                        ui.ctx().request_repaint();
                    } else if confirm.activated {
                        if defer_copy {
                            notify_locked(bp, f, busy_message());
                        } else if offline_apply {
                            notify_locked(bp, f, t!("Go online to apply changes"));
                        } else if !picked
                            && (!client::STANDALONE_ARM || (!bp.focus.moved && !bp.launch_dialog))
                        {
                            bp.manage.beta_preview = None;
                            bp.manage.beta_return_focus = None;
                            let lib_path = g.library.clone();
                            with_library(f.app, f.actions, |lib, cx| lib.apply_game_changes(cx, id, lib_path));
                        }
                    }
                    y = panel.bottom() + 18.0 * s;
                } else {
                    apply_uninstall_focus(&mut bp.manage.restore_focus, switch_btn_id, &mut bp.preferred, &mut bp.focus.current);
                    let (_, hit) = button(
                        bp,
                        ui,
                        f,
                        switch_btn_id,
                        pos2(left, y + 6.0 * s),
                        0.0,
                        Some(icons::DOWNLOAD),
                        beta_label,
                        if defer_copy || offline_apply { Kind::Muted } else { Kind::Primary },
                        None,
                    );
                    // Focus movement and selection must settle before opening preview.
                    if hit.activated {
                        if defer_copy {
                            notify_locked(bp, f, busy_message());
                        } else if offline_apply {
                            notify_locked(bp, f, t!("Go online to apply changes"));
                        } else if !picked
                            && (!client::STANDALONE_ARM || (!bp.focus.moved && !bp.launch_dialog))
                        {
                            bp.manage.beta_preview = build_beta_switch_preview(
                                id,
                                o,
                                &installed_branch,
                                bp.manage.installed_build.0,
                                &chosen,
                                g,
                                &bp.manage.installed_depots,
                            );
                            if bp.manage.beta_preview.is_some() {
                                bp.manage.beta_return_focus = Some(switch_btn_id);
                                bp.focus.current = Some(Id::unique(("bp-manage-beta-cancel", id)));
                            }
                        }
                    }
                    y += 92.0 * s;
                }
            }
        }
    }
    }

    // ---- DLC ----
    let dlcs = f.app.state.apps.as_ref().map(|apps| dlc_rows(apps.values(), id)).unwrap_or_default();
    if show_dlc && !dlcs.is_empty() {
        y += 14.0 * s;
        heading(ui, f, &mut y, &t!("DLC ({n})", n = dlcs.len()));
        for (dlc_id, name) in &dlcs {
            let dlc_id = *dlc_id;
            let target = Id::unique(("bp-manage-dlc", id, dlc_id));
            let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            // Keep controller navigation across the entire collection without probing offscreen depots.
            if !ui.clip_rect().intersects(rect) {
                bp.focus.item(ui, target, rect, ui.clip_rect(), Place::Page);
                y += row_step;
                continue;
            }
            let has_content = owned.as_ref().is_some_and(|o| o.depots.iter().any(|x| x.dlc_app == Some(dlc_id)));
            let is_installed = bp.manage.installed_depots.iter().any(|x| x.dlc_app == Some(dlc_id));
            let on = if installed.is_some() && has_content {
                (is_installed && !snap.disabled_dlc.contains(&dlc_id)) || snap.enabled_dlc.contains(&dlc_id)
            } else {
                !snap.disabled_dlc.contains(&dlc_id)
            };
            let size: u64 = owned
                .as_ref()
                .map(|o| {
                    o.depots
                        .iter()
                        .filter(|x| x.dlc_app == Some(dlc_id))
                        .filter_map(|x| x.manifest(crate::builtin::library::display_branch(&snap.branch, &bp.manage.installed_build.1))
                            .filter(|m| m.0 != 0).map(|m| m.1))
                        .sum()
                })
                .unwrap_or(0);
            let status = if size > 0 {
                format!("{} · {}", ui::bytes(size), if on { t!("On") } else { t!("Off") })
            } else if on {
                t!("On").into()
            } else {
                t!("Off").into()
            };
            if compact_row(
                bp,
                ui,
                f,
                target,
                rect,
                if on { icons::CHECK } else { icons::PACKAGE },
                name,
                &status,
            )
            .activated
            {
                bp.manage.dlc_plan = None;
                with_library(f.app, f.actions, |lib, _| lib.toggle_game_dlc(id, dlc_id, !on));
            }
            y += row_step;
        }
        if let Some(g) = &installed {
            let dlc_apply_id = Id::unique(("bp-manage-dlc-apply", id));
            let dlc_label = if defer_copy {
                t!("Busy")
            } else if offline_apply {
                t!("Go online to apply changes")
            } else {
                t!("Apply DLC changes")
            };
            let dlc_plan_active = bp
                .manage
                .dlc_plan
                .as_ref()
                .is_some_and(|p| p.app_id == id && p.target_path == g.install_dir);
            if dlc_plan_active {
                let plan = bp.manage.dlc_plan.clone().unwrap();
                let item_lines = (plan.to_install.len() + plan.to_remove.len()).min(6);
                let inner_w = width - 40.0 * s;
                let cancel_w = paint::pill_width(ui, true, t!("Cancel"), s);
                let confirm_w = paint::pill_width(ui, true, dlc_label, s);
                let stack_btns = cancel_w + 18.0 * s + confirm_w > inner_w;
                let panel_h = (224.0 + item_lines as f32 * 24.0 + if stack_btns { 84.0 } else { 0.0 }) * s;
                let panel = Rect::from_min_size(pos2(left, y + 6.0 * s), vec2(width, panel_h));
                if steam_skin {
                    steam_skin_modals::paint_inline_confirm_card(ui.painter(), panel, s, false, &modal_palette);
                } else {
                    ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.surface);
                    ui.painter().rect_stroke(
                        panel,
                        paint::radius(14.0 * s),
                        egui::Stroke::new(1.5 * s, f.t.accent.gamma_multiply(0.65)),
                        egui::StrokeKind::Inside,
                    );
                }
                let inner = panel.shrink(20.0 * s);
                ui.painter().text(
                    inner.left_top(),
                    Align2::LEFT_TOP,
                    t!("Confirm DLC change plan"),
                    w::font_bold(22.0 * s),
                    c_text,
                );
                let mut py = inner.top() + 32.0 * s;
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py),
                    Align2::LEFT_TOP,
                    &format!("{}: {}", t!("Target path"), plan.target_path.display()),
                    w::font(17.0 * s),
                    c_dim,
                    inner.width(),
                );
                py += 26.0 * s;
                let summary = format!(
                    "{} {} ({}) · {} {} ({})",
                    t!("Install"),
                    plan.to_install.len(),
                    ui::bytes(plan.add_bytes),
                    t!("Remove"),
                    plan.to_remove.len(),
                    ui::bytes(plan.remove_bytes),
                );
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py),
                    Align2::LEFT_TOP,
                    &summary,
                    w::font_semibold(17.5 * s),
                    c_text,
                    inner.width(),
                );
                py += 26.0 * s;
                let mut shown = 0usize;
                for item in &plan.to_install {
                    if shown >= 6 { break; }
                    paint::line(
                        ui.painter(),
                        pos2(inner.left(), py),
                        Align2::LEFT_TOP,
                        &format!("+ {} ({})", item.name, ui::bytes(item.bytes)),
                        w::font(16.5 * s),
                        c_play,
                        inner.width(),
                    );
                    py += 24.0 * s;
                    shown += 1;
                }
                for item in &plan.to_remove {
                    if shown >= 6 { break; }
                    paint::line(
                        ui.painter(),
                        pos2(inner.left(), py),
                        Align2::LEFT_TOP,
                        &format!("- {} ({})", item.name, ui::bytes(item.bytes)),
                        w::font(16.5 * s),
                        c_away,
                        inner.width(),
                    );
                    py += 24.0 * s;
                    shown += 1;
                }
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py + 4.0 * s),
                    Align2::LEFT_TOP,
                    t!("Cancel touches zero files. Only selected DLC changes; saves, shared runtimes, and other games are untouched."),
                    w::font(16.0 * s),
                    c_faint,
                    inner.width(),
                );
                let cancel_y = if stack_btns {
                    inner.bottom() - 156.0 * s
                } else {
                    inner.bottom() - 72.0 * s
                };
                let cancel_id = Id::unique(("bp-manage-dlc-cancel", id));
                let (r, cancel) = button(
                    bp,
                    ui,
                    f,
                    cancel_id,
                    pos2(inner.left(), cancel_y),
                    0.0,
                    Some(icons::X),
                    t!("Cancel"),
                    Kind::Secondary,
                    None,
                );
                let confirm_pos = if stack_btns {
                    pos2(inner.left(), r.bottom() + 12.0 * s)
                } else {
                    pos2(r.right() + 18.0 * s, cancel_y)
                };
                let (_, confirm) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-dlc-confirm", id)),
                    confirm_pos,
                    0.0,
                    Some(icons::DOWNLOAD),
                    dlc_label,
                    if defer_copy || offline_apply || !plan.has_changes() { Kind::Muted } else { Kind::Primary },
                    None,
                );
                if cancel.activated {
                    bp.manage.cancel_inline_confirm(&mut bp.focus);
                    ui.ctx().request_repaint();
                } else if confirm.activated {
                    if defer_copy {
                        notify_locked(bp, f, busy_message());
                    } else if offline_apply {
                        notify_locked(bp, f, t!("Go online to apply changes"));
                    } else if !plan.has_changes() {
                        notify_locked(bp, f, t!("No DLC changes to apply."));
                    } else {
                        bp.manage.dlc_plan = None;
                        let lib_path = g.library.clone();
                        with_library(f.app, f.actions, |lib, cx| lib.apply_game_changes(cx, id, lib_path));
                    }
                }
                y = panel.bottom() + 18.0 * s;
            } else {
                apply_uninstall_focus(&mut bp.manage.restore_focus, dlc_apply_id, &mut bp.preferred, &mut bp.focus.current);
                let (_, hit) = button(
                    bp,
                    ui,
                    f,
                    dlc_apply_id,
                    pos2(left, y + 6.0 * s),
                    0.0,
                    Some(icons::DOWNLOAD),
                    dlc_label,
                    if defer_copy || offline_apply { Kind::Muted } else { Kind::Primary },
                    None,
                );
                if hit.activated {
                    if defer_copy {
                        notify_locked(bp, f, busy_message());
                    } else if offline_apply {
                        notify_locked(bp, f, t!("Go online to apply changes"));
                    } else {
                        let dlc_branch = crate::builtin::library::display_branch(&snap.branch, &bp.manage.installed_build.1);
                        let plan = build_dlc_change_plan(
                            id,
                            owned.as_ref(),
                            &dlcs,
                            &bp.manage.installed_depots,
                            &snap.enabled_dlc,
                            &snap.disabled_dlc,
                            dlc_branch,
                            g,
                        );
                        bp.manage.dlc_plan = Some(plan);
                        bp.focus.current = Some(Id::unique(("bp-manage-dlc-cancel", id)));
                    }
                }
                y += 92.0 * s;
            }
        }
    }

    // ---- Installed files: Verify, Move, Uninstall ----
    if let Some(g) = installed.filter(|_| show_installed) {
        y += 14.0 * s;
        heading(ui, f, &mut y, t!("Installed files"));

        if let Some((ok, total, healthy)) = snap.verify_report {
            let msg = t!("Last check: {ok} of {total} files OK", ok = ok, total = total);
            paint::line(
                ui.painter(),
                pos2(left + 4.0 * s, y),
                Align2::LEFT_TOP,
                &msg,
                w::font_semibold(18.0 * s),
                if healthy { c_play } else { c_away },
                width,
            );
            y += 32.0 * s;
        }

        if compact_row(
            bp,
            ui,
            f,
            Id::unique(("bp-manage-verify", id)),
            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
            icons::SHIELD,
            t!("Verify integrity of game files"),
            if op_busy { t!("Busy") } else { "" },
        )
        .activated
        {
            if op_busy {
                notify_locked(bp, f, busy_message());
            } else {
                with_library(f.app, f.actions, |lib, cx| lib.verify_game_quiet(cx, &g));
            }
        }
        y += row_step;

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if secondary { return y - top + 32.0 * s; }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        move_ui::show(bp, ui, f, &g, op_busy, &mut y, left, width);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        // Move between library folders when more than one library exists.
        // Same-filesystem moves are instant renames even with low free space, so
        // show free space as advisory and let `MoveGame` make the authoritative check.
        if !bp.manage.move_targets.is_empty() {
            let targets = bp.manage.move_targets.clone();
            for (dest, free) in targets {
                let free_str = free.map(|b| t!("{free} free", free = ui::bytes(b))).unwrap_or_else(|| "—".into());
                let label = t!("Move to {path}", path = dest.display());
                let status = if op_busy { t!("Busy").to_string() } else { free_str };
                if compact_row(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-move", id, &dest)),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    icons::DRIVES,
                    &label,
                    &status,
                )
                .activated
                {
                    if op_busy {
                        notify_locked(bp, f, busy_message());
                    } else {
                        let running_apps: Vec<AppId> = f
                            .app
                            .state
                            .playing
                            .into_iter()
                            .chain(f.app.state.launching)
                            .collect();
                        match local::storage_breakdown::preflight_move_game(
                            &g,
                            &dest,
                            &running_apps,
                            None,
                        ) {
                            Ok(_) => {
                                f.app.client.send(Command::MoveGame {
                                    game: g.clone(),
                                    dest_library: dest,
                                });
                                f.actions
                                    .push(extensions::Action::Toast(t!("Moving game…").into()));
                            }
                            Err(reason) => {
                                f.actions.push(extensions::Action::Toast(
                                    t!("Move preflight check failed: {reason}", reason = reason),
                                ));
                            }
                        }
                    }
                }
                y += row_step;
            }
        }

        // Scoped cache & compatibility prefix cleanup (Cancel focused by default).
        if !secondary {
            let cleanup_locked = op_busy || running || f.app.state.launching == Some(id);
            let shader_id = Id::unique(("bp-manage-clean-shader", id));
            let compat_id = Id::unique(("bp-manage-clean-compat", id));
            apply_uninstall_focus(&mut bp.manage.restore_focus, shader_id, &mut bp.preferred, &mut bp.focus.current);
            if compact_row(
                bp,
                ui,
                f,
                shader_id,
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                icons::TRASH,
                t!("Clear shader cache (this game only)"),
                if cleanup_locked { t!("Busy") } else { "" },
            )
            .activated
            {
                if cleanup_locked {
                    notify_locked(bp, f, if running { t!("Close the game first.") } else { busy_message() });
                } else {
                    match local::manage::plan_cleanup(&g, local::manage::CleanupScope::ShaderCache) {
                        Ok(plan) => {
                            bp.manage.cleanup_plan = Some(plan);
                            bp.focus.current = Some(Id::unique(("bp-manage-clean-cancel", id)));
                        }
                        Err(e) => f.actions.push(extensions::Action::Toast(e)),
                    }
                }
            }
            y += row_step;

            apply_uninstall_focus(&mut bp.manage.restore_focus, compat_id, &mut bp.preferred, &mut bp.focus.current);
            if compact_row(
                bp,
                ui,
                f,
                compat_id,
                Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                icons::TRASH,
                t!("Clean compatibility prefix (preserves saves)"),
                if cleanup_locked { t!("Busy") } else { "" },
            )
            .activated
            {
                if cleanup_locked {
                    notify_locked(bp, f, if running { t!("Close the game first.") } else { busy_message() });
                } else {
                    match local::manage::plan_cleanup(&g, local::manage::CleanupScope::CompatPrefix) {
                        Ok(plan) => {
                            bp.manage.cleanup_plan = Some(plan);
                            bp.focus.current = Some(Id::unique(("bp-manage-clean-cancel", id)));
                        }
                        Err(e) => f.actions.push(extensions::Action::Toast(e)),
                    }
                }
            }
            y += row_step;

            if let Some(plan) = bp.manage.cleanup_plan.clone().filter(|p| p.app_id == id) {
                let shown_targets = plan.targets.len().min(6);
                let extra_lines = shown_targets + usize::from(!plan.preserved_paths.is_empty());
                let confirm_label = t!("Confirm cleanup");
                let inner_w = width - 40.0 * s;
                let cancel_w = paint::pill_width(ui, true, t!("Cancel"), s);
                let confirm_w = paint::pill_width(ui, true, confirm_label, s);
                let stack_btns = cancel_w + 18.0 * s + confirm_w > inner_w;
                let panel_h = (236.0 + extra_lines as f32 * 24.0 + if stack_btns { 84.0 } else { 0.0 }) * s;
                let panel = Rect::from_min_size(pos2(left, y + 6.0 * s), vec2(width, panel_h));
                if steam_skin {
                    steam_skin_modals::paint_inline_confirm_card(ui.painter(), panel, s, true, &modal_palette);
                } else {
                    ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.danger.gamma_multiply(0.10));
                    ui.painter().rect_stroke(
                        panel,
                        paint::radius(14.0 * s),
                        egui::Stroke::new(1.5 * s, f.t.danger.gamma_multiply(0.55)),
                        egui::StrokeKind::Inside,
                    );
                }
                let inner = panel.shrink(20.0 * s);
                let title = match plan.scope {
                    local::manage::CleanupScope::ShaderCache => t!("Confirm shader cache cleanup"),
                    local::manage::CleanupScope::CompatPrefix => t!("Confirm compatibility prefix cleanup"),
                };
                ui.painter().text(
                    inner.left_top(),
                    Align2::LEFT_TOP,
                    title,
                    w::font_bold(22.0 * s),
                    c_text,
                );
                let mut py = inner.top() + 32.0 * s;
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py),
                    Align2::LEFT_TOP,
                    &format!("{}: {}", t!("Scoped root"), plan.root.display()),
                    w::font(17.0 * s),
                    c_dim,
                    inner.width(),
                );
                py += 26.0 * s;
                let totals = if plan.targets.is_empty() {
                    t!("No cleanable files found in this scope.").to_owned()
                } else {
                    format!(
                        "{}: {} ({} {})",
                        t!("Will free"),
                        ui::bytes(plan.total_bytes),
                        plan.total_files,
                        t!("files"),
                    )
                };
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py),
                    Align2::LEFT_TOP,
                    &totals,
                    w::font_semibold(17.5 * s),
                    c_text,
                    inner.width(),
                );
                py += 26.0 * s;
                for target in plan.targets.iter().take(6) {
                    paint::line(
                        ui.painter(),
                        pos2(inner.left(), py),
                        Align2::LEFT_TOP,
                        &format!("• {} ({})", target.path.display(), ui::bytes(target.bytes)),
                        w::font(16.0 * s),
                        c_dim,
                        inner.width(),
                    );
                    py += 24.0 * s;
                }
                if !plan.preserved_paths.is_empty() {
                    paint::line(
                        ui.painter(),
                        pos2(inner.left(), py),
                        Align2::LEFT_TOP,
                        &format!(
                            "{}: {}",
                            t!("Preserved save path"),
                            plan.preserved_paths[0].display()
                        ),
                        w::font(16.0 * s),
                        c_play,
                        inner.width(),
                    );
                    py += 24.0 * s;
                }
                paint::line(
                    ui.painter(),
                    pos2(inner.left(), py + 4.0 * s),
                    Align2::LEFT_TOP,
                    t!("Cancel touches zero files. Never touches saves, shared runtimes, or other games."),
                    w::font(16.0 * s),
                    c_faint,
                    inner.width(),
                );
                let cancel_y = if stack_btns {
                    inner.bottom() - 156.0 * s
                } else {
                    inner.bottom() - 72.0 * s
                };
                let cancel_id = Id::unique(("bp-manage-clean-cancel", id));
                let (r, cancel) = button(
                    bp,
                    ui,
                    f,
                    cancel_id,
                    pos2(inner.left(), cancel_y),
                    0.0,
                    Some(icons::X),
                    t!("Cancel"),
                    Kind::Secondary,
                    None,
                );
                let confirm_pos = if stack_btns {
                    pos2(inner.left(), r.bottom() + 12.0 * s)
                } else {
                    pos2(r.right() + 18.0 * s, cancel_y)
                };
                let (_, confirm) = button(
                    bp,
                    ui,
                    f,
                    Id::unique(("bp-manage-clean-confirm", id)),
                    confirm_pos,
                    0.0,
                    Some(icons::TRASH),
                    confirm_label,
                    if cleanup_locked || plan.targets.is_empty() { Kind::Muted } else { Kind::Danger },
                    None,
                );
                if cancel.activated {
                    bp.manage.cancel_inline_confirm(&mut bp.focus);
                    ui.ctx().request_repaint();
                } else if confirm.activated {
                    if cleanup_locked {
                        notify_locked(bp, f, if running { t!("Close the game first.") } else { busy_message() });
                    } else if plan.targets.is_empty() {
                        notify_locked(
                            bp,
                            f,
                            t!("No cleanable files found in this scope."),
                        );
                    } else {
                        match local::manage::execute_cleanup(&plan, true) {
                            Ok(report) => {
                                let msg = format!(
                                    "{}: {}",
                                    t!("Cleanup complete, freed"),
                                    ui::bytes(report.freed_bytes)
                                );
                                f.actions.push(extensions::Action::Toast(msg));
                            }
                            Err(e) => f.actions.push(extensions::Action::Toast(e)),
                        }
                        bp.manage.cleanup_plan = None;
                    }
                }
                y = panel.bottom() + 18.0 * s;
            }
        }

        // Uninstall with two-step confirmation (Cancel focused by default).
        y += 14.0 * s;
        let cancel_id = Id::unique(("bp-manage-uninst-cancel", id));
        let uninst_id = Id::unique(("bp-manage-uninst", id));
        let uninstall_locked = op_busy || running || snap.uninstalling;
        if bp.manage.confirm_uninstall {
            bp.preferred = Some(cancel_id);
            apply_uninstall_focus(&mut bp.manage.uninstall_focus, cancel_id, &mut bp.preferred, &mut bp.focus.current);
            let inner_w = width - 44.0 * s;
            let cancel_w = paint::pill_width(ui, true, t!("Cancel"), s);
            let confirm_w = paint::pill_width(ui, true, t!("Uninstall"), s);
            let stack_btns = cancel_w + 18.0 * s + confirm_w > inner_w;
            let panel_h = if stack_btns { 288.0 * s } else { 204.0 * s };
            let panel = Rect::from_min_size(pos2(left, y), vec2(width, panel_h));
            if steam_skin {
                steam_skin_modals::paint_inline_confirm_card(ui.painter(), panel, s, true, &modal_palette);
            } else {
                ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.danger.gamma_multiply(0.14));
                ui.painter().rect_stroke(
                    panel,
                    paint::radius(14.0 * s),
                    egui::Stroke::new(1.5 * s, f.t.danger.gamma_multiply(0.6)),
                    egui::StrokeKind::Inside,
                );
            }
            let inner = panel.shrink(22.0 * s);
            ui.painter().text(
                inner.left_top(),
                Align2::LEFT_TOP,
                t!("Uninstall {name}?", name = name),
                w::font_bold(24.0 * s),
                c_text,
            );
            paint::line(
                ui.painter(),
                inner.left_top() + vec2(0.0, 34.0 * s),
                Align2::LEFT_TOP,
                &t!("This deletes {size} from:", size = ui::bytes(g.size_on_disk)),
                w::font(18.0 * s),
                c_dim,
                inner.width(),
            );
            paint::line(
                ui.painter(),
                inner.left_top() + vec2(0.0, 60.0 * s),
                Align2::LEFT_TOP,
                t!("Saves kept inside the game folder are deleted too. Steam Cloud saves aren't affected."),
                w::font(17.0 * s),
                c_faint,
                inner.width(),
            );
            let cancel_y = if stack_btns {
                inner.bottom() - 156.0 * s
            } else {
                inner.bottom() - 72.0 * s
            };
            let (r, cancel) = button(
                bp,
                ui,
                f,
                cancel_id,
                pos2(inner.left(), cancel_y),
                0.0,
                Some(icons::X),
                t!("Cancel"),
                Kind::Secondary,
                None,
            );
            let confirm_pos = if stack_btns {
                pos2(inner.left(), r.bottom() + 12.0 * s)
            } else {
                pos2(r.right() + 18.0 * s, cancel_y)
            };
            let (_, confirm) = button(
                bp,
                ui,
                f,
                Id::unique(("bp-manage-uninst-go", id)),
                confirm_pos,
                0.0,
                Some(icons::TRASH),
                t!("Uninstall"),
                if uninstall_locked { Kind::Muted } else { Kind::Danger },
                None,
            );
            if cancel.activated {
                bp.manage.cancel_inline_confirm(&mut bp.focus);
                ui.ctx().request_repaint();
            } else if confirm.activated {
                if uninstall_locked {
                    let msg = if running {
                        t!("Close the game first.")
                    } else if snap.uninstalling {
                        t!("Uninstalling…")
                    } else {
                        busy_message()
                    };
                    notify_locked(bp, f, msg);
                } else {
                    let ctx = ui.ctx().clone();
                    let started = with_library(f.app, f.actions, |lib, cx| {
                        lib.start_uninstall_bg(cx, ctx, g.clone(), name.clone())
                    })
                    .unwrap_or(false);
                    bp.manage.confirm_uninstall = false;
                    bp.manage.uninstall_focus = None;
                    if started {
                        bp.back(f.now);
                    }
                }
            }
            y = panel.bottom() + 20.0 * s;
        } else {
            apply_uninstall_focus(&mut bp.manage.uninstall_focus, uninst_id, &mut bp.preferred, &mut bp.focus.current);
            let label = if running {
                t!("Close the game first.")
            } else if snap.uninstalling {
                t!("Uninstalling…")
            } else {
                t!("Uninstall")
            };
            let (_, hit) = button(
                bp,
                ui,
                f,
                uninst_id,
                pos2(left, y),
                0.0,
                Some(icons::TRASH),
                label,
                if uninstall_locked { Kind::Muted } else { Kind::Danger },
                None,
            );
            if hit.activated {
                if uninstall_locked {
                    let msg = if running {
                        t!("Close the game first.")
                    } else if snap.uninstalling {
                        t!("Uninstalling…")
                    } else {
                        busy_message()
                    };
                    notify_locked(bp, f, msg);
                } else {
                    bp.manage.confirm_uninstall = true;
                    bp.manage.uninstall_focus = Some(cancel_id);
                    ui.ctx().request_repaint();
                }
            }
            y += 90.0 * s;
        }
    } else {
        bp.manage.uninstall_focus = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { bp.manage.review = None; bp.manage.next_focus = None; }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = bp.focus.item(ui, Id::unique(("bp-manage-spacer", id)), Rect::NOTHING, Rect::NOTHING, Place::Page);
    }

    y - top + 40.0 * s
}

/// Apply a deferred uninstall focus handoff on the frame where `target` is
/// actually registered, so `Focus::end` never falls back to the top of the page.
fn apply_uninstall_focus(
    pending: &mut Option<Id>,
    target: Id,
    preferred: &mut Option<Id>,
    current: &mut Option<Id>,
) {
    if *pending == Some(target) {
        *pending = None;
        *preferred = Some(target);
        *current = None;
    }
}

#[cfg(test)]
mod dlc_tests {
    #[test]
    fn all_owned_dlc_are_reachable_and_ties_use_app_id() {
        let mut apps: Vec<_> = (1..=64).rev().map(|app_id| model::OwnedApp {
            app_id,
            kind: "dlc".into(),
            name: "附加内容".into(),
            parent: Some(100),
            ..Default::default()
        }).collect();
        apps[0].parent = Some(200);
        apps[1].kind = "game".into();
        let rows = super::dlc_rows(apps.iter(), 100);
        assert_eq!(rows.into_iter().map(|r| r.0).collect::<Vec<_>>(), (1..=62).collect::<Vec<_>>());
        assert_eq!(super::dlc_rows(apps.iter(), 200), [(64, "附加内容".into())]);
    }

    #[test]
    fn uninstall_confirm_keeps_focus_and_scroll_without_jumping_to_top() {
        use super::super::focus::{Focus, Place};
        use egui::{Id, Rect, pos2, vec2};

        let ctx = egui::Context::default();
        let fav_id = Id::unique(("bp-manage-fav", 70300u32));
        let uninst_id = Id::unique(("bp-manage-uninst", 70300u32));
        let cancel_id = Id::unique(("bp-manage-uninst-cancel", 70300u32));
        let go_id = Id::unique(("bp-manage-uninst-go", 70300u32));
        let tab_id = Id::unique("tab-library");

        let mut focus = Focus::default();
        focus.current = Some(uninst_id);
        let mut pending: Option<Id> = None;

        // Frame 1: user activates Uninstall at the bottom of the page.
        // Only fav_id and uninst_id are registered on this frame; pending is queued for Frame 2.
        let mut preferred = Some(fav_id);
        let _ = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, fav_id, Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            focus.item(ui, uninst_id, Rect::from_min_size(pos2(0.0, 1400.0), vec2(260.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            // Activation schedules focus for next frame without clobbering focus.current yet.
            pending = Some(cancel_id);
            let assigned = focus.end(&[preferred.unwrap()], tab_id);
            assert!(!assigned, "must not reassign focus to top-of-page preferred item on activation frame");
            assert_eq!(focus.current, Some(uninst_id));
        });

        // Frame 2: inline uninstall confirmation renders cancel_id & go_id; deferred handoff focuses cancel_id.
        preferred = Some(fav_id);
        let _ = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, fav_id, Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            preferred = Some(cancel_id);
            super::apply_uninstall_focus(&mut pending, cancel_id, &mut preferred, &mut focus.current);
            focus.item(ui, cancel_id, Rect::from_min_size(pos2(0.0, 1500.0), vec2(200.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            focus.item(ui, go_id, Rect::from_min_size(pos2(218.0, 1500.0), vec2(220.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            let assigned = focus.end(&[preferred.unwrap()], tab_id);
            assert!(assigned, "assigning cancel_id triggers scroll reveal of inline confirmation");
            assert_eq!(focus.current, Some(cancel_id));
            assert!(pending.is_none());
        });

        // Frame 3 & 4: cancelling restores focus to uninst_id without jumping to fav_id.
        pending = Some(uninst_id);
        preferred = Some(fav_id);
        let _ = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, fav_id, Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            super::apply_uninstall_focus(&mut pending, uninst_id, &mut preferred, &mut focus.current);
            focus.item(ui, uninst_id, Rect::from_min_size(pos2(0.0, 1400.0), vec2(260.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            let assigned = focus.end(&[preferred.unwrap()], tab_id);
            assert!(assigned);
            assert_eq!(focus.current, Some(uninst_id));
        });
    }

    #[test]
    fn beta_switch_preview_and_dlc_plan_list_exact_paths_and_sizes() {
        let install_dir = std::path::PathBuf::from("/mnt/sdcard/SteamLibrary/steamapps/common/SampleGame");
        let installed = model::InstalledGame {
            app_id: 100,
            name: "SampleGame".into(),
            library: std::path::PathBuf::from("/mnt/sdcard/SteamLibrary"),
            install_dir: install_dir.clone(),
            size_on_disk: 10_000,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };

        let owned = model::OwnedApp {
            app_id: 100,
            name: "SampleGame".into(),
            branches: vec![
                model::Branch { name: "public".into(), description: String::new(), build_id: 1001, updated: 0, password: false },
                model::Branch { name: "beta".into(), description: "Testing".into(), build_id: 1002, updated: 0, password: false },
                model::Branch { name: "secret".into(), description: String::new(), build_id: 1003, updated: 0, password: true },
            ],
            depots: vec![
                model::DepotInfo {
                    id: 101,
                    manifests: vec![("public".into(), 11, 10_000), ("beta".into(), 12, 12_500)],
                    ..Default::default()
                },
                model::DepotInfo {
                    id: 102,
                    dlc_app: Some(201),
                    manifests: vec![("public".into(), 21, 2_000), ("beta".into(), 22, 2_500)],
                    ..Default::default()
                },
                model::DepotInfo {
                    id: 103,
                    dlc_app: Some(202),
                    manifests: vec![("public".into(), 31, 4_000)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let depots = vec![
            local::manage::InstalledDepot { depot: 101, manifest: 11, size: 10_000, dlc_app: None },
            local::manage::InstalledDepot { depot: 102, manifest: 21, size: 2_000, dlc_app: Some(201) },
        ];

        // Same branch or password-protected branch produces no preview.
        assert!(super::build_beta_switch_preview(100, &owned, "public", 1001, "public", &installed, &depots).is_none());
        assert!(super::build_beta_switch_preview(100, &owned, "public", 1001, "secret", &installed, &depots).is_none());

        let preview = super::build_beta_switch_preview(100, &owned, "public", 1001, "beta", &installed, &depots).unwrap();
        assert_eq!(preview.from_branch, "public");
        assert_eq!(preview.from_build, 1001);
        assert_eq!(preview.to_branch, "beta");
        assert_eq!(preview.to_build, 1002);
        assert_eq!(preview.target_path, install_dir);
        assert_eq!(preview.current_bytes, 12_000);
        assert_eq!(preview.estimated_target_bytes, 15_000);

        // DLC toggle plan lists exact additions, removals, target path, and byte totals.
        let dlcs = vec![(201, "Old Expansion".into()), (202, "New Expansion".into())];
        let enabled: std::collections::BTreeSet<_> = [202].into_iter().collect();
        let disabled: std::collections::BTreeSet<_> = [201].into_iter().collect();
        let plan = super::build_dlc_change_plan(
            100,
            Some(&owned),
            &dlcs,
            &depots,
            &enabled,
            &disabled,
            "public",
            &installed,
        );
        assert!(plan.has_changes());
        assert_eq!(plan.target_path, install_dir);
        assert_eq!(plan.to_install.len(), 1);
        assert_eq!(plan.to_install[0].dlc_id, 202);
        assert_eq!(plan.to_install[0].bytes, 4_000);
        assert_eq!(plan.to_remove.len(), 1);
        assert_eq!(plan.to_remove[0].dlc_id, 201);
        assert_eq!(plan.to_remove[0].bytes, 2_000);
        assert_eq!(plan.add_bytes, 4_000);
        assert_eq!(plan.remove_bytes, 2_000);
    }

    #[test]
    fn cancel_inline_confirm_clears_destructive_flags_and_restores_safe_focus() {
        use super::super::focus::Focus;
        use egui::Id;

        let mut focus = Focus::default();
        let mut state = super::ManageState {
            app_id: Some(70300),
            ..Default::default()
        };
        assert!(!state.cancel_inline_confirm(&mut focus));

        // 1. Uninstall confirm -> clears flag and restores focus to Uninstall CTA.
        state.confirm_uninstall = true;
        assert!(state.cancel_inline_confirm(&mut focus));
        assert!(!state.confirm_uninstall);
        assert_eq!(focus.current, Some(Id::unique(("bp-manage-uninst", 70300u32))));
        assert!(focus.moved);

        // 2. Cleanup plan -> clears plan and restores focus to matching cleanup row.
        state.cleanup_plan = Some(local::manage::CleanupPlan {
            app_id: 70300,
            scope: local::manage::CleanupScope::ShaderCache,
            root: std::path::PathBuf::from("/tmp/shader"),
            targets: Vec::new(),
            preserved_paths: Vec::new(),
            total_files: 0,
            total_bytes: 0,
        });
        assert!(state.cancel_inline_confirm(&mut focus));
        assert!(state.cleanup_plan.is_none());
        assert_eq!(focus.current, Some(Id::unique(("bp-manage-clean-shader", 70300u32))));

        // 3. DLC change plan -> clears plan and restores focus to DLC apply CTA.
        state.dlc_plan = Some(super::DlcChangePlan {
            app_id: 70300,
            target_path: std::path::PathBuf::from("/tmp/game"),
            to_install: Vec::new(),
            to_remove: Vec::new(),
            add_bytes: 0,
            remove_bytes: 0,
        });
        assert!(state.cancel_inline_confirm(&mut focus));
        assert!(state.dlc_plan.is_none());
        assert_eq!(focus.current, Some(Id::unique(("bp-manage-dlc-apply", 70300u32))));

        // 4. Beta switch preview -> clears preview and restores focus to saved trigger.
        let trigger = Id::unique(("bp-manage-beta-trigger", 70300u32));
        state.beta_return_focus = Some(trigger);
        state.beta_preview = Some(super::BetaSwitchPreview {
            app_id: 70300,
            from_branch: "public".into(),
            from_build: 1,
            to_branch: "beta".into(),
            to_build: 2,
            to_description: String::new(),
            target_path: std::path::PathBuf::from("/tmp/game"),
            current_bytes: 100,
            estimated_target_bytes: 120,
        });
        assert!(state.cancel_inline_confirm(&mut focus));
        assert!(state.beta_preview.is_none());
        assert_eq!(focus.current, Some(trigger));
        assert!(!state.cancel_inline_confirm(&mut focus));
    }

    #[test]
    fn property_tabs_and_busy_message_use_non_empty_i18n_labels() {
        let tabs = [
            super::GamePropertyTab::General,
            super::GamePropertyTab::Compatibility,
            super::GamePropertyTab::Updates,
            super::GamePropertyTab::InstalledFiles,
            super::GamePropertyTab::Betas,
        ];
        for tab in tabs {
            assert!(!tab.title().trim().is_empty());
        }
        assert!(!super::busy_message().trim().is_empty());
    }

    #[test]
    fn steam_manage_tabs_suppress_outer_ring_only_in_steam_skin_when_focused() {
        use super::super::focus::{Focus, Place};
        use super::super::steam_skin::SpPalette;
        use super::super::steam_skin_switch::ActiveSkin;
        use egui::{Color32, Id, Rect, pos2, vec2};

        assert_eq!(super::steam_manage_tab_colors(true, false), (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK));
        assert_eq!(super::steam_manage_tab_colors(true, true), (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK));
        assert_eq!(super::steam_manage_tab_colors(false, true), (SpPalette::GREYNEUTRAL_6, SpPalette::HIGH_EMPHASIS));
        assert_eq!(super::steam_manage_tab_colors(false, false), (Color32::TRANSPARENT, SpPalette::GREYNEUTRAL_11));

        let count_ring_shapes = |steam_skin: bool, tab_focused: bool| -> usize {
            let ctx = egui::Context::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(640.0, 200.0));
            let tab_id = Id::unique(("bp-manage-prop-tab", 70300u32, 0usize));
            let other_id = Id::unique(("bp-manage-prop-tab", 70300u32, 1usize));
            let tab_rect = Rect::from_min_size(pos2(16.0, 40.0), vec2(120.0, 40.0));
            let other_rect = Rect::from_min_size(pos2(144.0, 40.0), vec2(120.0, 40.0));
            let mut focus = Focus::default();
            focus.current = Some(if tab_focused { tab_id } else { other_id });
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.begin(ui, None, false);
                    let hit = focus.item(ui, tab_id, tab_rect, screen, Place::Page);
                    super::suppress_manage_tab_ring(&mut focus, steam_skin, hit.focused);
                    focus.item(ui, other_id, other_rect, screen, Place::Page);
                    focus.paint_ring(ui, &ui::Theme::default(), 1.0, 4.0, screen);
                },
            );
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }
}
