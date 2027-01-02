//! Controller-first per-game Manage & Properties page for Big Picture / Steam Deck Game Mode:
//! Favorite, Hide, Verify files, Steam Cloud status & sync/conflicts, In-game overlay,
//! Updates policy, Betas/Versions, DLC toggles, Move install folder, and confirmed Uninstall.

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod progress;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod family_copy;

use super::system::hardware_info;

/// Option keys are the existing preference values; only the caption is shortened.
pub(crate) fn drive_option(path: &std::path::Path, mount: Option<&std::path::Path>, kind: hardware_info::StorageKind,
    locale: hardware_info::DisplayLocale) -> (String, String) {
    let kind_label = kind.label(locale);
    let volume = if matches!(kind, hardware_info::StorageKind::InternalStorage) {
        None
    } else {
        mount.and_then(std::path::Path::file_name)
            .or_else(|| path.strip_prefix("/run/media").ok().and_then(|rest| rest.iter().nth(1)))
            .or_else(|| path.file_name())
            .and_then(|part| part.to_str())
            .filter(|part| !part.trim().is_empty())
    };
    (path.display().to_string(), volume.map_or_else(|| kind_label.to_owned(), |v| format!("{v} · {kind_label}")))
}

/// Add visible ordinals only for colliding captions; keep the preference/command identity intact.
pub(crate) fn disambiguate_drive_labels(options: &mut [(String, String)]) {
    let captions: Vec<_> = options.iter().map(|(_, caption)| caption.clone()).collect();
    for (i, (_, caption)) in options.iter_mut().enumerate() {
        if captions.iter().filter(|other| other.as_str() == caption.as_str()).count() > 1 {
            // Same volume/type can host multiple libraries. Keep the discriminator visible.
            *caption = format!("{} · {caption}", i + 1);
        }
    }
    // An authored volume name can itself start with an ordinal. If the
    // decorated list still collides, give every original caption its own
    // positional discriminator. Keys and ordering remain untouched.
    let mut visible = std::collections::BTreeSet::new();
    if options.iter().any(|(_, caption)| !visible.insert(caption.clone())) {
        for (i, ((_, caption), original)) in options.iter_mut().zip(captions).enumerate() {
            *caption = format!("{} · {original}", i + 1);
        }
    }
}

pub(crate) fn move_drive_labels<'a>(paths: impl Iterator<Item = &'a std::path::Path>) -> Vec<String> {
    let locale = hardware_info::DisplayLocale::current();
    let mut options: Vec<_> = paths.map(|p| drive_option(p, None, hardware_info::classify_storage_kind(p), locale)).collect();
    disambiguate_drive_labels(&mut options);
    options.into_iter().map(|(_, caption)| caption).collect()
}

/// Current source/target captions share the complete inventory order, not
/// the filtered list of possible destinations. A duplicate exact root never
/// masquerades as another named library. No complete path is shown here.
pub(crate) fn inventory_drive_caption(roots: &[PathBuf], source: &std::path::Path) -> Option<String> {
    let mut positions = roots.iter().enumerate().filter(|(_,root)|root.as_path()==source);
    let (index,_) = positions.next()?;
    if positions.next().is_some() { return None; }
    let locale = hardware_info::DisplayLocale::current();
    let label = |path: &std::path::Path| drive_option(path,None,hardware_info::classify_storage_kind(path),locale).1;
    let caption=label(source);
    if caption.trim().is_empty(){return None;}
    if roots.iter().any(|root|root.as_path()!=source && label(root)==caption) {
        Some(format!("{}/{} · {caption}",index+1,roots.len()))
    }else{Some(caption)}
}

/// Retained missing destinations are still visible after removal. Append
/// those absent roots after the current inventory; never replace an ordinal
/// with a name, choose a volume, or change any target request.
pub(crate) fn inventory_move_drive_labels(
    roots: &[PathBuf], source: &std::path::Path, targets: &[PathBuf],
) -> Vec<String> {
    let mut all=roots.to_vec();
    for path in std::iter::once(source).chain(targets.iter().map(PathBuf::as_path)) {
        if !all.iter().any(|p|p.as_path()==path){all.push(path.to_owned());}
    }
    targets.iter().map(|path|inventory_drive_caption(&all,path)
        .unwrap_or_else(||t!("Unknown").to_owned())).collect()
}

pub(crate) fn move_row_metrics(steam: bool, s: f32) -> (f32, f32) {
    if steam {
        ((50.0 * s).max(paint::MIN_HIT_TARGET_PX), (4.0 * s).max(4.0))
    } else {
        ((58.0 * s).max(paint::MIN_HIT_TARGET_PX), (8.0 * s).max(6.0))
    }
}


#[cfg(test)]
mod w39a_installed_files {
    use super::*;
    #[test]
    fn w52_move_captions_keep_full_inventory_source_and_filtered_same_name_target() {
        let a=PathBuf::from("/run/media/fixture/EG8Y7/First");
        let b=PathBuf::from("/run/media/fixture/EG8Y7/Second");
        let main=PathBuf::from("/fixture/internal");
        let roots=vec![main.clone(),a.clone(),b.clone()];
        let source=inventory_drive_caption(&roots,&a).unwrap();
        let target=inventory_move_drive_labels(&roots,&a,std::slice::from_ref(&b));
        assert!(source.starts_with("2/3 · ") && target[0].starts_with("3/3 · "));
        assert_eq!(target[0],inventory_drive_caption(&roots,&b).unwrap());
        assert!(!source.contains("/run/media/")&&!target[0].contains("/run/media/"));
        let retained=inventory_move_drive_labels(&[main,a.clone()],&a,std::slice::from_ref(&b));
        assert!(retained[0].starts_with("3/3 · "));
        assert!(inventory_drive_caption(&[a.clone(),a.clone()],&a).is_none());
        assert_ne!(source,target[0]);
    }

    #[test]
    fn move_captions_use_volume_not_path_and_disambiguate_without_changing_identity() {
        let dirs = ["/var/home/armada/.local/share/Steam", "/run/media/armada/EG8Y7/SteamLibrary",
            "/run/media/armada/EG8Y7/SecondLibrary"];
        for locale in [hardware_info::DisplayLocale::En, hardware_info::DisplayLocale::ZhCn] {
            let mut options = dirs.map(|dir| {
                let p = std::path::Path::new(dir);
                drive_option(p, None, hardware_info::classify_storage_kind(p), locale)
            });
            disambiguate_drive_labels(&mut options);
            assert_eq!(options[0].1, hardware_info::StorageKind::InternalStorage.label(locale));
            let media = hardware_info::StorageKind::MicroSd.label(locale);
            assert_eq!(options[1].1, format!("2 \u{b7} EG8Y7 \u{b7} {media}"));
            assert_eq!(options[2].1, format!("3 \u{b7} EG8Y7 \u{b7} {media}"));
            for ((key, caption), dir) in options.iter().zip(dirs) {
                assert_eq!(key, dir);
                assert!(!caption.contains('/') && !caption.contains("SteamLibrary"));
            }
        }
        let captions = move_drive_labels(dirs.iter().map(std::path::Path::new));
        assert_eq!(captions.len(), dirs.len());
        assert_ne!(captions[1], captions[2]);
    }


    #[test]
    fn m54y_generated_ordinals_cannot_collide_with_another_volume_name() {
        let long_name = "同名储存装置非常长的游戏资料标签";
        let roots = [
            PathBuf::from(format!("/run/media/fixture/{long_name}/Library")),
            PathBuf::from(format!("/run/media/other/{long_name}/Library")),
            PathBuf::from(format!("/run/media/third/2 · {long_name}/Library")),
        ];
        for locale in [hardware_info::DisplayLocale::En, hardware_info::DisplayLocale::ZhCn] {
            let mut options = roots.iter().map(|p| drive_option(p, None,
                hardware_info::classify_storage_kind(p), locale)).collect::<Vec<_>>();
            let original = options.clone();
            assert_eq!(original[0].1, original[1].1);
            assert_eq!(original[2].1, format!("2 · {}", original[1].1));
            disambiguate_drive_labels(&mut options);
            let unique = options.iter().map(|(_, caption)| caption).collect::<std::collections::BTreeSet<_>>();
            assert_eq!(unique.len(), roots.len(), "a generated ordinal must not create a new ambiguous row");
            for (i, ((key, caption), (old_key, old_caption))) in options.iter().zip(&original).enumerate() {
                assert_eq!(key, old_key, "decoration must not retarget a preference or action");
                assert_eq!(caption, &format!("{} · {old_caption}", i + 1));
                assert!(caption.contains(long_name) && !caption.contains("/run/media/"));
            }
        }
        let source = inventory_drive_caption(&roots, &roots[0]).unwrap();
        let targets = inventory_move_drive_labels(&roots, &roots[0], &roots[1..]);
        assert!(source.starts_with("1/3 · ") && targets[0].starts_with("2/3 · "));
        assert_ne!(source, targets[0]); assert_ne!(targets[0], targets[1]);
        let reordered = vec![roots[2].clone(), roots[1].clone()];
        assert!(inventory_drive_caption(&reordered, &roots[0]).is_none());
        assert!(inventory_drive_caption(&[roots[0].clone(), roots[0].clone()], &roots[0]).is_none());
        let retained = inventory_move_drive_labels(&reordered, &roots[1], std::slice::from_ref(&roots[0]));
        assert!(retained[0].starts_with("3/3 · "));
    }

    #[test]
    fn healthy_report_and_move_row_leave_uninstall_fully_revealable() {
        let verify_report = Some((283usize, 283usize, true));
        for s in [0.8_f32, 1.0, 1.5] {
            let h = paint::row_height(super::super::steam_skin::SpMetrics::FIELD_ROW_HEIGHT, s);
            let (move_h, gap) = move_row_metrics(true, s);
            assert!(move_h >= paint::MIN_HIT_TARGET_PX);
            let top = 76.0 * s;
            // Size, location, optional receipt, browse, verify; move; two cleanup rows.
            let before_move = 4 + usize::from(verify_report.is_some());
            let y = top + before_move as f32 * h + move_h + gap + 2.0 * h + 10.0 * s;
            let bottom = y + h;
            let tail = action_tail(s);
            let mut scroll = Scroller::default();
            for viewport in [624.0_f32, 384.0] {
                scroll.reveal(y, bottom, viewport, tail);
                scroll.clamp(bottom + tail, viewport);
                assert!(y - scroll.target >= 0.0);
                assert!(bottom - scroll.target <= viewport + 0.001);
            }
        }
    }
}

use super::focus::{Focus, Place, Scroller};
use super::nav_sound::{self, Cue};
use super::paint::{self, Kind};
use super::screens::{button, compact_row, heading, with_library};
use super::steam_ui::game_menus::GamePropertiesTab;
use super::{BigPicture, Frame, Page};
use client::Command;
use egui::{Align2, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use ui::{icons, widgets as w};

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

pub(crate) fn build_beta_switch_preview(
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

use crate::builtin::library::{DlcDraftScope,DlcDraft,DlcReviewError,FrozenDlcReview};

pub(crate) fn sync_dlc_draft(bp:&mut BigPicture,f:&Frame,id:AppId,installed:Option<&model::InstalledGame>,
    snap:&crate::builtin::library::GameManageSnapshot,native:bool,frame:u64) {
    let scope=DlcDraftScope{owner:f.app.state.steam_id,epoch:f.app.state.launch_epoch,app:id,visit:bp.page_since.to_bits(),native,
        source:installed.map(|g|(g.library.clone(),g.install_dir.clone(),g.size_on_disk,g.last_updated))};
    if scope.owner==0||scope.app==0||f.app.demo {
        bp.manage.clear_dlc_draft();return;
    }
    if !bp.manage.dlc_draft.as_ref().is_some_and(|d|d.matches(&scope,snap,frame)) {
        bp.manage.clear_dlc_draft();
        bp.manage.dlc_draft=Some(DlcDraft{scope,last_frame:frame,
            baseline_enabled:snap.enabled_dlc.clone(),baseline_disabled:snap.disabled_dlc.clone(),
            enabled:snap.enabled_dlc.clone(),disabled:snap.disabled_dlc.clone(),branch:snap.branch.clone(),language:snap.language.clone()});
    }
    if let Some(d)=bp.manage.dlc_draft.as_mut(){d.last_frame=frame;}
}
pub(crate) fn toggle_dlc_draft(bp:&mut BigPicture,dlc:AppId,enable:bool){
    bp.manage.dlc_plan=None;bp.manage.frozen_dlc=None;
    if let Some(d)=bp.manage.dlc_draft.as_mut(){d.set(dlc,enable);}
}
pub(crate) fn review_dlc(bp:&mut BigPicture,f:&mut Frame,id:AppId,g:&model::InstalledGame,
    owned:Option<&model::OwnedApp>,dlcs:&[(AppId,String)],snap:&crate::builtin::library::GameManageSnapshot) -> DlcChangePlan {
    let draft=bp.manage.dlc_draft.clone();
    let (enabled,disabled)=draft.as_ref().map(|d|(&d.enabled,&d.disabled)).unwrap_or((&snap.enabled_dlc,&snap.disabled_dlc));
    let branch=crate::builtin::library::display_branch(&snap.branch,&bp.manage.installed_build.1);
    let mut preview=build_dlc_change_plan(id,owned,dlcs,&bp.manage.installed_depots,enabled,disabled,branch,g);
    let reviewed=draft.as_ref().and_then(|d|with_library(f.app,f.actions,|lib,cx|lib.freeze_dlc_review(cx,d,g)));
    bp.manage.frozen_dlc=match reviewed {
        Some(Ok(frozen))=>Some(frozen),
        Some(Err(DlcReviewError::Ineligible(id)))=>{
            let name=dlcs.iter().find(|(dlc,_)| *dlc==id).map(|(_,name)|name.clone())
                .unwrap_or_else(||format!("{} {}",t!("DLC"),id));
            notify_locked(bp,f,&format!("{name}: {}",t!("The reviewed content is unavailable. Return to the game and try again.")));
            None
        }
        _=>None,
    };
    if let Some(frozen)=bp.manage.frozen_dlc.as_ref(){
        // Review counts and byte sums come from exactly the chosen manifests,
        // not all platform/language variants listed in app metadata.
        let delta=|from:&[(u32,u64,u64,Option<AppId>)],against:&[(u32,u64,u64,Option<AppId>)]|{
            dlcs.iter().filter_map(|(dlc,name)|{
                let bytes=from.iter().filter(|d|d.3==Some(*dlc)&&!against.iter().any(|x|(x.0,x.1)==(d.0,d.1)))
                    .map(|d|d.2).collect::<Vec<_>>();
                (!bytes.is_empty()).then(||DlcPlanItem{dlc_id:*dlc,name:name.clone(),bytes:bytes.into_iter().fold(0u64,u64::saturating_add)})
            }).collect::<Vec<_>>()
        };
        preview.to_install=delta(&frozen.target_depots,&frozen.installed_depots);
        preview.to_remove=delta(&frozen.installed_depots,&frozen.target_depots);
        preview.add_bytes=preview.to_install.iter().fold(0u64,|sum,d|sum.saturating_add(d.bytes));
        preview.remove_bytes=preview.to_remove.iter().fold(0u64,|sum,d|sum.saturating_add(d.bytes));
    } else {
        // An ineligible mixed draft has no partially actionable preview.
        preview.to_install.clear();
        preview.to_remove.clear();
        preview.add_bytes=0;
        preview.remove_bytes=0;
    }
    preview
}

pub(crate) fn dlc_review_failed_note() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Could not verify the DLC list. Nothing was queued.",
        i18n::Lang::SimplifiedChinese => "无法核验 DLC 清单，未提交任何下载。",
        i18n::Lang::Russian => "Не удалось проверить список DLC. Загрузки не поставлены в очередь.",
        i18n::Lang::French => "Impossible de vérifier la liste des DLC. Aucun téléchargement n’a été mis en file d’attente.",
        i18n::Lang::Spanish => "No se pudo verificar la lista de DLC. No se puso ninguna descarga en cola.",
    }
}

pub(crate) fn dlc_preference_only_note(count:usize) -> String {
    let label=match i18n::language() {
        i18n::Lang::English => "Preference only (no file changes)",
        i18n::Lang::SimplifiedChinese => "仅改偏好（不改文件）",
        i18n::Lang::Russian => "Только настройки (без изменения файлов)",
        i18n::Lang::French => "Préférences uniquement (sans modifier les fichiers)",
        i18n::Lang::Spanish => "Solo preferencias (sin cambiar archivos)",
    };
    format!("{label}: {count}")
}

pub(crate) fn confirm_frozen_dlc(bp:&mut BigPicture,f:&mut Frame,g:&model::InstalledGame) -> bool {
    let Some(frozen)=bp.manage.frozen_dlc.clone() else {
        notify_locked(bp,f,t!("The reviewed content is unavailable. Return to the game and try again."));return false;
    };
    let live=bp.manage.dlc_draft.as_ref().is_some_and(|d| d.scope==frozen.draft.scope
        &&d.enabled==frozen.draft.enabled&&d.disabled==frozen.draft.disabled)
        &&frozen.draft.scope.owner==f.app.state.steam_id&&frozen.draft.scope.epoch==f.app.state.launch_epoch
        &&frozen.draft.scope.visit==bp.page_since.to_bits()&&frozen.draft.scope.matches_game(g);
    if !live {bp.manage.clear_dlc_draft();notify_locked(bp,f,t!("The game or its installation has changed. Return to the game and try again."));return false;}
    let client=f.app.client.clone();
    let result=with_library(f.app,f.actions,|lib,cx|lib.submit_frozen_dlc(cx,&client,&frozen,g));
    // Transport enqueue is not admission. A stale/rejected review is disarmed,
    // but the current visit's draft remains available for correction.
    if result!=Some(true) { bp.manage.frozen_dlc=None; }
    result==Some(true)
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
pub(crate) fn build_dlc_change_plan(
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

pub(crate) struct LaunchEdit {
    pub(crate) app: AppId,
    owner: model::SteamId,
    pub(crate) text: String,
    original: String,
    login_epoch: Option<u64>,
    saved: Option<crate::builtin::library::LaunchOptionsSnapshot>,
}

impl LaunchEdit {
    pub(crate) fn new(app: AppId, owner: model::SteamId, text: String) -> Self {
        Self { app, owner, original: text.clone(), text, login_epoch: None, saved: None }
    }

    pub(super) fn submitted(self, owner: model::SteamId, app: AppId) -> Option<String> {
        (self.owner == owner && self.app == app && self.text != self.original).then_some(self.text)
    }

    pub(super) fn owns(&self, owner: model::SteamId, app: AppId, epoch: u64) -> bool {
        owner != 0 && self.owner == owner && self.app == app
            && self.login_epoch.is_none_or(|opened| opened == epoch)
    }

    pub(super) fn needs_snapshot(&self) -> bool { self.login_epoch.is_none() }

    // Both Properties renderers use new(); the real frame immediately seals
    // that opening with the cached revision. A failed acquisition is not
    // retried/rebased on a later frame, even if the text happens to match.
    pub(super) fn seal(&mut self, owner: model::SteamId, app: AppId, epoch: u64,
        saved: Option<crate::builtin::library::LaunchOptionsSnapshot>) {
        if self.needs_snapshot() && self.owns(owner, app, epoch) {
            self.login_epoch = Some(epoch);
            self.saved = saved.filter(|snapshot| snapshot.text == self.original);
        }
    }

    pub(super) fn exact_submission(&self, owner: model::SteamId, app: AppId, epoch: u64)
        -> Option<(&crate::builtin::library::LaunchOptionsSnapshot, &str)> {
        if !self.owns(owner, app, epoch) || self.login_epoch != Some(epoch) { return None; }
        Some((self.saved.as_ref()?, &self.text))
    }

    pub(super) fn unchanged(&self, owner: model::SteamId, app: AppId, epoch: u64) -> bool {
        self.owns(owner, app, epoch) && self.login_epoch == Some(epoch) && self.text == self.original
    }
}

#[cfg(test)]
mod launch_tests {
    use super::LaunchEdit;

    #[test]
    fn launch_draft_is_bound_to_owner_and_title() {
        let draft = || { let mut d = LaunchEdit::new(100, 7, String::new()); d.text = "-novid".into(); d };
        assert_eq!(draft().submitted(7, 100).as_deref(), Some("-novid"));
        assert_eq!(draft().submitted(7, 200), None);
        assert_eq!(draft().submitted(8, 100), None);
    }

    #[test]
    fn w30_launch_draft_failed_snapshot_never_rebinds_or_crosses_login() {
        let mut draft = LaunchEdit::new(100, 7, "old".into());
        assert!(draft.needs_snapshot());
        draft.seal(7, 100, 45, None);
        assert!(!draft.needs_snapshot());
        draft.text = "new".into();
        assert!(draft.exact_submission(7, 100, 45).is_none());
        assert!(!draft.owns(7, 100, 46));
        assert!(!draft.owns(8, 100, 45));
        assert!(!draft.unchanged(7, 100, 45));
        assert_eq!(draft.text, "new"); // failed save retains user's text
    }
}

// The controller has no private-code flow. A hidden duplicate still makes
// a branch name ambiguous. Preserve the original display order.
pub(crate) fn version_rows<'a>(branches: &'a [model::Branch], installed: &str, chosen: &str) -> Vec<&'a model::Branch> {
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

pub(crate) fn switch_id(id: AppId, installed: &(u64, String), chosen: &str, rows: &[&model::Branch]) -> Option<Id> {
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

/// One-shot handoff from the Gear menu across opening and initializing a
/// Properties visit. This authorizes rendering a review, never uninstalling.
#[derive(PartialEq, Eq)]
pub(crate) struct GearUninstallRequest {
    owner: model::SteamId,
    pub(crate) app_id: AppId,
    library: PathBuf,
    install_dir: PathBuf,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    volume: Option<local::odin_storage::LibraryId>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn consume_disclosed<T>(slot: &mut Option<T>, eligible: impl FnOnce(&T) -> bool,
    revoke: impl FnOnce(&T)) -> Option<T> {
    let original = slot.take()?;
    if eligible(&original) { Some(original) } else { revoke(&original); None }
}
#[cfg(test)]
#[test]
fn w33_uninstall_confirm_consumes_or_revokes_only_the_displayed_grant() {
    // Same AppID/path across account/login/volume changes; no file or real job.
    let original = (7u64,1u64,91u32,"library/game","A");
    let mut denied = 0;
    let mut pending: Option<(u64, u64, u32, &str, &str)> = None;
    assert!(consume_disclosed(&mut pending, |v| *v == original, |_| denied+=1).is_none());
    for current in [(8,1,91,"library/game","A"),(7,2,91,"library/game","A"),
            (7,1,91,"library/game","B")] {
        let mut shown = Some(original);
        assert!(consume_disclosed(&mut shown, |v| *v == current, |_| denied+=1).is_none());
        assert!(consume_disclosed(&mut shown, |v| *v == original, |_| denied+=1).is_none());
    }
    let mut shown = Some(original);
    assert_eq!(consume_disclosed(&mut shown, |v| *v == original, |_| denied+=1),Some(original));
    assert!(shown.is_none());
    assert_eq!(denied,3);
}

impl GearUninstallRequest {
    fn still_this_copy(&self, owner: model::SteamId, game: &model::InstalledGame) -> bool {
        if self.owner != owner || self.app_id != game.app_id || self.library != game.library
            || self.install_dir != game.install_dir {return false;}
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // An unavailable discovery receipt is never a matching volume.
            self.volume.as_ref().is_some_and(|id| local::odin_storage::scanned_library(&self.library).as_ref() == Ok(id))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { true }
    }
    pub(crate) fn for_copy(owner: model::SteamId, game: &model::InstalledGame) -> Self {
        Self {
            owner,
            app_id: game.app_id,
            library: game.library.clone(),
            install_dir: game.install_dir.clone(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            volume: local::odin_storage::scanned_library(&game.library).ok(),
        }
    }
}

const MANUAL_CLOUD_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManualCloudPhase {
    Requested,
    Observed(u64, u64), // actor turn, monotonic read
    CopyUpdated(u64),
    CopyReadUnverified(u64), // exact terminal read, but not a positive verification
    Unverified,
}

struct ManualCloudSync {
    after: u64,
    sent: Instant,
    phase: ManualCloudPhase,
}

impl ManualCloudSync {
    fn observe(&mut self, now: Instant, interrupted: bool, busy: bool,
        pending: Option<(u64, u64)>, terminal: Option<(u64, u64)>,
    ) {
        use ManualCloudPhase::*;
        if let CopyUpdated(read) | CopyReadUnverified(read) = self.phase {
            if interrupted || busy || terminal.is_none_or(|(_, current)| current != read) {
                self.phase = Unverified;
            }
            return;
        }
        if self.phase == Unverified { return; }
        if interrupted || now.saturating_duration_since(self.sent) >= MANUAL_CLOUD_WINDOW {
            self.phase = Unverified;
            return;
        }
        match self.phase {
            Requested if busy => {
                if let Some((turn, read)) = pending.filter(|&(_, read)| read > self.after) {
                    self.phase = Observed(turn, read);
                }
            }
            Observed(turn, read) if busy => {
                if pending.is_some_and(|next| next != (turn, read)) {
                    self.phase = Unverified;
                }
            }
            Observed(turn, read) => {
                self.phase = if terminal == Some((turn, read)) { CopyUpdated(read) } else { Unverified };
            }
            // With no witnessed begin, even newer same-copy data isn't this turn.
            Requested if terminal.is_some() => self.phase = Unverified,
            _ => {}
        }
    }

    // The exact terminal read is still available for error/conflict readout.
    // It must not, however, become positive verification merely because it
    // was paired with a begin. Once unverified, a later repaint cannot promote it.
    fn qualify_terminal(&mut self, report: Option<&model::CloudReport>) {
        if let ManualCloudPhase::CopyUpdated(read) = self.phase
            && !report.is_some_and(cloud_copy_verified)
        {
            self.phase = ManualCloudPhase::CopyReadUnverified(read);
        }
    }
}

fn cloud_copy_verified(report: &model::CloudReport) -> bool {
    report.errors.is_empty() && !report.review_changed && report.conflicts.is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropertiesCloudActivity {
    Idle,
    AppSyncing,
    ManualRequested,
    CopyUpdated,
    ManualUnverified,
}

impl PropertiesCloudActivity {
    pub(crate) fn locks_actions(self) -> bool {
        matches!(self, Self::AppSyncing | Self::ManualRequested)
    }

    pub(crate) fn message(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::AppSyncing => Some(t!("This game is syncing with Steam Cloud. The selected copy is not yet verified.")),
            Self::ManualRequested => Some(t!("Steam Cloud sync requested. Waiting to verify the selected copy…")),
            Self::CopyUpdated => Some(t!("Cloud files verified for this copy. Manual sync completion is unconfirmed.")),
            Self::ManualUnverified => Some(t!("Could not confirm the requested sync. Refresh cloud files to check.")),
        }
    }
}

/// Shared scoped Cloud read gate for both Properties layouts. A new visit
/// or physical target forgets only this view's request, not the account cache.
#[derive(Default)]
pub(crate) struct PropertiesCloudRead {
    source: Option<client::CloudReportSource>,
    visit: u64,
    entered_frame: u64,
    attempted: bool,
    busy_retry_used: bool,
    request: Option<(u64, Instant)>,
    // The containing selection drops this intent on either source or visit change.
    manual_sync: Option<ManualCloudSync>,
    send_failed: bool,
}

impl PropertiesCloudRead {
    pub(crate) fn select(&mut self, source: Option<client::CloudReportSource>, visit: u64, frame: u64) {
        if self.source != source || self.visit != visit {
            *self = Self { source, visit, entered_frame: frame, ..Self::default() };
        }
    }

    pub(crate) fn ready(&self, frame: u64) -> bool {
        self.source.is_some() && frame > self.entered_frame
    }

    pub(crate) fn source(&self) -> Option<&client::CloudReportSource> { self.source.as_ref() }
    pub(crate) fn touch_scope(&self, enabled: bool, read: Option<u64>) -> Option<(u64, Option<u64>)> {
        enabled.then_some((self.entered_frame, read))
    }

    pub(crate) fn waiting_for_busy_retry(&self, state: &client::State) -> bool {
        !self.busy_retry_used && self.source().zip(self.request).is_some_and(|(source, (req, _))|
            state.cloud_check_busy(source, req))
    }

    pub(crate) fn start(&mut self, client: &client::Client, state: &client::State, frame: u64, automatic: bool) -> bool {
        if !self.ready(frame) || (automatic && self.manual_sync.is_some()) { return false; }
        if automatic && self.attempted {
            // The busy bit is a rejection before I/O, not a failed scan.
            // Guard against an acknowledgement racing the old busy view.
            if !self.waiting_for_busy_retry(state) || self.request.is_none_or(|(_, sent)|
                sent.elapsed() < Duration::from_millis(250)) { return false; }
            self.busy_retry_used = true;
        } else if !automatic {
            self.busy_retry_used = true; // manual retry is never replayed automatically
        }
        let Some(source) = self.source.clone() else { return false; };
        self.attempted = true;
        self.manual_sync = None;
        self.request = client.try_check_cloud_copy(source).map(|request| (request, Instant::now()));
        self.send_failed = self.request.is_none();
        self.request.is_some()
    }

    pub(crate) fn report<'a>(&self, state: &'a client::State) -> Option<(u64, &'a model::CloudReport)> {
        let source = self.source()?;
        let read = if let Some(manual) = &self.manual_sync {
            match manual.phase {
                ManualCloudPhase::CopyUpdated(read) | ManualCloudPhase::CopyReadUnverified(read) => read,
                _ => return None,
            }
        } else {
            self.request.and_then(|(request, _)| state.cloud_read_for_request(source, request))?
        };
        Some((read, state.cloud_report_for(source, read)?))
    }

    pub(crate) fn waiting(&self, state: &client::State) -> bool {
        self.source().zip(self.request).is_some_and(|(source, (request, started))|
            self.report(state).is_none() && !state.cloud_check_rejected(source, request)
                && started.elapsed() < Duration::from_secs(10))
    }

    pub(crate) fn failed_request(&self, state: &client::State) -> bool {
        self.send_failed || (!self.waiting_for_busy_retry(state) && self.request.is_some() && self.report(state).is_none()
            && !self.waiting(state) && self.source().is_some_and(|source|
                !state.cloud_syncing.contains(&source.app_id())))
    }

    pub(crate) fn request_manual_sync(
        &mut self, client: &client::Client, state: &client::State, frame: u64,
    ) -> bool {
        let Some(source) = self.source() else { return false; };
        let app_id = source.app_id();
        let request_in_flight = self.manual_sync.as_ref().is_some_and(|manual|
            matches!(manual.phase, ManualCloudPhase::Requested | ManualCloudPhase::Observed(_, _)));
        if !self.ready(frame) || request_in_flight || state.cloud_syncing.contains(&app_id)
            || state.launching == Some(app_id) || state.playing == Some(app_id) || !source.still_current()
            || client::CloudReportSource::capture(state.steam_id, state.launch_epoch, app_id, source.install_dir())
                .as_ref() != Some(source)
        {
            return false;
        }
        let install_dir = source.install_dir().to_owned();
        let after = state.cloud_readout_stamp(app_id).map_or(0, |stamp| stamp.quota_read)
            .max(state.cloud_last_source_read(source).unwrap_or(0));
        self.manual_sync = Some(ManualCloudSync {
            after, sent: Instant::now(), phase: ManualCloudPhase::Requested,
        });
        self.request = None;
        self.send_failed = false;
        client.send(Command::CloudSync {
            app_id, install_dir, mode: client::cloud::Mode::Sync,
            keep_local: vec![], keep_cloud: vec![], then_launch: None,
        });
        true
    }

    pub(crate) fn activity(
        &mut self, state: &client::State, app: AppId, live: bool, interrupted: bool,
    ) -> PropertiesCloudActivity {
        use PropertiesCloudActivity::*;
        if !live { return Idle; }
        let busy = state.cloud_syncing.contains(&app);
        let phase = self.source.as_ref().zip(self.manual_sync.as_mut()).map(|(source, manual)| {
            let pending = state.cloud_pending_readout_stamp(app)
                .filter(|stamp| stamp.quota_read != 0)
                .map(|stamp| (stamp.turn, stamp.quota_read));
            // CloudSync does not echo a request ID. A pinned terminal read can
            // establish copy freshness, never which caller originated the turn.
            let terminal = state.cloud_unrequested_read_after(source, manual.after)
                .zip(state.cloud_readout_stamp(app)).map(|(read, stamp)| (stamp.turn, read));
            manual.observe(
                Instant::now(), interrupted || app != source.app_id(), busy, pending, terminal,
            );
            if let ManualCloudPhase::CopyUpdated(read) = manual.phase {
                let applied = crate::builtin::library::Library::current_cloud_property_report(
                    state, app, state.cloud_report_for(source, read),
                );
                manual.qualify_terminal(applied);
            }
            manual.phase
        });
        if busy { return AppSyncing; }
        match phase {
            Some(ManualCloudPhase::Requested | ManualCloudPhase::Observed(_, _)) => ManualRequested,
            Some(ManualCloudPhase::CopyUpdated(_)) => CopyUpdated,
            Some(ManualCloudPhase::CopyReadUnverified(_) | ManualCloudPhase::Unverified) => ManualUnverified,
            None => Idle,
        }
    }
}

/// Capacity text is display-only and requires the caller's current applied
/// report. A missing/zero quota is unknown, never an invented account limit.
fn cloud_display_summary(report: Option<&model::CloudReport>, wall_now: u64) -> String {
    let Some(r) = report.filter(|r| cloud_copy_verified(r)) else {
        return t!("Not verified").to_string();
    };
    let summary = crate::builtin::library::Library::cloud_property_summary(r, wall_now);
    if r.uploaded == 0 && r.downloaded == 0 && r.quota_bytes > 0 {
        format!("{} / {} · {summary}", ui::bytes(r.cloud_bytes), ui::bytes(r.quota_bytes))
    } else {
        summary
    }
}

#[cfg(test)]
mod w27_manual_cloud_tests {
    use super::*;

    fn requested(at: Instant) -> ManualCloudSync {
        ManualCloudSync { sent: at, after: 40, phase: ManualCloudPhase::Requested }
    }

    #[test]
    fn requested_cloud_turn_requires_a_new_begin_and_exact_copy_terminal() {
        use ManualCloudPhase::*;
        let now = Instant::now();
        let mut request = requested(now);
        request.observe(now, false, true, Some((2, 40)), None);
        assert_eq!(request.phase, Requested, "previous read cannot arm this request");
        request.observe(now, false, true, Some((3, 42)), None);
        assert_eq!(request.phase, Observed(3, 42));
        request.observe(now, false, false, None, Some((3, 42)));
        assert_eq!(request.phase, CopyUpdated(42));
        assert!(!PropertiesCloudActivity::CopyUpdated.locks_actions());
        request.observe(now, false, false, None, Some((4, 43)));
        assert_eq!(request.phase, Unverified, "later report must not take ownership of this click");
    }

    #[test]
    fn foreign_unwitnessed_interrupted_expired_or_replaced_turn_never_confirms() {
        use ManualCloudPhase::*;
        let now = Instant::now();
        let mut too_fast = requested(now);
        too_fast.observe(now, false, false, None, Some((3, 42)));
        assert_eq!(too_fast.phase, Unverified);
        for terminal in [None, Some((4, 42)), Some((3, 43))] {
            let mut other = requested(now);
            other.observe(now, false, true, Some((3, 42)), None);
            other.observe(now, false, false, None, terminal);
            assert_eq!(other.phase, Unverified);
        }
        let mut replaced = requested(now);
        replaced.observe(now, false, true, Some((3, 42)), None);
        replaced.observe(now, false, true, Some((4, 43)), None);
        replaced.observe(now, false, false, None, Some((4, 43)));
        assert_eq!(replaced.phase, Unverified);
        for (at, interrupted) in [(now, true), (now + MANUAL_CLOUD_WINDOW, false)] {
            let mut stale = requested(now);
            stale.observe(now, false, true, Some((3, 42)), None);
            stale.observe(at, interrupted, false, None, Some((3, 42)));
            assert_eq!(stale.phase, Unverified);
        }
    }

    #[test]
    fn w52_cloud_exact_failed_or_unconfirmed_terminal_read_never_becomes_verified_copy() {
        use ManualCloudPhase::*;
        let now = Instant::now();
        let good = model::CloudReport { app_id: 41, finished: 100, ..Default::default() };
        let failed = model::CloudReport {
            app_id: 41, errors: vec![("fixture".into(), "synthetic failed read".into())],
            ..good.clone()
        };
        let changed = model::CloudReport { review_changed: true, ..good.clone() };
        let conflict = model::CloudReport {
            conflicts: vec![model::CloudConflict { name: "fixture".into(), ..Default::default() }],
            ..good.clone()
        };
        for report in [None, Some(&failed), Some(&changed), Some(&conflict)] {
            let mut manual = requested(now);
            manual.observe(now, false, true, Some((3,42)), None);
            manual.observe(now, false, false, None, Some((3,42)));
            assert_eq!(manual.phase, CopyUpdated(42));
            manual.qualify_terminal(report);
            assert_eq!(manual.phase, CopyReadUnverified(42), "keep terminal identity, not a success claim");
            manual.qualify_terminal(Some(&good));
            assert_eq!(manual.phase, CopyReadUnverified(42), "a later repaint cannot promote the failed read");
            manual.observe(now, false, false, None, Some((4,43)));
            assert_eq!(manual.phase, Unverified, "new same-app read cannot replace the old intent");
        }
        let mut manual = requested(now);
        manual.observe(now, false, true, Some((3,42)), None);
        manual.observe(now, false, false, None, Some((3,42)));
        manual.qualify_terminal(Some(&good));
        assert_eq!(manual.phase, CopyUpdated(42));
    }

    #[test]
    fn w52_cloud_copy_quota_display_requires_current_success_and_never_invents_zero_limit() {
        let report = model::CloudReport { app_id: 41, finished: 0, cloud_files: 2,
            cloud_bytes: 1024, quota_bytes: 0, ..Default::default() };
        assert_eq!(cloud_display_summary(None, 100), t!("Not verified"));
        let expected = crate::builtin::library::Library::cloud_property_summary(&report, 100);
        assert_eq!(cloud_display_summary(Some(&report), 100), expected, "missing quota is not zero capacity");
        let actual = model::CloudReport { quota_bytes: 4096, ..report.clone() };
        assert_eq!(cloud_display_summary(Some(&actual), 100),
            format!("{} / {} · {}", ui::bytes(1024), ui::bytes(4096), expected));
        let failed = model::CloudReport { quota_bytes: 4096, errors: vec![("fixture".into(), "synthetic failed read".into())], ..report.clone() };
        assert_eq!(cloud_display_summary(Some(&failed), 100), t!("Not verified"));
        let moved = model::CloudReport { quota_bytes: 8192, app_id: 73, ..report };
        // The current caller chooses this exact applied report, not a saved quota
        // string from the previous app or visit.
        let next = crate::builtin::library::Library::cloud_property_summary(&moved, 100);
        assert_eq!(cloud_display_summary(Some(&moved), 100),
            format!("{} / {} · {}", ui::bytes(1024), ui::bytes(8192), next));
        assert_eq!(cloud_display_summary(None, 100), t!("Not verified"));
    }

    #[test]
    fn app_only_busy_locks_without_claiming_the_copy_in_both_readouts() {
        let mut state = client::State::default();
        state.cloud_syncing.insert(42);
        let mut selection = PropertiesCloudRead::default();
        let activity = selection.activity(&state, 42, true, false);
        assert!(activity == PropertiesCloudActivity::AppSyncing && activity.locks_actions());
        assert!(activity.message().is_some());
        assert!(selection.report(&state).is_none());
        assert!(!selection.activity(&state, 41, true, false).locks_actions());
        assert!(!selection.activity(&state, 42, false, false).locks_actions());

        selection.select(None, 20, 100);
        selection.manual_sync = Some(requested(Instant::now()));
        selection.select(None, 21, 101);
        assert!(selection.manual_sync.is_none(), "returning on a new visit cannot adopt old intent");
    }
}

pub(crate) fn cloud_properties_row_id(tag: &'static str, app: AppId, scope: Option<(u64, Option<u64>)>) -> Id {
    // Changing copy invalidates a held pointer; changing its report also
    // invalidates a finger already down on the old Review action.
    if let Some((frame, read)) = scope {
        let review = if tag == "bp-manage-cloud-review" { read } else { None };
        Id::unique((tag, app, frame, review))
    } else {
        Id::unique((tag, app))
    }
}

#[cfg(test)]
#[test]
fn w20_cloud_touch_does_not_reach_a_different_copy_or_report() {
    let review = |frame, read| cloud_properties_row_id("bp-manage-cloud-review", 42, Some((frame, Some(read))));
    assert_ne!(review(200, 1), review(201, 1));
    assert_ne!(review(200, 1), review(200, 2));
    assert_eq!(review(200, 1), review(200, 1));
    assert_eq!(cloud_properties_row_id("bp-manage-cloud-review", 42, None), Id::unique(("bp-manage-cloud-review", 42u32)));
}

const MANIFEST_PROBE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const MANIFEST_VDF_MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ManifestStamp {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    sha256: [u8; 32],
}

fn parse_manifest_build_bytes(bytes: &[u8]) -> (u64, String) {
    enum Tok {
        Str(String),
        Open,
        Close,
    }
    struct Scanner<'a> {
        text: &'a str,
        src: &'a [u8],
        pos: usize,
    }
    impl Scanner<'_> {
        fn skip_ws(&mut self) {
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
        }
        fn quoted(&mut self) -> Option<String> {
            self.pos += 1;
            let start = self.pos;
            while self.pos < self.src.len() {
                match self.src[self.pos] {
                    b'"' => {
                        let out = self.text[start..self.pos].to_owned();
                        self.pos += 1;
                        return Some(out);
                    }
                    b'\\' => {
                        let mut buf = Vec::with_capacity(self.pos - start + 16);
                        buf.extend_from_slice(&self.src[start..self.pos]);
                        while let Some(&c) = self.src.get(self.pos) {
                            self.pos += 1;
                            match c {
                                b'"' => return Some(String::from_utf8_lossy(&buf).into_owned()),
                                b'\\' => {
                                    let esc = *self.src.get(self.pos)?;
                                    self.pos += 1;
                                    buf.push(match esc {
                                        b'n' => b'\n',
                                        b't' => b'\t',
                                        b'r' => b'\r',
                                        other => other,
                                    });
                                }
                                other => buf.push(other),
                            }
                        }
                        return None;
                    }
                    _ => self.pos += 1,
                }
            }
            None
        }
        fn bare(&mut self) -> String {
            let start = self.pos;
            while self.pos < self.src.len() {
                let c = self.src[self.pos];
                if c.is_ascii_whitespace()
                    || matches!(c, b'{' | b'}' | b'"' | b'[')
                    || (c == b'/' && self.src.get(self.pos + 1) == Some(&b'/'))
                {
                    break;
                }
                self.pos += 1;
            }
            self.text[start..self.pos].to_owned()
        }
        fn next_tok(&mut self) -> Result<Option<Tok>, ()> {
            loop {
                self.skip_ws();
                let Some(&c) = self.src.get(self.pos) else {
                    return Ok(None);
                };
                match c {
                    b'/' if self.src.get(self.pos + 1) == Some(&b'/') => {
                        while self.pos < self.src.len() && self.src[self.pos] != b'\n' {
                            self.pos += 1;
                        }
                    }
                    b'[' => {
                        while self.pos < self.src.len() && self.src[self.pos] != b']' {
                            self.pos += 1;
                        }
                        if self.pos < self.src.len() {
                            self.pos += 1;
                        }
                    }
                    b'{' => {
                        self.pos += 1;
                        return Ok(Some(Tok::Open));
                    }
                    b'}' => {
                        self.pos += 1;
                        return Ok(Some(Tok::Close));
                    }
                    b'"' => return self.quoted().map(|s| Some(Tok::Str(s))).ok_or(()),
                    _ => return Ok(Some(Tok::Str(self.bare()))),
                }
            }
        }
        fn skip_object(&mut self, depth: usize) -> Result<(), ()> {
            if depth >= MANIFEST_VDF_MAX_DEPTH {
                return Err(());
            }
            loop {
                match self.next_tok()? {
                    Some(Tok::Close) => return Ok(()),
                    Some(Tok::Str(_)) => match self.next_tok()? {
                        Some(Tok::Str(_)) => {}
                        Some(Tok::Open) => self.skip_object(depth + 1)?,
                        _ => return Err(()),
                    },
                    _ => return Err(()),
                }
            }
        }
    }

    let Ok(raw_text) = std::str::from_utf8(bytes) else {
        return (0, "public".into());
    };
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);
    let mut sc = Scanner { text, src: text.as_bytes(), pos: 0 };
    let mut seen_app_state = false;
    let mut build: Option<u64> = None;
    let mut seen_build = false;
    let mut beta: Option<String> = None;
    let mut seen_user_config = false;

    let parse_all = (|| -> Result<(), ()> {
        while let Some(tok) = sc.next_tok()? {
            let Tok::Str(key) = tok else { return Err(()); };
            match sc.next_tok()? {
                Some(Tok::Str(_)) => {
                    if !seen_app_state && key.eq_ignore_ascii_case("AppState") {
                        seen_app_state = true;
                    }
                }
                Some(Tok::Open) => {
                    if !seen_app_state && key.eq_ignore_ascii_case("AppState") {
                        seen_app_state = true;
                        loop {
                            match sc.next_tok()? {
                                Some(Tok::Close) => break,
                                Some(Tok::Str(k)) => match sc.next_tok()? {
                                    Some(Tok::Str(v)) => {
                                        if !seen_build && k.eq_ignore_ascii_case("buildid") {
                                            seen_build = true;
                                            build = v.trim().parse::<u64>().ok();
                                        } else if !seen_user_config && k.eq_ignore_ascii_case("UserConfig") {
                                            seen_user_config = true;
                                        }
                                    }
                                    Some(Tok::Open) => {
                                        if !seen_build && k.eq_ignore_ascii_case("buildid") {
                                            seen_build = true;
                                            sc.skip_object(2)?;
                                        } else if !seen_user_config && k.eq_ignore_ascii_case("UserConfig") {
                                            seen_user_config = true;
                                            let mut seen_beta = false;
                                            loop {
                                                match sc.next_tok()? {
                                                    Some(Tok::Close) => break,
                                                    Some(Tok::Str(uk)) => match sc.next_tok()? {
                                                        Some(Tok::Str(uv)) => {
                                                            if !seen_beta && uk.eq_ignore_ascii_case("BetaKey") {
                                                                seen_beta = true;
                                                                if !uv.is_empty() {
                                                                    beta = Some(uv);
                                                                }
                                                            }
                                                        }
                                                        Some(Tok::Open) => {
                                                            if !seen_beta && uk.eq_ignore_ascii_case("BetaKey") {
                                                                seen_beta = true;
                                                            }
                                                            sc.skip_object(3)?;
                                                        }
                                                        _ => return Err(()),
                                                    },
                                                    _ => return Err(()),
                                                }
                                            }
                                        } else {
                                            sc.skip_object(2)?;
                                        }
                                    }
                                    _ => return Err(()),
                                },
                                _ => return Err(()),
                            }
                        }
                    } else {
                        sc.skip_object(1)?;
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(())
    })();

    if parse_all.is_err() {
        return (0, "public".into());
    }
    (build.unwrap_or(0), beta.unwrap_or_else(|| "public".into()))
}

fn probe_manifest_build(game: &model::InstalledGame) -> (Option<ManifestStamp>, (u64, String)) {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    let path = game
        .library
        .join("steamapps")
        .join(format!("appmanifest_{}.acf", game.app_id));
    let Ok(file) = std::fs::File::open(&path) else {
        return (None, (0, "public".into()));
    };
    let Ok(meta) = file.metadata() else {
        return (None, (0, "public".into()));
    };
    if !meta.is_file() || meta.len() > MANIFEST_PROBE_MAX_BYTES {
        return (None, (0, "public".into()));
    }
    let mut bytes = Vec::new();
    if file.take(MANIFEST_PROBE_MAX_BYTES + 1).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 > MANIFEST_PROBE_MAX_BYTES
    {
        return (None, (0, "public".into()));
    }
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(Sha256::digest(&bytes).as_slice());
    let stamp = ManifestStamp {
        path,
        len: bytes.len() as u64,
        modified: meta.modified().ok(),
        sha256,
    };
    let parsed = parse_manifest_build_bytes(&bytes);
    (Some(stamp), parsed)
}

/// Cached filesystem probes for the currently open Manage page (avoids per-frame I/O).
#[derive(Default)]
pub struct ManageState {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    review: Option<move_ui::Review>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    repair: Option<install::RepairPanel>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retire: Option<install::RetirePanel>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retire_visible: Option<(AppId,(u64,u64))>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    retire_hide: Option<(AppId,(u64,u64))>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    next_focus: Option<Id>,
    pub(crate) launch: Option<LaunchEdit>,
    pub app_id: Option<AppId>,
    cache_key: Option<(AppId, Option<(PathBuf, PathBuf)>, u64, Option<u64>, Option<model::InstallState>, Vec<PathBuf>, bool)>,
    probed_at: Option<Instant>,
    local_scan_rev: Option<u64>,
    #[cfg(test)]
    probe_count: u64,
    pub installed_build: (u64, String),
    installed_build_source: Option<(AppId, PathBuf, PathBuf)>,
    manifest_stamp: Option<ManifestStamp>,
    betas_probe_visit: Option<(AppId, (u64, u64), u64)>,
    pub(crate) language_content: Option<client::ipc::LanguageContent>,
    pub installed_depots: Vec<local::manage::InstalledDepot>,
    pub move_targets: Vec<(PathBuf, Option<u64>)>,
    pub confirm_uninstall: bool,
    gear_uninstall_request: Option<GearUninstallRequest>,
    native_review: Option<GearUninstallRequest>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    uninstall_grant: Option<local::manage::UninstallReview>,
    pub(crate) gear_origin: Option<super::steam_ui::game_menus::GearReturn>,
    gear_back: Option<super::steam_ui::game_menus::GearReturn>,
    review_text_offset: f32,
    uninstall_focus: Option<Id>,
    // Snapshot of the actual page, not a guessed offset for a specific screen size.
    review_origin: Option<(model::SteamId, AppId, Id, Scroller)>,
    review_return: Option<(model::SteamId, AppId, Id, Scroller)>,
    restore_focus: Option<Id>,
    beta_return_focus: Option<Id>,
    pub beta_preview: Option<BetaSwitchPreview>,
    pub dlc_plan: Option<DlcChangePlan>,
    pub(crate) dlc_draft: Option<DlcDraft>,
    pub(crate) frozen_dlc: Option<FrozenDlcReview>,
    pub cleanup_plan: Option<local::manage::CleanupPlan>,
    pub(crate) cloud_checked: bool,
    pub(crate) cloud_selection: PropertiesCloudRead,
    family_details: Option<(model::SteamId, AppId)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    family_copy: family_copy::Panel,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    family_block_sheet: Option<family_copy::BlockSheet>,
    runtime: runtime_ui::Panel,
    #[cfg(target_os = "linux")]
    pub(crate) gap5_tools: Option<Gap5Tools>,
    pub(crate) property_tab: GamePropertiesTab,
    pub(crate) account_privacy: super::screens::account_privacy::Panel,
    pub(crate) account_privacy_destination: Option<(model::SteamId, u64, AppId, u64, u64)>,
}

impl ManageState {
    // A manifest preference is never an installed label. Tie the receipt to the
    // current selected installation, viewer, branch/build and exact depot set.
    pub(crate) fn language_scope<'a>(&'a self, app: &model::OwnedApp, game: &model::InstalledGame,
        owner: Option<model::SteamId>) -> Option<(&'a client::ipc::LanguageContent, &'static str)> {
        let receipt = self.language_content.as_ref()?;
        if owner.is_none() || receipt.owner != owner || self.app_id != Some(app.app_id)
            || receipt.app_id != app.app_id || game.app_id != app.app_id
            || receipt.install_dir != game.install_dir
            || game.install_dir != game.library.join("steamapps/common").join(&app.install_dir)
            || receipt.build != self.installed_build.0 || receipt.branch != self.installed_build.1
            || !matches!(game.state, model::InstallState::Installed | model::InstallState::UpdateRequired) {
            return None;
        }
        let mut main: Vec<_> = self.installed_depots.iter().filter(|d| d.dlc_app.is_none())
            .map(|d| (d.depot,d.manifest)).collect();
        main.sort_unstable();
        if main != receipt.depots { return None; }
        let platform = client::game_language::content_platform(app,&receipt.depots,receipt.platform.as_deref())?;
        Some((receipt,platform))
    }

    pub(crate) fn proven_language(&self, app: Option<&model::OwnedApp>, game: Option<&model::InstalledGame>,
        owner: Option<model::SteamId>) -> Option<String> {
        let app = app?;
        let (receipt,platform) = self.language_scope(app,game?,owner)?;
        let mounted = receipt.mounted.as_ref()?;
        client::game_language::mounted_content_proven(
            app, platform, &receipt.branch, mounted, &receipt.depots,
        ).then(|| mounted.clone())
    }

    pub(crate) fn language_available(&self, app: Option<&model::OwnedApp>, game: Option<&model::InstalledGame>,
        owner: Option<model::SteamId>, language: &str) -> Option<bool> {
        let app = app?;
        let (receipt,platform) = self.language_scope(app,game?,owner)?;
        Some(client::game_language::content_target(app,platform,&receipt.branch,language).is_some())
    }

    pub(crate) fn clear_dlc_draft(&mut self){self.dlc_plan=None;self.dlc_draft=None;self.frozen_dlc=None;}
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn move_review_open(&self) -> bool {
        self.review.is_some()
    }

    fn cancel_to(&mut self, row: Id) {
        self.review_return = self.review_origin.take().filter(|(_, _, target, _)| *target == row);
    }

    pub(crate) fn queue_gear_uninstall_review(&mut self, request: GearUninstallRequest) {
        self.gear_uninstall_request = Some(request);
    }

    fn revoke_uninstall_grant(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(review) = self.uninstall_grant.take() { review.revoke(); }
    }

    // Called only by the action which opened the review (or the fresh Gear
    // handoff). A missing grant cannot be filled in by a later confirm.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn bind_disclosed_uninstall(&mut self, f: &Frame, game: &model::InstalledGame) {
        self.revoke_uninstall_grant();
        if f.app.demo || f.app.exiting || f.app.state.phase != client::state::Phase::LoggedIn
            || !f.app.local.incomplete_scans.is_empty() { return; }
        let Some(request) = self.native_review.as_ref() else {return;};
        if !request.still_this_copy(f.app.state.steam_id, game) {return;}
        let Some(volume) = request.volume.as_ref() else {return;};
        self.uninstall_grant = local::manage::UninstallReview::capture(
            f.app.state.steam_id,f.app.state.launch_epoch,game,volume).ok();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn take_disclosed_uninstall(&mut self, f: &Frame, game: &model::InstalledGame)
        -> Option<local::manage::UninstallReview> {
        consume_disclosed(&mut self.uninstall_grant, |review|
            !f.app.demo && !f.app.exiting && f.app.state.phase == client::state::Phase::LoggedIn
                && f.app.local.incomplete_scans.is_empty()
                && review.matches(f.app.state.steam_id, f.app.state.launch_epoch, game),
            local::manage::UninstallReview::revoke)
    }
    pub(crate) fn clear_uninstall_review(&mut self) {
        // Called by actual arrive/leave/account and soundtrack cleanup. The
        // independent privacy actor lease likewise cannot survive departure.
        self.account_privacy.retire();
        self.account_privacy_destination = None;
        self.revoke_uninstall_grant();
        self.confirm_uninstall = false;
        self.gear_uninstall_request = None;
        self.native_review = None;
        self.gear_origin = None;
        self.gear_back = None;
        self.review_origin = None;
        self.review_return = None;
    }

    /// Run only after refreshing the destination page. Never retarget an
    /// intent to a different account, app or concurrently selected copy.
    pub(crate) fn arm_gear_uninstall_review(
        &mut self, owner: model::SteamId, id: AppId, primary_copy: Option<&model::InstalledGame>,
    ) -> bool {
        let Some(request) = self.gear_uninstall_request.take() else { return false; };
        if self.app_id != Some(id) || request.app_id != id
            || !primary_copy.is_some_and(|game| request.still_this_copy(owner,game)) { return false; }
        self.native_review = Some(request);
        self.property_tab = GamePropertiesTab::InstalledFiles;
        self.confirm_uninstall = true;
        true
    }

    pub(crate) fn invalidate_manifest_cache(&mut self) {
        self.cache_key = None;
        self.probed_at = None;
        self.manifest_stamp = None;
    }

    pub(crate) fn clear_betas_visit(&mut self) {
        self.betas_probe_visit = None;
    }

    /// Return the cached `(build_id, branch)` only when it was probed from the
    /// exact `(app_id, library, install_dir)` copy currently selected.
    pub(crate) fn installed_build_for_copy(
        &self,
        app_id: AppId,
        installed: Option<&model::InstalledGame>,
    ) -> Option<(u64, &str)> {
        let copy = installed.filter(|copy| copy.app_id == app_id)?;
        (self.app_id == Some(app_id)
            && self.installed_build.0 != 0
            && self.installed_build_source.as_ref().is_some_and(|(app, library, install_dir)| {
                *app == copy.app_id && *library == copy.library && *install_dir == copy.install_dir
            }))
        .then_some((self.installed_build.0, self.installed_build.1.as_str()))
    }

    /// Force an uncached local manifest probe whenever entering or re-entering
    /// the Betas tab (tab switch, subpage return, reopened visit, frame gap, or
    /// mismatched installed copy), even within the 10-second cache window.
    pub(crate) fn refresh_betas_manifest_on_entry(
        &mut self,
        app_id: AppId,
        installed: Option<&model::InstalledGame>,
        libraries: &[PathBuf],
        busy: bool,
        visit: (u64, u64),
        frame: u64,
    ) {
        let copy = installed
            .filter(|g| g.app_id == app_id)
            .map(|g| (g.app_id, g.library.clone(), g.install_dir.clone()));
        let reentered = self.betas_probe_visit.as_ref().is_none_or(|&(last_app, last_visit, last_frame)| {
            last_app != app_id
                || last_visit != visit
                || frame > last_frame.saturating_add(1)
        });
        let source_mismatch = self.installed_build_source != copy;
        if reentered || source_mismatch {
            self.invalidate_manifest_cache();
            self.refresh_if_needed(app_id, installed, libraries, busy);
        }
        self.betas_probe_visit = Some((app_id, visit, frame));
    }

    /// Immediately invalidate the 10-second disk probe cache (e.g. when a
    /// download/update/verify/move/restore finishes) so `installed_depots` and
    /// `installed_build` refresh on the very next frame without waiting 10s.
    pub fn invalidate_probe_cache(&mut self, app_id: Option<AppId>) {
        if app_id.is_none() || self.app_id == app_id {
            self.invalidate_manifest_cache();
        }
    }

    /// Track the desktop local-library scan revision and immediately expire the
    /// probe cache whenever a new scan lands, even if `size_on_disk` or
    /// `last_updated` did not change.
    pub fn observe_local_scan_rev(&mut self, scan_rev: u64) {
        if self.local_scan_rev != Some(scan_rev) {
            if self.local_scan_rev.is_some() {
                self.invalidate_probe_cache(None);
            }
            self.local_scan_rev = Some(scan_rev);
        }
    }

    #[cfg(test)]
    pub(crate) fn probe_count(&self) -> u64 {
        self.probe_count
    }

    pub fn refresh_if_needed(
        &mut self,
        app_id: AppId,
        installed: Option<&model::InstalledGame>,
        libraries: &[PathBuf],
        busy: bool,
    ) {
        let app_changed = self.app_id != Some(app_id);
        let installed = installed.filter(|g| g.app_id == app_id);
        let copy_source = installed.map(|g| (g.app_id, g.library.clone(), g.install_dir.clone()));
        let manifest_probe = installed.map(probe_manifest_build);
        let manifest_stamp = manifest_probe.as_ref().and_then(|(stamp, _)| stamp.clone());
        if !app_changed
            && self.probed_at.is_some_and(|t| t.elapsed() < Duration::from_secs(10))
            && self.installed_build_source == copy_source
            && self.manifest_stamp == manifest_stamp
            && self.cache_key.as_ref().is_some_and(|(app, paths, size, stamp, install_state, roots, was_busy)| {
                *app == app_id && *was_busy == busy && roots.as_slice() == libraries
                    && *size == installed.map_or(0, |g| g.size_on_disk)
                    && *stamp == installed.and_then(|g| g.last_updated)
                    && *install_state == installed.map(|g| g.state)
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
            installed.map(|g| g.state),
            libraries.to_vec(),
            busy,
        );
        if app_changed {
            self.account_privacy.retire();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { self.review = None; self.next_focus = None; self.repair = None; }
            self.app_id = Some(app_id);
            self.installed_build_source = None;
            self.manifest_stamp = None;
            self.betas_probe_visit = None;
            self.revoke_uninstall_grant();
            self.confirm_uninstall = false;
            self.uninstall_focus = None;
            self.native_review = None;
            self.gear_origin = None;
            self.gear_back = None;
            self.review_origin = None;
            self.review_return = None;
            self.launch = None;
            self.restore_focus = None;
            self.beta_return_focus = None;
            self.beta_preview = None;
            self.clear_dlc_draft();
            self.cleanup_plan = None;
            self.cloud_checked = false;
            self.cloud_selection = PropertiesCloudRead::default();
            self.family_details = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.family_copy.clear_view();
            #[cfg(target_os = "linux")]
            { self.gap5_tools = None; }
            self.runtime.clear();
            self.property_tab = GamePropertiesTab::General;
        } else {
            self.runtime.invalidate();
        }
        self.cache_key = Some(key);
        self.probed_at = Some(Instant::now());
        #[cfg(test)]
        {
            self.probe_count = self.probe_count.saturating_add(1);
        }
        if let Some(g) = installed {
            self.installed_build = manifest_probe.map_or_else(|| (0, "public".into()), |(_, build)| build);
            self.installed_build_source = copy_source;
            self.manifest_stamp = manifest_stamp;
            self.language_content = client::ipc::manifest_language_content(g.app_id, &g.install_dir);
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
            self.installed_build_source = None;
            self.manifest_stamp = None;
            self.language_content = None;
            self.installed_depots.clear();
            self.move_targets.clear();
            self.beta_preview = None;
            self.clear_dlc_draft();
            self.cleanup_plan = None;
        }
    }

    /// Cancel any armed inline confirmation (uninstall, cleanup, DLC plan, or
    /// beta switch preview) and restore safe focus to its triggering control.
    /// Returns `true` when an inline confirmation was dismissed so callers
    /// (e.g. `BigPicture::back()`) stay on the Manage page instead of exiting
    /// with destructive flags left armed.
    pub(crate) fn cancel_inline_confirm(&mut self, focus: &mut Focus) -> bool {
        // B cancels this explicit review without submitting anything. No
        // pending owner lease survives Back out of the Privacy page.
        if let Some(opener) = self.account_privacy.cancel_review() {
            focus.take_press();
            focus.pause_frame();
            focus.current = Some(opener);
            focus.by_pointer = false;
            focus.moved = true;
            return true;
        }
        self.account_privacy.retire();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let retirement_hidden=self.retire_visible.take();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let retirement_hidden: Option<(AppId,(u64,u64))> = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if retirement_hidden.is_some() {
                self.retire_hide=retirement_hidden;
            }
            self.retire=None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(panel) = self.repair.take() {
            focus.current = Some(Id::unique(("bp-repair-audit", panel.app())));
            focus.by_pointer = false;
            focus.pause_frame();
            return true;
        }
        #[cfg(target_os = "linux")]
        if let Some(sheet) = self.gap5_tools.take() {
            let target = Id::unique(("bp-manage-compat-tool", sheet.id));
            self.restore_focus = Some(target);
            focus.current = Some(target);
            focus.by_pointer = false;
            focus.moved = true;
            return true;
        }
        if self.confirm_uninstall {
            self.revoke_uninstall_grant();
            self.confirm_uninstall = false;
            self.native_review = None;
            self.gear_back = if retirement_hidden.is_some() {
                self.gear_origin=None;
                None
            } else { self.gear_origin.take() };
            self.property_tab = GamePropertiesTab::InstalledFiles;
            if let Some(id) = retirement_hidden.map(|(app,_)| app).or(self.app_id) {
                let target = if retirement_hidden.is_some() {
                    self.review_origin=None;
                    self.review_return=None;
                    let target=GamePropertiesTab::InstalledFiles.id();
                    self.restore_focus=Some(target);
                    target
                } else {
                    let target=Id::unique(("bp-manage-uninst",id));
                    self.cancel_to(target);
                    self.uninstall_focus=Some(target);
                    target
                };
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
            // Dismissing an unavailable review must not discard the user's
            // mix. A valid Cancel still abandons its unapplied draft.
            if self.frozen_dlc.take().is_some() { self.dlc_draft=None; }
            let target = Id::unique(("bp-manage-dlc-apply", plan.app_id));
            self.cancel_to(target);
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
        #[cfg(target_os = "linux")]
        if let Some(app) = self.app_id && self.runtime.dismiss_tools() {
            focus.redirect_direction(Id::unique(("bp-manage-compat-tool", app)));
            return true;
        }
        if let Some(draft) = self.launch.take() {
            focus.redirect_direction(Id::unique(("bp-launch-options", draft.app)));
            return true; // Discard without sending the draft to the library.
        }
        false
    }
}

pub(crate) fn notify_locked(bp: &BigPicture, f: &mut Frame, message: &str) {
    nav_sound::play_with_policy(Cue::Back, bp.nav_sound_policy(f.app));
    f.actions.push(extensions::Action::Toast(message.to_owned()));
}

pub(crate) fn busy_message() -> &'static str {
    t!("Another operation is in progress. Please wait.")
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod retry;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn family_copy_show(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    key: (model::SteamId, AppId),
    y: &mut f32,
    left: f32,
    width: f32,
) {
    family_copy::show(bp, ui, f, key, y, left, width);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn family_copy_summary(bp: &BigPicture, state: &client::State, id: AppId) -> String {
    bp.manage.family_copy.summary(state, id)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn family_block_sheet_open(bp: &BigPicture) -> bool {
    bp.manage.family_block_sheet.is_some()
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn install_entry(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    id: AppId,
    y: &mut f32,
    width: f32,
) -> bool {
    if progress::worker_active(&f.app.state, id) || local_storage_worker_active(&f.app.state, id) {
        return false; // True worker receipt owns progress and cancellation.
    }
    if guard_missing_move_source(bp, ui, f, id, false, y, width) {
        return true;
    }
    install::entry(bp, ui, f, id, y, width)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn move_ui_show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    g: &model::InstalledGame,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
) {
    move_ui::show(bp, ui, f, g, busy, y, left, width);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PropertiesTransferState { Idle, Active, Recovery }

pub(crate) fn is_cancelled_transfer_error(error: Option<&str>) -> bool {
    error.map(str::trim).is_some_and(|s| {
        s.eq_ignore_ascii_case("cancelled")
            || s.eq_ignore_ascii_case("canceled")
            || s.eq_ignore_ascii_case("download canceled.")
            || s.eq_ignore_ascii_case("download cancelled.")
            || s.trim_end_matches('.').eq_ignore_ascii_case("operation cancelled")
            || s.trim_end_matches('.').eq_ignore_ascii_case("operation canceled")
    })
}

fn properties_transfer_projection(
    id: AppId, download: Option<&model::DownloadStatus>, queued: bool,
    held: bool, worker: bool, selected: Option<&std::path::Path>,
) -> PropertiesTransferState {
    use model::DownloadPhase as P;
    use PropertiesTransferState as S;
    if id == 0 { return S::Idle; }
    // A new admitted operation may precede its first DownloadStatus. Lock
    // all app-level writes but do not invent a byte sample or success.
    if queued || held || worker { return S::Active; }
    let Some(d) = download.filter(|d| d.app_id == id) else { return S::Idle; };
    if !matches!(d.phase, P::Done | P::Failed) && d.error.is_none() {
        return S::Active;
    }
    if (d.phase == P::Failed || d.error.is_some()) && !is_cancelled_transfer_error(d.error.as_deref())
        // A settled failure on a known different copy cannot own our actions.
        && !selected.zip(d.install_dir.as_deref()).is_some_and(|(copy, target)| copy != target)
    {
        S::Recovery
    } else { S::Idle }
}

pub(crate) fn properties_transfer_state(
    state: &client::State, id: AppId, selected: Option<&model::InstalledGame>,
) -> PropertiesTransferState {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let worker = crate::builtin::downloads::held_ui::worker_active(state, id);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let worker = false;
    properties_transfer_projection(id, state.downloads.get(&id), state.download_queue.contains(&id),
        state.download_held(id), worker, selected.filter(|game| game.app_id == id)
            .map(|game| game.install_dir.as_path()))
}

#[cfg(test)]
#[test]
fn w53_properties_transfer_is_exact_and_active_before_first_tick() {
    use PropertiesTransferState as S;
    use model::{DownloadPhase as P, DownloadStatus};
    use std::path::Path;
    let a = Path::new("/fixture/a");
    let b = Path::new("/fixture/b");
    let failed = DownloadStatus { app_id: 7, phase: P::Failed,
        error: Some("network failure".into()), install_dir: Some(a.to_owned()), ..Default::default() };
    let read = properties_transfer_projection;
    assert_eq!(read(7, None, false, false, true, Some(a)), S::Active);
    assert_eq!(read(7, Some(&failed), true, false, false, Some(a)), S::Active);
    assert_eq!(read(7, Some(&failed), false, true, false, Some(a)), S::Active);
    assert_eq!(read(7, Some(&failed), false, false, false, Some(a)), S::Recovery);
    assert_eq!(read(7, Some(&failed), false, false, false, Some(b)), S::Idle);
    assert_eq!(read(8, Some(&failed), false, false, false, Some(a)), S::Idle);
    assert_eq!(read(7, Some(&failed), false, false, false, None), S::Recovery);
    let unknown = DownloadStatus { install_dir: None, ..failed.clone() };
    assert_eq!(read(7, Some(&unknown), false, false, false, Some(b)), S::Recovery);
    let cancelled = DownloadStatus { error: Some("operation cancelled.".into()), ..failed.clone() };
    assert_eq!(read(7, Some(&cancelled), false, false, false, Some(a)), S::Idle);
    let verifying = DownloadStatus { phase: P::Verifying, error: None, ..failed.clone() };
    assert_eq!(read(7, Some(&verifying), false, false, false, Some(b)), S::Active);
    let done = DownloadStatus { phase: P::Done, error: None, ..failed };
    assert_eq!(read(7, Some(&done), false, false, false, Some(a)), S::Idle);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn progress_show(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame,
    id: AppId,
    y: &mut f32,
    width: f32,
) -> bool {
    progress::show(bp, ui, f, id, y, width)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn secondary_copy_selected(bp: &BigPicture, f: &Frame, id: AppId) -> bool {
    bp.slot.active(id)
        && bp.installation(f.app, id).is_some_and(|g| {
            !f.app
                .local
                .games
                .iter()
                .any(|p| p.app_id == id && p.library == g.library && p.install_dir == g.install_dir)
        })
}

pub(super) fn local_storage_worker_active(state: &client::State, id: AppId) -> bool {
    state.moving.contains_key(&id)
        || state.backing_up.contains_key(&id)
        || state.restoring.as_ref().is_some_and(|job| job.app_id == id)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn guard_missing_move_source(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, busy: bool,
    y: &mut f32, width: f32,
) -> bool {
    if progress::worker_active(&f.app.state, id) || local_storage_worker_active(&f.app.state, id) {
        return false;
    }
    let blocked = busy || f.app.state.playing == Some(id) || f.app.state.launching == Some(id);
    if move_ui::missing_source_before_actions(bp, ui, f, id, blocked, y, width) {
        bp.manage.repair = None;
        return true;
    }
    false
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn retry_show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    reviewed: bool,
    busy: bool,
    y: &mut f32,
    width: f32,
) -> bool {
    // A previously inspected installed copy disappearing is not a fresh install
    // or a retry on whichever copy the scanner now picks.
    if guard_missing_move_source(bp, ui, f, id, busy, y, width) {
        return true;
    }
    if reviewed || bp.manage.repair.is_some() {
        let blocked = busy || progress::worker_active(&f.app.state, id)
            || f.app.state.playing == Some(id) || f.app.state.launching == Some(id);
        return install::repair_review(bp, ui, f, id, blocked, y, width);
    }
    // An ordinary failed transfer can still use Retry. A verify report never
    // flows into its whole-game Update action.
    if retry::show(bp, ui, f, id, false, busy, y, width) {
        return true;
    }
    // Render secondary-copy retirement inside the `Installed Files` panel rather than
    // shifting `draw_properties` downward and breaking the flush `y=0` `#2B2D33` left rail.
    if bp.is_steam_skin() && secondary_copy_selected(bp, f, id) {
        return install::secondary_retirement_row(bp, ui, f, id, y, width);
    }
    false
}

#[cfg(any(target_os = "linux", test))]
pub(crate) struct Gap5Tools {
    pub(crate) owner: model::SteamId,
    pub(crate) id: AppId,
    pub(crate) path: Option<PathBuf>,
    pub(crate) current: Option<String>,
    pub(crate) properties_generation: u64,
    pub(crate) options: Vec<(Option<String>, String)>,
    pub(crate) registrations: Vec<client::runtime_config::CompatToolRegistration>,
    pub(crate) catalog: Gap5Catalog,
    pub(crate) armed: bool,
    pub(crate) initial_index: usize,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(crate) struct Gap5Catalog {
    windows: bool,
    observed: bool,
    // The policy used to project this exact visible label and registration list.
    show_all: bool,
    global: Option<String>,
    default: Option<client::runtime_config::CompatToolRegistration>,
    missing_runtime_entries: std::collections::HashSet<AppId>,
    // Only an exact completed runtime starts this sheet-local, read-only recheck.
    runtime_rechecks: std::collections::HashMap<AppId, f64>,
    runtime_input_fence: Option<(u64, bool)>, // last fenced paint, contact still held
}

#[cfg(test)]
impl Gap5Catalog {
    pub(crate) fn fixture_missing_runtime(id: AppId) -> Self {
        Self { missing_runtime_entries: [id].into_iter().collect(), ..Self::default() }
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Gap5Work {
    Idle,
    MissingRuntime,
    Failed,
    Busy,
    Queued,
    Downloading,
}

#[cfg(any(target_os = "linux", test))]
impl Gap5Work {
    pub(crate) fn blocks_choice(self) -> bool { self != Self::Idle }

    #[cfg(target_os = "linux")]
    pub(crate) fn label(self) -> Option<&'static str> {
        match self {
            Self::Idle => None,
            Self::MissingRuntime => Some(t!("The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.")),
            Self::Failed => Some(t!("Download failed")),
            Self::Busy => Some(t!("Busy")),
            Self::Queued => Some(t!("Queued")),
            Self::Downloading => Some(t!("Downloading")),
        }
    }
}

/// Recover only a documented Steam Proton AppID after its install disappeared.
/// Arbitrary saved names and unrelated catalogue transfers are not evidence.
#[cfg(any(target_os = "linux", test))]
fn known_proton_install_id(key: &str) -> Option<AppId> {
    [1_493_710, 4_427_310, 4_628_710, 4_628_740].into_iter()
        .find(|id| client::runtime_config::tool_name_matches(key, &id.to_string()))
}

#[cfg(any(target_os = "linux", test))]
fn gap5_dependency_work(
    phase: Option<model::DownloadPhase>, queued: bool, occupied: bool,
    installed: bool, runtime_missing: bool,
) -> Gap5Work {
    use model::DownloadPhase::{Downloading, Done, Failed, Queued};
    match phase {
        Some(Downloading) => Gap5Work::Downloading,
        _ if queued || phase == Some(Queued) => Gap5Work::Queued,
        _ if occupied || phase.is_some_and(|p| !matches!(p, Done | Failed)) => Gap5Work::Busy,
        Some(Failed) if !installed || runtime_missing => Gap5Work::Failed,
        _ if runtime_missing => Gap5Work::MissingRuntime,
        _ => Gap5Work::Idle,
    }
}

#[cfg(any(target_os = "linux", test))]
impl Gap5Tools {
    pub(crate) fn registration(
        &self, key: Option<&str>,
    ) -> Option<&client::runtime_config::CompatToolRegistration> {
        client::runtime_config::compat_tool_registration(&self.registrations, key)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn preferences_current(&self) -> bool {
        self.current == client::runtime_config::get(self.id).compat_tool
            && self.catalog.global == client::proton_override()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn work(&self, key: Option<&str>, state: &client::State) -> Gap5Work {
        self.dependency_work(key, |id| {
            let phase = state.downloads.get(&id).map(|download| download.phase);
            let queued = state.download_queue.contains(&id) || state.download_held(id);
            let occupied = local_storage_worker_active(state, id)
                || crate::builtin::downloads::held_ui::worker_active(state, id);
            (phase, queued, occupied)
        })
    }

    fn dependency_work(
        &self,
        key: Option<&str>,
        observe: impl Fn(AppId) -> (Option<model::DownloadPhase>, bool, bool),
    ) -> Gap5Work {
        let default = key.is_none() || key == Some(client::DEFAULT_PROTON);
        let registration = if default { self.catalog.default.as_ref() } else { self.registration(key) };
        let fallback = if default { self.catalog.global.as_deref() } else { key };
        let ids = registration.map_or_else(
            || [fallback.and_then(known_proton_install_id), None],
            client::runtime_config::CompatToolRegistration::dependency_app_ids,
        );
        ids.into_iter().flatten().filter(|&id| id != 0).map(|id| {
            let (phase, queued, occupied) = observe(id);
            gap5_dependency_work(phase, queued, occupied, registration.is_some(),
                self.catalog.missing_runtime_entries.contains(&id))
        }).max().unwrap_or(Gap5Work::Idle)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn status(&self, work: &[Gap5Work], state: &client::State) -> Option<&'static str> {
        if !self.catalog.windows {
            return None;
        }
        let current_work = self.work(self.current.as_deref(), state);
        if current_work != Gap5Work::Idle {
            return current_work.label();
        }
        if !self.catalog.observed {
            return Some(t!("Cannot read the compatibility tool or its runtime. Check library permissions and refresh."));
        }
        let available = self.options.iter().zip(work).any(|((key, _), status)| {
            key.as_deref().is_some_and(|key| key != client::NATIVE) && !status.blocks_choice()
        });
        if available {
            return None;
        }
        work.iter().copied().max().and_then(Gap5Work::label).or_else(|| {
            Some(t!("No compatible Proton installation was found. Check the library drive and installed tools."))
        })
    }

    // Done is not an entry-point receipt. Keep the opening rows/registrations
    // frozen; only retire negative evidence after the real entry is readable.
    // If the entry appears after Done (or after that status is consumed), retry
    // only the same ID, at most once a second while this sheet is visible.
    pub(crate) fn refresh_completed_runtimes(&mut self, now: f64,
        phase: impl Fn(AppId) -> Option<model::DownloadPhase>,
        probe: impl FnOnce(Vec<AppId>) -> std::collections::HashSet<AppId>,
    ) -> (bool, bool) {
        use model::DownloadPhase::Done;
        if !now.is_finite() || self.catalog.missing_runtime_entries.is_empty() { return (false, false); }
        let mut due = Vec::new();
        for &id in &self.catalog.missing_runtime_entries {
            let last = self.catalog.runtime_rechecks.get(&id).copied();
            match phase(id) {
                Some(Done) => {}
                None if last.is_some() => {}
                _ => { self.catalog.runtime_rechecks.remove(&id); continue; }
            }
            if last.is_none_or(|time| now < time || now - time >= 1.0) {
                due.push(id);
                self.catalog.runtime_rechecks.insert(id, now);
            }
        }
        let mut changed = false;
        if !due.is_empty() {
            let missing = probe(due.clone());
            for id in due {
                if !missing.contains(&id) {
                    changed |= self.catalog.missing_runtime_entries.remove(&id);
                    self.catalog.runtime_rechecks.remove(&id);
                }
            }
        }
        (changed, !self.catalog.runtime_rechecks.is_empty())
    }

    // Applies to both the adaptive Steam picker and its legacy overlay. A
    // release from before proof returned is never the new deliberate choice.
    pub(crate) fn runtime_input_blocked(&mut self, restored: bool, frame: u64, held: bool, contact: bool) -> bool {
        if restored {
            self.catalog.runtime_input_fence = Some((frame, held));
        }
        let Some((seen, inherited)) = self.catalog.runtime_input_fence else { return false };
        if seen == frame { return true; }
        if inherited && contact {
            // Quarantine the old release (including another pass of this frame),
            // but not a later independent press just because there's no idle frame.
            self.catalog.runtime_input_fence = Some((frame, held));
            return true;
        }
        self.catalog.runtime_input_fence = None;
        false
    }

    pub(crate) fn show_all(&self) -> bool { self.catalog.show_all }

    pub(crate) fn visible_policy_current(&self, observed: Option<bool>) -> bool {
        observed == Some(self.show_all())
    }

    // This is only the presentation/scope half of the selection proof. It
    // never authorizes a named tool without the live registration below.
    fn same_visible_selection(&self, fresh: &Self, key: Option<&str>) -> bool {
        let shown = self.options.iter().find(|(value, _)| value.as_deref() == key);
        let live = fresh.options.iter().find(|(value, _)| value.as_deref() == key);
        self.owner == fresh.owner && self.id == fresh.id && self.path == fresh.path
            && self.properties_generation == fresh.properties_generation
            && self.current == fresh.current && self.catalog.global == fresh.catalog.global
            && self.show_all() == fresh.show_all()
            && shown.is_some() && shown == live
    }

    /// A named row cannot inherit an earlier gesture merely by keeping its
    /// key and label when the registered target is replaced.
    pub(crate) fn selection_still_eligible(&self, fresh: &Self, key: Option<&str>) -> bool {
        self.same_visible_selection(fresh,key)
            && if key == Some(client::DEFAULT_PROTON) {
                self.catalog.observed && fresh.catalog.observed
                    && self.catalog.default.as_ref().is_some_and(|stamp| fresh.catalog.default.as_ref() == Some(stamp))
            } else {
                !client::runtime_config::requires_compat_tool_registration(key)
                    || (self.catalog.observed && fresh.catalog.observed
                        && self.registration(key).is_some_and(|stamp| fresh.registration(key) == Some(stamp)))
            }
    }
}

#[test]
fn w52_gap5_picker_keeps_scope_and_reset_without_accepting_an_unwitnessed_named_row() {
    let sheet = |owner, id, path, generation, current| Gap5Tools {
        owner, id, path, current, properties_generation: generation,
        options: vec![(None, "Automatic".into()), (Some("fixture-arm64".into()), "Fixture tool".into())],
        registrations: Vec::new(), catalog: Gap5Catalog::default(), armed: true, initial_index: 0,
    };
    let path = Some(PathBuf::from("fixture/game-1"));
    let previous = Some("unavailable-fixture".to_owned());
    let shown = sheet(5, 42, path.clone(), 10, previous.clone());
    let same = sheet(5, 42, path.clone(), 10, previous.clone());
    assert!(shown.selection_still_eligible(&same, None));
    assert!(!shown.selection_still_eligible(&same, Some("fixture-arm64")));
    for changed in [
        sheet(6, 42, path.clone(), 10, previous.clone()),
        sheet(5, 43, path.clone(), 10, previous.clone()),
        sheet(5, 42, path.clone(), 11, previous.clone()),
        sheet(5, 42, Some(PathBuf::from("fixture/game-2")), 10, previous),
        sheet(5, 42, path, 10, None),
    ] {
        assert!(!shown.selection_still_eligible(&changed, None));
    }
}

#[test]
fn w52_gap5_activity_uses_exact_install_and_does_not_resurrect_failure() {
    use model::DownloadPhase::{Done, Downloading, Failed, Queued};
    assert_eq!(known_proton_install_id("proton11_arm64"), Some(4_628_740));
    assert_eq!(known_proton_install_id("proton_11"), Some(4_628_710));
    assert_eq!(known_proton_install_id("Shared display"), None);
    for installed in [false, true] {
        for missing in [false, true] {
            assert_eq!(gap5_dependency_work(Some(Downloading), false, false, installed, missing), Gap5Work::Downloading);
            assert_eq!(gap5_dependency_work(Some(Queued), false, false, installed, missing), Gap5Work::Queued);
            assert_eq!(gap5_dependency_work(Some(Failed), true, true, installed, missing), Gap5Work::Queued);
            assert_eq!(gap5_dependency_work(Some(Done), false, true, installed, missing), Gap5Work::Busy);
            assert_eq!(gap5_dependency_work(Some(Done), false, false, installed, missing),
                if missing { Gap5Work::MissingRuntime } else { Gap5Work::Idle });
            assert_eq!(gap5_dependency_work(Some(Failed), false, false, installed, missing),
                if installed && !missing { Gap5Work::Idle } else { Gap5Work::Failed });
            assert_eq!(gap5_dependency_work(None, false, false, installed, missing).blocks_choice(), missing);
        }
    }
}

#[cfg(target_os = "linux")]
fn gap5_metadata_builds(app: &model::OwnedApp) -> (bool, bool) {
    // Deliberately use declared launch targets, never fabricate an install path.
    let os = |name: &str| app.launch.iter().any(|opt| opt.os_list.split(',').any(|v| v.trim().eq_ignore_ascii_case(name)));
    let windows = os("windows") || app.launch.iter().any(|opt| opt.os_list.trim().is_empty()
        && opt.executable.to_ascii_lowercase().ends_with(".exe"));
    (os("linux"), windows)
}

#[cfg(any(target_os = "linux", test))]
fn gap5_option_is_listed(option: &runtime_ui::ToolOption, current: Option<&str>, show_all: bool) -> bool {
    show_all
        || option.badge.is_empty()
        || option.value.as_deref().zip(current)
            .is_some_and(|(key, saved)| client::runtime_config::tool_name_matches(key, saved))
}

/// Project already-admitted rows without changing their order, values or witnesses.
#[cfg(any(target_os = "linux", test))]
fn gap5_project_tool_labels(choices: Vec<runtime_ui::ToolOption>) -> Vec<(Option<String>, String)> {
    use std::collections::{HashMap, HashSet};

    let mut counts = HashMap::new();
    let mut reserved_ordinals = HashSet::new();
    for choice in &choices {
        let label = choice.label.trim();
        *counts.entry(label).or_insert(0usize) += 1;
        // A registry caption may legitimately start with our marker syntax.
        // Keep it unchanged and never assign that visible marker to another row.
        if let Some(ordinal) = label.split_once(" \u{00b7} ").and_then(|(prefix, _)| prefix.parse::<usize>().ok()) {
            reserved_ordinals.insert(ordinal);
        }
    }
    let mut duplicates: Vec<_> = choices.iter().enumerate()
        .filter_map(|(idx, option)| (counts[option.label.trim()] > 1).then_some(idx))
        .collect();
    // Only assign presentation ordinals in exact-key order, not discovery order.
    // The original key never becomes visible, and the original rows never move.
    duplicates.sort_unstable_by(|&a, &b| {
        choices[a].value.cmp(&choices[b].value).then_with(|| choices[a].label.cmp(&choices[b].label))
    });

    let mut rows: Vec<_> = choices.into_iter().map(|option| (option.value, option.label)).collect();
    let mut ordinal = 0;
    for idx in duplicates {
        ordinal += 1;
        while reserved_ordinals.contains(&ordinal) {
            ordinal += 1;
        }
        // Keep the discriminator at the leading edge of the actual wrapped row.
        let prefix = format!("{ordinal} \u{00b7} ");
        let visible_name: String = rows[idx].1.trim().chars().take(96 - prefix.chars().count()).collect();
        rows[idx].1 = prefix + visible_name.as_str();
    }
    rows
}

#[cfg(test)]
fn gap5_duplicate_label_fixture(long: &str) -> Vec<client::runtime_config::DiscoveredTool> {
    use client::runtime_config::{CompatToolOrigin, DiscoveredTool};
    let tool = |name: &str, display: String, origin| DiscoveredTool {
        name: name.to_owned(), display, origin, arm64: true,
    };
    vec![
        tool("fixture-z", "Same display".into(), CompatToolOrigin::CustomCompatTool),
        tool("fixture-a", "Same\u{202e} display ".into(), CompatToolOrigin::WineCellar),
        tool("fixture-long-a", format!("{long}\u{0000} A"), CompatToolOrigin::CustomCompatTool),
        tool("fixture-long-z", format!("{long} Z"), CompatToolOrigin::WineCellar),
        tool("fixture-reserved", "1 \u{00b7} Public caption".into(), CompatToolOrigin::CustomCompatTool),
    ]
}

#[test]
fn m35g_compat_same_visible_catalog_preserves_exact_label_gate_without_faking_registration() {
    let tools=gap5_duplicate_label_fixture("Fixture runtime");
    let a=Some("fixture-z");let b=Some("fixture-a");
    let without_hidden:Vec<_>=tools.iter().filter(|tool|tool.name!="fixture-a").cloned().collect();
    let make=|tools:&[client::runtime_config::DiscoveredTool],show_all,observed| {
        let options=gap5_project_tool_labels(runtime_ui::tool_choices(false,true,None,tools).into_iter()
            .filter(|opt|gap5_option_is_listed(opt,None,show_all)).collect());
        Gap5Tools { owner:7,id:42,path:Some(PathBuf::from("fixture/game")),current:None,properties_generation:9,
            initial_index:0,options,registrations:Vec::new(),armed:true,
            catalog:Gap5Catalog{show_all,observed,..Gap5Catalog::default()} }
    };
    let shown=make(&without_hidden,false,true);
    let arrived=make(&tools,false,true);
    let wide=make(&tools,true,true);
    assert!(shown.visible_policy_current(Some(false))&&!shown.visible_policy_current(Some(true))&&!shown.visible_policy_current(None));
    assert!(shown.same_visible_selection(&arrived,a),"hidden B arrival must not change the visible A label witness");
    assert!(arrived.same_visible_selection(&shown,a),"hidden B departure likewise");
    assert!(!arrived.same_visible_selection(&arrived,b),"hidden B is not a selectable row");
    assert!(!shown.same_visible_selection(&wide,a),"different Show All policy cannot revive a previous gesture");
    let a_label=wide.options.iter().find(|(key,_)|key.as_deref()==a).unwrap().1.as_str();
    let b_label=wide.options.iter().find(|(key,_)|key.as_deref()==b).unwrap().1.as_str();
    assert_ne!(a_label,b_label);assert!(a_label.contains("Same display")&&b_label.contains("Same display"));
    assert!(wide.same_visible_selection(&make(&tools,true,true),a));
    let removed:Vec<_>=tools.iter().filter(|tool|tool.name!="fixture-z").cloned().collect();
    assert!(!shown.same_visible_selection(&make(&removed,false,true),a));
    let mut different=make(&tools,false,true);different.owner+=1;
    assert!(!shown.same_visible_selection(&different,a));different.owner=shown.owner;different.id+=1;
    assert!(!shown.same_visible_selection(&different,a));different.id=shown.id;different.properties_generation+=1;
    assert!(!shown.same_visible_selection(&different,a));different.properties_generation=shown.properties_generation;different.path=None;
    assert!(!shown.same_visible_selection(&different,a));
    // The permission boundary is intentionally not a fake registration stamp.
    // A same-caption observation alone must never admit an actual named write.
    assert!(!shown.selection_still_eligible(&arrived,a));
    assert!(!shown.selection_still_eligible(&make(&tools,false,false),a));
    assert!(!wide.selection_still_eligible(&wide,b));
    assert!(shown.selection_still_eligible(&arrived,None));
    assert!(!shown.selection_still_eligible(&wide,None));
}
#[test]
fn w53_compat_duplicate_labels_show_all_keeps_keys_and_order() {
    let long = "ARM64 \u{517c}\u{5bb9}\u{5de5}\u{5177} ".repeat(12);
    let tools = gap5_duplicate_label_fixture(&long);
    let projected = |tools: &[client::runtime_config::DiscoveredTool], show_all, native| {
        let choices: Vec<_> = runtime_ui::tool_choices(native, true, None, tools).into_iter()
            .filter(|o| gap5_option_is_listed(o, None, show_all)).collect();
        let before = choices.clone();
        let rows = gap5_project_tool_labels(choices);
        assert_eq!(rows.iter().map(|row| &row.0).collect::<Vec<_>>(),
                   before.iter().map(|option| &option.value).collect::<Vec<_>>());
        for (idx, (key, label)) in rows.iter().enumerate() {
            assert!(label.chars().count() <= 96);
            assert!(!label.contains("fixture-") && !label.contains('\u{202e}') && !label.contains('\0'));
            if !show_all || key.is_none() || key.as_deref() == Some(client::NATIVE)
                || key.as_deref() == Some("fixture-reserved")
            {
                assert_eq!(label, &before[idx].label);
            } else {
                assert_ne!(label, &before[idx].label);
                assert!(!label.starts_with("1 \u{00b7} "));
            }
        }
        assert_eq!(rows.iter().map(|row| &row.1).collect::<BTreeSet<_>>().len(), rows.len());
        rows.into_iter().collect::<std::collections::BTreeMap<_, _>>()
    };
    // Both metadata-only and installed production paths feed this same
    // projection. Exercise with and without the installed-style Native row.
    for native in [false, true] {
        let full = projected(&tools, true, native);
        let hidden = projected(&tools, false, native);
        assert_eq!(full.len(), hidden.len() + 2);
        let reversed: Vec<_> = tools.iter().cloned().rev().collect();
        assert_eq!(full, projected(&reversed, true, native));
    }
}

#[test]
fn w53_compat_duplicate_marker_is_painted_in_large_text_and_esc_cancels() {
    use super::steam_ui::{gap5_geometry::Menu, gap5_picker, primitives::SpDropdownOutcome, settings_paint};
    use crate::test_textures::FrameTextures;
    use egui::{Event, FontDefinitions, FontFamily, Key, Modifiers, RawInput, Shape, ViewportId};
    use std::sync::Arc;

    for word in ["\u{517c}\u{5bb9}\u{5de5}\u{5177}", "Compatibility runtime"] {
        let long = format!("{word} ").repeat(44);
        let tools = gap5_duplicate_label_fixture(&long);
        for native in [false, true] {
            let rows = gap5_project_tool_labels(runtime_ui::tool_choices(native, true, None, &tools));
            for (key, label) in rows.iter().filter(|(key, _)| key.as_deref().is_some_and(|k| k.starts_with("fixture-long-"))) {
                for (scale, ppp, text_pct) in [(1.0, 1.0, 100), (1.5, 1.42, 150)] {
                    let ctx = egui::Context::default();
                    let mut fonts = FontDefinitions::default();
                    fonts.font_data.insert("w53_compat_zh".into(), Arc::new(egui::FontData::from_static(
                        include_bytes!("steam_ui/sort_font_w52/DroidSansFallback-W52.ttf"),
                    )));
                    let family = fonts.families.get_mut(&FontFamily::Proportional).unwrap();
                    family.push("w53_compat_zh".into());
                    let fallback = family.clone();
                    fonts.families.insert(w::font_medium(30.0).family, fallback);
                    ctx.set_fonts(fonts);
                    settings_paint::publish_native_text_scale(&ctx, text_pct);
                    let mut textures = FrameTextures::default();
                    let mut focus = Focus::default();
                    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 340.0));
                    let opener = Id::unique(("bp-manage-compat-tool", 42u32));
                    let sheet = opener.with("duplicate-compat");
                    let index = rows.iter().position(|(row_key, _)| row_key == key).unwrap();
                    let labels: Vec<_> = rows.iter().map(|row| row.1.as_str()).chain(["Cancel"]).collect();
                    let escape = Event::Key {
                        key: Key::Escape, physical_key: None, pressed: true, repeat: false,
                        modifiers: Modifiers::NONE,
                    };
                    for pass in 0..3 {
                        let mut raw = RawInput {
                            time: Some(1.0 + f64::from(pass) / 60.0), screen_rect: Some(screen),
                            focused: true, events: if pass == 2 { vec![escape.clone()] } else { Vec::new() },
                            ..Default::default()
                        };
                        raw.viewports.entry(ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                        let mut outcome = None;
                        let mut output = ctx.run_ui(raw, |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            outcome = Some(gap5_picker::show_with_title(
                                ui, &mut focus, screen, sheet, Menu::Proton, &labels, Some(index),
                                gap5_picker::adaptive_unit(screen, scale), scale, "Choose compatibility tool",
                            ));
                        });
                        textures.finish(&mut output);
                        if pass == 1 {
                            assert_eq!(focus.current, Some(sheet.with(index)));
                            let marker = label.split_once(" \u{00b7} ").unwrap().0;
                            let shape = output.shapes.iter().find_map(|shape| match &shape.shape {
                                Shape::Text(text) if text.galley.job.text == *label => Some((shape.clip_rect, text)),
                                _ => None,
                            }).expect("selected compatibility row actually painted");
                            let (clip, text) = shape;
                            let first = &text.galley.rows[0];
                            let visible_marker: String = first.glyphs.iter().take(marker.len()).map(|glyph| glyph.chr).collect();
                            assert_eq!(visible_marker, marker);
                            let first_row = first.rect().translate(text.pos.to_vec2());
                            assert!(clip.expand(0.01).contains(first_row.min));
                            let last = &first.glyphs[marker.len() - 1];
                            assert!(first_row.min.x + last.pos.x + last.advance_width <= clip.right() + 0.01);
                        }
                        assert!(matches!(outcome, Some(SpDropdownOutcome::Open)) == (pass < 2));
                        if pass == 2 {
                            assert!(matches!(outcome, Some(SpDropdownOutcome::Cancelled)));
                        }
                    }
                    // The production B handler restores the exact per-app opener
                    // and retires the sheet without invoking the save path.
                    #[cfg(target_os = "linux")]
                    {
                        let mut manage = ManageState::default();
                        manage.gap5_tools = Some(Gap5Tools {
                            owner: 7, id: 42, path: native.then(|| PathBuf::from("fixture/game")),
                            current: key.clone(), properties_generation: 1, options: rows.clone(),
                            registrations: Vec::new(), catalog: Gap5Catalog::default(), armed: true,
                            initial_index: index,
                        });
                        assert!(manage.cancel_inline_confirm(&mut focus));
                        assert_eq!(focus.current, Some(opener));
                        assert!(manage.gap5_tools.is_none());
                        assert!(!manage.cancel_inline_confirm(&mut focus));
                    }
                }
            }
        }
    }
}

/// Filter before disambiguating labels. A hidden row must affect neither
/// the visible caption nor the registration used to validate a selection.
#[cfg(any(target_os = "linux", test))]
fn gap5_registered_choices(
    choices: Vec<runtime_ui::ToolOption>,
    registrations: &[client::runtime_config::CompatToolRegistration],
    current: Option<&str>,
    show_all: bool,
    default_available: bool,
) -> (Vec<runtime_ui::ToolOption>, Vec<client::runtime_config::CompatToolRegistration>) {
    use client::runtime_config::{compat_tool_registration, requires_compat_tool_registration};
    let mut visible_registrations = Vec::new();
    let choices: Vec<_> = choices.into_iter().filter(|opt| {
        let key = opt.value.as_deref();
        let listed = gap5_option_is_listed(opt, current, show_all);
        if !listed || (key == Some(client::DEFAULT_PROTON) && !default_available) { return false; }
        if requires_compat_tool_registration(key) {
            let Some(registration) = compat_tool_registration(registrations, key) else { return false };
            visible_registrations.push(registration.clone());
        }
        true
    }).collect();
    (choices, visible_registrations)
}

#[cfg(target_os = "linux")]
pub(crate) fn gap5_tool_choices(bp: &mut BigPicture, owner: model::SteamId, id: AppId,
    installed: Option<&model::InstalledGame>, app: &model::OwnedApp, show_all: bool) -> Gap5Tools {
    use client::runtime_config::compat_tool_registration;
    let global = client::proton_override();
    let (current, valid, choices, registrations, default_key, windows, observed) = if let Some(g) = installed {
        let snap = bp.manage.runtime.ensure_snapshot(id, g, Some(app));
        (snap.config.compat_tool.clone(), snap.resolution.selected_tool_valid, runtime_ui::tool_choices(
            snap.has_native_build, snap.has_windows_build, snap.default_tool_display.as_deref(), &snap.tools),
            snap.tool_registrations.as_slice(), snap.default_tool_key.as_deref(), snap.has_windows_build,
            snap.compat_catalog_observed)
    } else {
        let (native, windows) = gap5_metadata_builds(app);
        let (choices, registrations, default_key, observed) = bp.manage.runtime.metadata_tool_choices(owner, id, native, windows);
        (client::runtime_config::get(id).compat_tool, true, choices, registrations, default_key, windows, observed)
    };
    let default = compat_tool_registration(registrations, default_key).cloned();
    let (choices, visible_registrations) = gap5_registered_choices(
        choices, registrations, current.as_deref(), show_all, default.is_some(),
    );
    let initial_index = runtime_ui::tool_entry_index(&choices, current.as_deref(), valid).unwrap_or(0);
    let options = gap5_project_tool_labels(choices);
    let missing_runtime_entries = client::runtime_config::missing_properties_compat_runtime_entries(
        visible_registrations.iter().chain(default.iter())
            .filter_map(|registration| registration.dependency_app_ids()[1]),
    );
    Gap5Tools { owner, id, path: installed.map(|g| g.install_dir.clone()), current,
        properties_generation: 0, options, registrations: visible_registrations,
        catalog: Gap5Catalog { windows, observed, show_all, global, default, missing_runtime_entries, ..Default::default() },
        armed: false, initial_index }
}

/// Display-only labels. Never append these to the selectable value list.
#[cfg(target_os = "linux")]
pub(crate) fn gap5_unavailable_tool_rows(
    bp: &mut BigPicture, owner: model::SteamId, id: AppId, installed: Option<&model::InstalledGame>,
    app: &model::OwnedApp, show_all: bool,
) -> Vec<String> {
    let rows = if let Some(game) = installed {
        let snap = bp.manage.runtime.ensure_snapshot(id, game, Some(app));
        runtime_ui::snapshot_unavailable_tool_rows(snap, show_all)
    } else {
        let (native, windows) = gap5_metadata_builds(app);
        let current = client::runtime_config::get(id).compat_tool;
        bp.manage.runtime.metadata_unavailable_tool_rows(owner, id, native, windows, current.as_deref(), show_all)
    };
    rows.into_iter().map(|row| format!("{} - {}", row.label, row.reason)).collect()
}

#[cfg(target_os = "linux")]
pub(crate) fn invalidate_gap5_choice(bp: &mut BigPicture, id: AppId, installed: Option<&model::InstalledGame>) {
    bp.manage.runtime.invalidate();
    bp.compat_cache = None;
    #[cfg(target_arch = "aarch64")]
    {
        bp.odin_display_cache = None;
        if let Some(g) = installed { client::odin_display::forget_launch_preview(id,&g.install_dir); }
    }
    #[cfg(not(target_arch = "aarch64"))]
    let _ = (id,installed);
}

#[cfg(target_os = "linux")]
pub(crate) fn runtime_ui_show(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    id: AppId,
    installed: Option<&model::InstalledGame>,
    owned: Option<&model::OwnedApp>,
    busy: bool,
    y: &mut f32,
    left: f32,
    width: f32,
    external_tool_picker: bool,
) {
    if let Some(game) = installed {
        runtime_ui::show(bp, ui, f, id, game, owned, busy, y, left, width, external_tool_picker);
    } else if owned.is_some_and(|app| !app.is_dlc()) {
        // The calling Steam Properties page supplies its metadata-only Proton picker.
        // Runtime probes and opt-ins requiring an installed executable stay unavailable.
        runtime_ui::show_device_options(bp,ui,f,id,busy,y,left,width);
    }
}

pub(crate) fn dlc_rows<'a>(apps: impl Iterator<Item = &'a model::OwnedApp>, id: AppId) -> Vec<(AppId, String)> {
    let mut rows: Vec<_> = apps
        .filter(|d| d.is_dlc() && d.parent == Some(id))
        .map(|d| (d.app_id, d.name.clone()))
        .collect();
    rows.sort_by(|a, b| model::cmp_ignore_case(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

pub(crate) fn auto_update_label(mode: u8) -> &'static str {
    match mode {
        1 => t!("Only update when I launch it"),
        2 => t!("High priority: update before other games"),
        3 => t!("Always keep this game updated"),
        0 => t!("Use the global setting"),
        _ => t!("Unavailable"),
    }
}

pub(crate) fn background_dl_label(mode: u8) -> &'static str {
    match mode {
        1 => t!("Always allow"),
        2 => t!("Never allow"),
        _ => t!("Use the global setting"),
    }
}

pub(crate) fn remember_review_row(bp: &mut BigPicture, owner: model::SteamId, id: AppId, row: Id) {
    let scroll = *bp.scroller("page");
    bp.manage.review_origin = Some((owner, id, row, scroll));
    bp.manage.review_return = None;
}

// The host owns the page scroller; supply clearance, not new hit targets or scroll state.
pub(super) fn action_tail(scale: f32) -> f32 { 56.0 * scale }

pub(super) fn record_action_margin(ctx: &egui::Context, id: AppId, margin: f32) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(Id::unique(("installed-action-margin", id)), (frame, margin)));
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn move_review_margin(row_step: f32, scale: f32) -> f32 { row_step + 8.0 * scale }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn enter_move_cancel(bp: &mut BigPicture, cancel: Id) {
    // Only on entry. Never register a combined hit target or focus Confirm.
    bp.focus.take_press();
    bp.preferred = Some(cancel);
    bp.focus.current = Some(cancel);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
}

pub fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    ui.ctx().data_mut(|d| d.remove::<(u64, f32)>(Id::unique(("installed-action-margin", id))));
    let owner = f.app.state.steam_id;
    if let Some(gear) = bp.manage.gear_back.take() && gear.restore(bp, owner, id, f.now) {
        ui.ctx().request_repaint();
        return f.view.height();
    }
    if bp.manage.launch.as_ref().is_some_and(|draft| draft.app != id || draft.owner != owner) {
        bp.manage.launch = None;
        bp.osk.reset_focus();
    }
    let back = bp.manage.review_return.take().filter(|(who, app, _, _)|
        *who == owner && *app == id && bp.manage.app_id == Some(id));
    let top = if let Some((_, _, row, scroll)) = back {
        *bp.scroller("page") = scroll;
        bp.focus.take_press();
        bp.focus.current = Some(row);
        bp.focus.by_pointer = false;
        f.view.top() - scroll.pos
    } else { top };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let _=install::resume_retirement(bp,ui,f,id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.manage.confirm_uninstall || bp.manage.retire.is_some() {
        return install::retirement(bp,ui,f,top,id);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.is_steam_skin() && bp.manage.review.is_some()
        && let Some(h) = move_ui::show_modal(bp, ui, f, id)
    {
        return h;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if family_copy::show_block_sheet(bp, ui, f, id) {
        return f.view.height(); // No actionable Properties rows behind the sheet.
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let opened_copy = bp.installation(f.app,id).cloned().map(|g|{
        let volume=local::odin_storage::scanned_library(&g.library).ok(); (g,volume)
    });
    let height = if bp.is_steam_skin() {
        super::steam_ui::game_menus::draw_properties(bp, ui, f, top, id)
    } else {
        draw_aurora_properties(bp, ui, f, top, id)
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if bp.manage.confirm_uninstall {
        // Capture before a subsequent scan can nominate a different primary.
        // The original skin only opened its Cancel-default sheet in this pass.
        // The Steam Installed Files row captures its originally presented
        // copy in this same activation pass (not on the next confirmation).
        if bp.manage.native_review.is_none()
            && let Some((game, Some(volume))) = opened_copy.as_ref() {
            bp.manage.native_review = Some(GearUninstallRequest {
                owner:f.app.state.steam_id, app_id:game.app_id, install_dir:game.install_dir.clone(),
                library:game.library.clone(), volume:Some(volume.clone()),
            });
            bp.manage.bind_disclosed_uninstall(f,game);
        }
        let pending_receipt=install::resume_retirement(bp,ui,f,id);
        if bp.manage.retire.is_none() && !pending_receipt {
            bp.manage.retire=install::RetirePanel::open(bp,f,id,opened_copy,ui.ctx());
        }
        // Retain/unregister has its own read-only preview and separate grant.
        // It must not inherit a destructive worker grant.
        bp.manage.revoke_uninstall_grant();
        if bp.manage.retire.is_none() {
            bp.manage.cancel_inline_confirm(&mut bp.focus);
            f.actions.push(extensions::Action::Toast(t!("The original game library is unavailable. Reconnect its drive or mount the microSD card, then rescan libraries.").into()));
        }
        if bp.manage.retire.as_ref().is_some_and(install::RetirePanel::committed) {
            install::preserve_retirement_view(bp,ui.ctx());
        }
        ui.ctx().request_repaint();
    }
    if let Some((_, _, row, _)) = back && bp.focus.exists(row) {
        bp.focus.current = Some(row);
        bp.preferred = Some(row);
        // Only reveal when the restored opener is off-screen (e.g. a Detail
        // View BlockSheet handoff captured origin_scroll=0 before scrolling).
        let offscreen = bp.focus.focused().is_some_and(|(rect, _)| {
            !f.view.intersect(ui.clip_rect()).contains_rect(rect)
        });
        bp.focus.moved = offscreen;
    }
    height
}

/// Native review uses the normal warning and pills; only its disclosure scrolls.
/// Button row(s) stay inside the actual viewport, independent of the source page offset.
fn aurora_review_layout(view: Rect, s: f32, wanted: [f32; 2], text_h: f32) -> (Rect, Rect, [Rect; 2]) {
    let inset = (18.0 * s).min(view.width().min(view.height()) * 0.04);
    let room = view.shrink(inset);
    let w = room.width().min(880.0 * s);
    let pad = (20.0 * s).min(w * 0.07).min(room.height() * 0.07);
    let inner_w = (w - 2.0 * pad).max(1.0);
    let gap = (12.0 * s).min(inner_w * 0.08).min(room.height() * 0.05);
    let stack = wanted[0] + gap + wanted[1] > inner_w;
    let h = (72.0 * s).min(room.height() * 0.24);
    let actions_h = if stack { 2.0 * h + gap } else { h };
    let card_h = (2.0 * pad + text_h + gap + actions_h).min(room.height());
    let card = Rect::from_center_size(room.center(), vec2(w, card_h));
    let content = card.shrink(pad);
    let y = content.bottom() - actions_h;
    let cancel = Rect::from_min_size(pos2(content.left(), y), vec2(wanted[0].min(inner_w), h));
    let yes = if stack { pos2(content.left(), cancel.bottom() + gap) } else { pos2(cancel.right() + gap, y) };
    let yes = Rect::from_min_size(yes, vec2(wanted[1].min(inner_w), h));
    let body = Rect::from_min_max(content.min, pos2(content.right(), (y - gap).max(content.top())));
    (card, body, [cancel, yes])
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[allow(clippy::too_many_arguments)]
pub(super) fn steam_or_aurora_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    value: &str,
    selected: bool,
    danger: bool,
) -> super::focus::Hit {
    if f.is_steam_skin() {
        super::steam_ui::modals::zoo::zoo_action_row(
            ui,
            &mut bp.focus,
            id,
            rect,
            ui.clip_rect().intersect(f.view),
            Some(icon),
            label,
            value,
            selected,
            danger,
            f.s,
        )
    } else {
        compact_row(bp, ui, f, id, rect, icon, label, value)
    }
}

fn draw_aurora_review(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, game: &model::InstalledGame,
    name: &str, locked: Option<&str>) -> f32 {
    use super::steam_skin::SpPalette;
    use super::steam_ui::modals::zoo;

    let s = f.s;
    let id = game.app_id;
    let steam_skin = f.is_steam_skin();
    let view = f.view.intersect(ui.clip_rect());
    if !view.is_positive() { return f.view.height(); }
    let cancel = Id::unique(("bp-manage-uninst-cancel", id));
    let confirm = Id::unique(("bp-manage-uninst-go", id));
    let fresh = bp.manage.uninstall_focus.take() == Some(cancel);
    let escaped = !matches!(bp.focus.current, Some(row) if row == cancel || row == confirm);
    if !bp.manage.native_review.as_ref().is_some_and(|r| r.still_this_copy(f.app.state.steam_id,game)) {
        bp.manage.cancel_inline_confirm(&mut bp.focus);
        ui.ctx().request_repaint();
        return f.view.height();
    }
    if fresh || escaped {
        bp.focus.take_press();
        bp.focus.redirect_direction(cancel);
    }
    bp.preferred = Some(cancel);
    let labels = [t!("Cancel"), t!("Uninstall")];
    let wanted = labels.map(|label| paint::pill_width(ui, true, label, s));
    let (_, measure, _) = aurora_review_layout(view, s, wanted, view.height());
    let (title_ink, dim_ink, body_ink, warn_ink) = if steam_skin {
        (SpPalette::HIGH_EMPHASIS, SpPalette::GREYNEUTRAL_12, SpPalette::FIELD_LABEL, SpPalette::AMBER)
    } else {
        (f.t.text, f.t.text_dim, f.t.text, f.t.text_faint)
    };
    let texts = [
        (t!("Uninstall {name}?", name = name), w::font_bold(24.0 * s), title_ink),
        (t!("This deletes {size} from:", size = ui::bytes(game.size_on_disk)), w::font(18.0 * s), dim_ink),
        (game.install_dir.display().to_string(), w::font(18.0 * s), body_ink),
        (t!("Saves kept inside the game folder are deleted too. Steam Cloud saves aren't affected.").to_owned(),
            w::font(17.0 * s), warn_ink),
    ];
    let rows = texts.map(|(text, font, ink)| {
        let mut job = egui::text::LayoutJob::simple(text, font, ink, measure.width().max(1.0));
        job.wrap.break_anywhere = true;
        (ui.painter().layout_job(job), ink)
    });
    let gap = 6.0 * s;
    let total = rows.iter().map(|(galley, _)| galley.size().y).sum::<f32>() + 3.0 * gap;
    let (card, body, buttons) = aurora_review_layout(view, s, wanted, total);
    let mut dismissed_outside = false;
    if steam_skin {
        let chrome = zoo::paint_d01_modal_shell(ui, view, card, 1.0, s, !fresh);
        dismissed_outside = !fresh && chrome.dismissed_outside;
    } else {
        ui.painter().rect_filled(card, paint::radius(14.0 * s), f.t.surface);
        ui.painter().rect_stroke(card, paint::radius(14.0 * s), egui::Stroke::new(1.5 * s, f.t.danger),
            egui::StrokeKind::Inside);
    }
    let wheel = if ui.rect_contains_pointer(body) {
        ui.ctx().input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta.y))
    } else { 0.0 };
    let limit = (total - body.height()).max(0.0);
    let offset = &mut bp.manage.review_text_offset;
    let previous = if fresh { 0.0 } else { *offset };
    *offset = (previous + f.stick_scroll - wheel).clamp(0.0, limit);
    let p = ui.painter().with_clip_rect(body);
    let mut y = body.top() - *offset;
    for (galley, ink) in rows {
        let h = galley.size().y;
        p.galley(pos2(body.left(), y), galley, ink);
        y += h + gap;
    }
    let mut buttons_ui = ui.new_child(egui::UiBuilder::new().max_rect(view));
    if fresh { buttons_ui.disable(); }
    let mut activation = None;
    for (index, row) in [cancel, confirm].into_iter().enumerate() {
        let rect = buttons[index];
        let hit = if steam_skin {
            let icon = if index == 0 { icons::X } else { icons::TRASH };
            let enabled = index == 0 || locked.is_none();
            zoo::zoo_focus_button(
                &buttons_ui,
                &mut bp.focus,
                row,
                rect,
                view,
                Some(icon),
                labels[index],
                zoo::ZooButtonState::Idle,
                index == 1,
                enabled,
                s,
            )
        } else {
            let hit = bp.focus.item(&buttons_ui, row, rect, view, Place::Page);
            let kind = if index == 0 { Kind::Secondary } else if locked.is_some() { Kind::Muted } else { Kind::Danger };
            let shown = paint::pill(ui, &f.t, rect, Some(if index == 0 { icons::X } else { icons::TRASH }),
                labels[index], kind, &hit, s, None);
            if hit.focused { bp.focus.ring_around_clipped(shown, 36.0 * s, view); }
            hit
        };
        if !fresh && !escaped && hit.activated && view.contains_rect(rect) { activation = Some(row); }
    }
    if dismissed_outside || activation == Some(cancel) {
        bp.manage.cancel_inline_confirm(&mut bp.focus);
        ui.ctx().request_repaint();
    } else if activation == Some(confirm) && bp.focus.last_dir.is_none()
        && super::handoff::focused(ui.ctx()) {
        if let Some(reason) = locked { notify_locked(bp, f, reason); }
        else {
            let ctx = ui.ctx().clone();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let started = bp.manage.take_disclosed_uninstall(f,game).is_some_and(|review|
                with_library(f.app, f.actions, |lib,cx| lib.start_uninstall_bg(cx,ctx,game.clone(),name.to_owned(),review))
                    .unwrap_or(false));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let started = with_library(f.app, f.actions, |lib, cx|
                lib.start_uninstall_bg(cx, ctx, game.clone(), name.to_owned())).unwrap_or(false);
            if started { bp.manage.clear_uninstall_review(); bp.back(f.now); }
            else { bp.manage.cancel_inline_confirm(&mut bp.focus); }
            ui.ctx().request_repaint();
        }
    }
    f.view.height()
}

fn draw_aurora_properties(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, id: AppId) -> f32 {
    let s = f.s;
    let (c_text, c_dim, c_faint, c_play, c_away) =
        (f.t.text, f.t.text_dim, f.t.text_faint, f.t.play, f.t.away);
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
    // Unscoped sync/rollback and destructive local actions remain default-copy only.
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
    bp.manage.observe_local_scan_rev(f.app.local_rev);
    bp.manage.refresh_if_needed(id, installed.as_ref(), &f.app.local.libraries, op_busy);
    if bp.manage.arm_gear_uninstall_review(f.app.state.steam_id, id, installed.as_ref().filter(|_| !secondary)) {
        bp.manage.uninstall_focus = Some(Id::unique(("bp-manage-uninst-cancel", id)));
        bp.manage.gear_origin = super::steam_ui::game_menus::GearReturn::take(ui.ctx(), f.app.state.steam_id, id);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(game) = installed.as_ref() { bp.manage.bind_disclosed_uninstall(f,game); }
    }

    if bp.manage.confirm_uninstall {
        if let Some(game) = installed.as_ref() {
            let reason = if running || f.app.state.launching == Some(id) { Some(t!("Close the game first.")) }
                else if snap.uninstalling { Some(t!("Uninstalling…")) }
                else if op_busy || launch_pending { Some(busy_message()) } else { None };
            return draw_aurora_review(bp, ui, f, game, &name, reason);
        }
        bp.manage.cancel_inline_confirm(&mut bp.focus);
    }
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
    if retry_show(bp, ui, f, id, snap.verify_report.is_some_and(|(_, _, healthy)| !healthy), op_busy, &mut y, width) {
        return y - top;
    }

    let fav_id = Id::unique(("bp-manage-fav", id));
    bp.preferred = Some(fav_id);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if installed.is_none() && !op_busy && !launch_pending
        && install::entry(bp, ui, f, id, &mut y, width)
    {
        return y - top;
    }

    // ---- General & Quick toggles ----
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
        bp.manage.launch = Some(LaunchEdit::new(id, f.app.state.steam_id, text));
        ui.ctx().request_repaint();
    }
    y += row_step;

    let language_owner = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo);
    let proven_language = bp.manage.proven_language(owned.as_ref(),installed.as_ref(),language_owner);
    if !snap.language.is_empty() || proven_language.is_some() || owned.as_ref().is_some_and(|app| {
        !app.supported_languages.is_empty() || !client::game_language::choices(app).is_empty()
    }) {
        let target = if snap.language.is_empty() { proven_language.as_deref() } else { Some(snap.language.as_str()) };
        let status = if snap.language.is_empty() {
            target.map_or_else(|| t!("Keep game language").to_owned(), |key| super::game_language::label(key).into_owned())
        } else {
            let selected = client::game_language::canonical_token(&snap.language);
            let verdict = if selected.is_some() && selected == proven_language { t!("Installed") }
                else if bp.manage.language_available(owned.as_ref(),installed.as_ref(),language_owner,&snap.language) == Some(false) { t!("Unavailable") }
                else { t!("Pending") };
            format!("{} / {verdict}", super::game_language::label(&snap.language))
        };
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
        super::identity::request_family_display_repaint(ui.ctx(), &f.app.state, id);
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
            bp.set_family_copy_panel(ui.ctx(), &f.app.state, key, !open);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { bp.manage.family_details = (!open).then_some(key); }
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
            let source = super::screens::workshop::management_row_id(owner, id);
            let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            let full = f.view.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
            if compact_row(bp, ui, f, source, row,
                icons::CUBE, t!("View subscribed items"), t!("Workshop")).activated
                && full.contains_rect(row)
            {
                super::screens::workshop::open_subscribed(bp, ui, f, id, source);
            }
            y += row_step;
        }
    }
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
                false,
            );
        }
        #[cfg(not(target_os = "linux"))]
        let _ = g;
    }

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
        y = paint::wrapped(ui.painter(), pos2(left, y), if client::STANDALONE_ARM && !f.app.demo { t!("Moving and uninstalling use the default copy.") }
                else { t!("Cloud management, moving and uninstalling use the default copy.") },
            w::font(19.0 * s), c_dim, width, usize::MAX).bottom() + 16.0 * s;
    }
    if (!secondary || (client::STANDALONE_ARM && !f.app.demo))
        && owned.as_ref().and_then(|o| o.cloud.as_ref()).is_some() {
        y += 14.0 * s;
        heading(ui, f, &mut y, t!("Steam Cloud"));
        let live = (!f.app.demo || crate::demo::mock_cloud_active()) && crate::offline_ui::cloud_live(&f.app.state);
        let pending = f.app.state.cloud_pending.contains(&id);
        // The raw queue can include an unverified record. Only advertise a
        // replay action for an item confirmed by the current account's engine.
        let owned_pending = f.app.state.cloud_pending_owned.contains(&id);
        let global_on = f.app.prefs.cloud;
        let cloud_on = !snap.cloud_off;
        let frame = ui.ctx().cumulative_frame_nr();
        let scoped_copy = client::STANDALONE_ARM && !f.app.demo;
        let syncing = f.app.state.cloud_syncing.contains(&id);
        let can_auto_check = global_on && cloud_on && live && !launch_pending && !op_busy && !running
            && f.app.state.launching != Some(id) && f.app.state.restoring.is_none()
            && !bp.direct_home_manage(id) && !syncing;
        let selection = installed.as_ref().filter(|_| live && scoped_copy).and_then(|g|
            client::CloudReportSource::capture(f.app.state.steam_id, f.app.state.launch_epoch, id, &g.install_dir));
        bp.manage.cloud_selection.select(selection, bp.page_since.to_bits(), frame);
        let activity = bp.manage.cloud_selection.activity(
            &f.app.state, id, live && scoped_copy,
            launch_pending || running || f.app.state.launching == Some(id) || f.app.state.restoring.is_some(),
        );
        let mut checking = false;
        if can_auto_check {
            if !scoped_copy {
                if let Some(g) = &installed && !bp.manage.cloud_checked && !f.app.state.cloud.contains_key(&id) {
                    bp.manage.cloud_checked = true;
                    checking = true;
                    if let Some(cmd) = f.app.state.cloud_recheck_command(id, g.install_dir.clone()) { f.app.client.send(cmd); }
                }
            } else {
                checking = bp.manage.cloud_selection.start(&f.app.client, &f.app.state, frame, true);
            }
        }
        checking |= bp.manage.cloud_selection.waiting(&f.app.state);
        let scoped = bp.manage.cloud_selection.report(&f.app.state).map(|(read, r)| (read, r.clone()));
        let report = if !scoped_copy { f.app.state.cloud.get(&id).cloned() }
            else { scoped.as_ref().map(|(_, r)| r.clone()) };
        let unchanged = !scoped_copy || bp.manage.cloud_selection.ready(frame);
        let touch_scope = bp.manage.cloud_selection.touch_scope(scoped_copy, scoped.as_ref().map(|(read, _)| *read));
        let cloud_row_id = |tag| cloud_properties_row_id(tag, id, touch_scope);

        let retry_failed = bp.manage.cloud_selection.failed_request(&f.app.state);
        if live && scoped_copy && ((bp.manage.cloud_selection.source().is_some() && !unchanged) || checking || activity.locks_actions()
            || (can_auto_check && bp.manage.cloud_selection.waiting_for_busy_retry(&f.app.state))) {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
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
        .activated && !activity.locks_actions() && !syncing
        {
            with_library(f.app, f.actions, |lib, cx| lib.set_game_cloud(cx, id, !cloud_on));
        }
        y += row_step;

        // Use the same post-reducer display evidence as the Steam Properties
        // form. A cached app report or configured quota is not a measured
        // cloud capacity, and unknown timestamps must not become "just now".
        let wall_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let displayed = crate::builtin::library::Library::current_cloud_property_report(
            &f.app.state, id, report.as_ref(),
        );
        let notice = crate::builtin::library::Library::cloud_property_notice(
            live, checking || syncing, pending, displayed, wall_now,
        ).or_else(|| activity.message().map(str::to_owned));
        let attention = notice.is_some() || retry_failed;
        let summary = if let Some(reason) = activity.message().filter(|_| activity.locks_actions()) {
            reason.to_owned()
        } else if retry_failed {
            t!("Retry cloud verification").to_string()
        } else if live && installed.is_some() && scoped_copy && bp.manage.cloud_selection.source().is_none() {
            t!("The selected game installation is unavailable.").to_string()
        } else if owned_pending && !live {
            t!("Offline saves are queued. Reconnect to reconcile before uploading.").to_string()
        } else if let Some(summary) = notice {
            summary
        } else if !global_on {
            t!("Automatic Steam Cloud sync is off in Settings.").to_string()
        } else {
            cloud_display_summary(displayed, wall_now)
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
            let cloud_locked = !unchanged || checking || activity.locks_actions() || !live || launch_pending || syncing || op_busy || running
                || f.app.state.launching == Some(id) || f.app.state.restoring.is_some();
            let cloud_locked_msg = || {
                if let Some(reason) = activity.message().filter(|_| activity.locks_actions()) {
                    reason
                } else if running {
                    t!("Close the game first.")
                } else if checking || syncing {
                    t!("Syncing…")
                } else if !live {
                    t!("Go online to sync Steam Cloud saves.")
                } else {
                    busy_message()
                }
            };
            let retry_check = retry_failed || report.as_ref().is_some_and(|r| !r.errors.is_empty() || r.review_changed);
            let check_label = if retry_check { t!("Retry cloud verification") } else { t!("Refresh cloud files") };
            let (_, refresh) = button(
                bp, ui, f, cloud_row_id("bp-manage-cloud-check"), pos2(left, y), 0.0,
                Some(icons::REFRESH), check_label,
                if cloud_locked { Kind::Muted } else { Kind::Secondary }, None,
            );
            if refresh.activated {
                if cloud_locked {
                    notify_locked(bp, f, cloud_locked_msg());
                } else if !scoped_copy {
                    if let Some(cmd) = f.app.state.cloud_recheck_command(id, g.install_dir.clone()) { f.app.client.send(cmd); }
                } else {
                    bp.manage.cloud_selection.start(&f.app.client, &f.app.state, frame, false);
                }
            }
            y += 88.0 * s;
            let cloud_locked = cloud_locked || (refresh.activated && !cloud_locked);
            let sync_label = if syncing {
                t!("Syncing…")
            } else if running {
                t!("Close the game first.")
            } else if owned_pending {
                t!("Reconcile offline saves")
            } else {
                t!("Sync now")
            };
            let mut sync_activated = false;
            let mut bx = left;
            if !secondary {
                let (r, sync_hit) = button(
                    bp,
                    ui,
                    f,
                    cloud_row_id("bp-manage-cloud-sync"),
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
                        if !scoped_copy {
                            f.app.client.send(Command::CloudSync {
                                app_id: id,
                                install_dir: g.install_dir.clone(),
                                mode: client::cloud::Mode::Sync,
                                keep_local: vec![],
                                keep_cloud: vec![],
                                then_launch: None,
                            });
                        } else if bp.manage.cloud_selection.request_manual_sync(&f.app.client, &f.app.state, frame) {
                            ui.ctx().request_repaint();
                        } else {
                            notify_locked(bp, f, t!("The selected game installation is unavailable."));
                        }
                    }
                }
                sync_activated = sync_hit.activated;
                bx = r.right() + 16.0 * s;
            }
            let cloud_locked = cloud_locked || sync_activated;
            if let Some(rep) = report.as_ref().filter(|r| !r.conflicts.is_empty() && r.errors.is_empty() && r.review.is_some()) {
                let (_, review_hit) = button(
                    bp,
                    ui,
                    f,
                    cloud_row_id("bp-manage-cloud-review"),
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
                        if !scoped_copy {
                            bp.cloud_conflict.open_manual(f.app.state.steam_id, id, g.install_dir.clone(), rep.clone(), drive, frame);
                        } else if let Some((source, (read, _))) = bp.manage.cloud_selection.source().cloned().zip(scoped.as_ref()) {
                            bp.cloud_conflict.open_manual_scoped(&f.app.state, source, *read, rep, drive, bp.page_since.to_bits(), frame);
                        }
                        ui.ctx().request_repaint();
                    }
                }
            }
            y += 88.0 * s;
            if !secondary && let Some(app) = &owned && app.app_id == id
                && f.app.state.phase == client::state::Phase::LoggedIn && !f.app.demo
                && let Some(receipt) = client::cloud::latest_backup(id, f.app.state.steam_id) {
                // Rollback is local; offline alone is not a reason to block it.
                let rollback_locked = checking || syncing || launch_pending || op_busy || running
                    || f.app.state.launching == Some(id) || f.app.state.restoring.is_some()
                    || refresh.activated || sync_activated;
                let (_, restore_hit) = button(
                    bp,
                    ui,
                    f,
                    cloud_row_id("bp-manage-cloud-rollback"),
                    pos2(left, y),
                    0.0,
                    Some(icons::REFRESH),
                    t!("Restore last rollback backup"),
                    if rollback_locked { Kind::Muted } else { Kind::Secondary },
                    None,
                );
                if restore_hit.activated {
                    if rollback_locked {
                        notify_locked(bp, f, if running { t!("Close the game first.") } else { busy_message() });
                    } else {
                        match client::cloud::restore_backup_for_game(
                            &receipt, f.app.state.steam_id, app, &g.install_dir, &f.app.local.steam_root,
                        ) {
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
                let conflict_line = format!("{} · {}",
                    i18n::counts::CONFLICT_REVIEW.format(rep.conflicts.len() as u64), drive.label());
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
    // ---- Updates & Betas ----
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
        let next = match snap.auto_update { 0 => 1, 1 => 3, 3 => 2, _ => 0 };
        if let Some(owner) = super::identity::viewer(&f.app.state).filter(|_| !f.app.demo) {
            with_library(f.app, f.actions, |lib, cx| {
                lib.compare_game_auto_update(cx.state, owner, id, snap.auto_update, next);
            });
        }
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

    // Public / passwordless betas.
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
                    ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.surface);
                    ui.painter().rect_stroke(
                        panel,
                        paint::radius(14.0 * s),
                        egui::Stroke::new(1.5 * s, f.t.accent.gamma_multiply(0.65)),
                        egui::StrokeKind::Inside,
                    );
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
    // ---- DLC ----
    sync_dlc_draft(bp,f,id,installed.as_ref(),&snap,false,ui.ctx().cumulative_frame_nr());
    let dlcs = f.app.state.apps.as_ref().map(|apps| dlc_rows(apps.values(), id)).unwrap_or_default();
    if !dlcs.is_empty() {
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
            let on=bp.manage.dlc_draft.as_ref().map_or(!snap.disabled_dlc.contains(&dlc_id),|d|d.desired(dlc_id,is_installed,has_content,installed.is_some()));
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
                toggle_dlc_draft(bp,dlc_id,!on);
            }
            y += row_step;
        }
        if let Some(g) = &installed {
            let dlc_apply_id = Id::unique(("bp-manage-dlc-apply", id));
            let can_confirm=bp.manage.frozen_dlc.as_ref().is_some_and(FrozenDlcReview::has_choices);
            let local_only=can_confirm && bp.manage.frozen_dlc.as_ref().is_some_and(|r|!r.has_file_changes());
            let dlc_label = if snap.dlc_pending { t!("Download requested") } else if defer_copy {
                t!("Busy")
            } else if offline_apply {
                t!("Go online to apply changes")
            } else if bp.manage.dlc_plan.is_some() && bp.manage.frozen_dlc.is_none() {
                t!("Unavailable")
            } else if local_only {
                t!("Save")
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
                ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.surface);
                ui.painter().rect_stroke(
                    panel,
                    paint::radius(14.0 * s),
                    egui::Stroke::new(1.5 * s, f.t.accent.gamma_multiply(0.65)),
                    egui::StrokeKind::Inside,
                );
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
                let mut summary = format!(
                    "{} {} ({}) · {} {} ({})",
                    t!("Install"),
                    plan.to_install.len(),
                    ui::bytes(plan.add_bytes),
                    t!("Remove"),
                    plan.to_remove.len(),
                    ui::bytes(plan.remove_bytes),
                );
                if let Some(frozen)=bp.manage.frozen_dlc.as_ref() {
                    let count=frozen.preference_only_count();
                    if count!=0 { summary.push_str(&format!(" · {}",dlc_preference_only_note(count))); }
                } else if !snap.dlc_pending {
                    summary=dlc_review_failed_note().into();
                }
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
                bp.preferred = Some(cancel_id);
                apply_uninstall_focus(&mut bp.manage.restore_focus, cancel_id, &mut bp.preferred, &mut bp.focus.current);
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
                    if defer_copy || offline_apply || snap.dlc_pending || !can_confirm { Kind::Muted } else { Kind::Primary },
                    None,
                );
                if cancel.activated {
                    bp.manage.cancel_inline_confirm(&mut bp.focus);
                    ui.ctx().request_repaint();
                } else if confirm.activated {
                    if defer_copy || snap.dlc_pending {
                        notify_locked(bp, f, busy_message());
                    } else if offline_apply {
                        notify_locked(bp, f, t!("Go online to apply changes"));
                    } else if bp.manage.frozen_dlc.is_none() {
                        notify_locked(bp, f, dlc_review_failed_note());
                    } else if !can_confirm {
                        notify_locked(bp, f, t!("No DLC changes to apply."));
                    } else {
                        confirm_frozen_dlc(bp,f,g);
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
                    if defer_copy || snap.dlc_pending {
                        notify_locked(bp, f, busy_message());
                    } else if offline_apply {
                        notify_locked(bp, f, t!("Go online to apply changes"));
                    } else {
                        let plan=review_dlc(bp,f,id,g,owned.as_ref(),&dlcs,&snap);
                        remember_review_row(bp, f.app.state.steam_id, id, dlc_apply_id);
                        bp.manage.dlc_plan = Some(plan);
                        bp.manage.restore_focus = Some(Id::unique(("bp-manage-dlc-cancel", id)));
                        ui.ctx().request_repaint();
                    }
                }
                y += 92.0 * s;
            }
        }
    }

    // ---- Installed files: Verify, Move, Uninstall ----
    if let Some(g) = installed {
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
        if secondary {
            if secondary_copy_selected(bp, f, id) {
                install::secondary_retirement_row(bp, ui, f, id, &mut y, width);
            }
            return y - top + 32.0 * s;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        move_ui::show(bp, ui, f, &g, op_busy, &mut y, left, width);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        // Move between library folders when more than one library exists.
        // Same-filesystem moves are instant renames even with low free space, so
        // show free space as advisory and let `MoveGame` make the authoritative check.
        if !bp.manage.move_targets.is_empty() {
            let targets = bp.manage.move_targets.clone();
            let labels = move_drive_labels(targets.iter().map(|(path, _)| path.as_path()));
            for ((dest, free), caption) in targets.into_iter().zip(labels) {
                let free_str = free.map(|b| t!("{free} free", free = ui::bytes(b))).unwrap_or_else(|| "—".into());
                let label = t!("Move to {path}", path = caption);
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
                            bp.focus.moved = true;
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
                            bp.focus.moved = true;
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
                ui.painter().rect_filled(panel, paint::radius(14.0 * s), f.t.danger.gamma_multiply(0.10));
                ui.painter().rect_stroke(
                    panel,
                    paint::radius(14.0 * s),
                    egui::Stroke::new(1.5 * s, f.t.danger.gamma_multiply(0.55)),
                    egui::StrokeKind::Inside,
                );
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
                let confirm_id = Id::unique(("bp-manage-clean-confirm", id));
                let (confirm_rect, confirm) = button(
                    bp,
                    ui,
                    f,
                    confirm_id,
                    confirm_pos,
                    0.0,
                    Some(icons::TRASH),
                    confirm_label,
                    if cleanup_locked || plan.targets.is_empty() { Kind::Muted } else { Kind::Danger },
                    None,
                );
                if bp.focus.current == Some(cancel_id) || bp.focus.current == Some(confirm_id) {
                    record_action_margin(ui.ctx(), id, action_tail(s) + (confirm_rect.top() - r.top()).abs());
                }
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
                remember_review_row(bp, f.app.state.steam_id, id, uninst_id);
                bp.manage.native_review = Some(GearUninstallRequest::for_copy(f.app.state.steam_id, &g));
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                bp.manage.bind_disclosed_uninstall(f,&g);
                bp.manage.confirm_uninstall = true;
                bp.manage.uninstall_focus = Some(cancel_id);
                ui.ctx().request_repaint();
            }
        }
        if bp.focus.current.or(bp.preferred) == Some(uninst_id) {
            record_action_margin(ui.ctx(), id, action_tail(s));
        }
        y += 90.0 * s;
    } else {
        bp.manage.uninstall_focus = None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { bp.manage.review = None; bp.manage.next_focus = None; }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = bp.focus.item(ui, Id::unique(("bp-manage-spacer", id)), Rect::NOTHING, Rect::NOTHING, Place::Page);
    }

    y - top + action_tail(s)
}

/// Apply a deferred uninstall focus handoff on the frame where `target` is
/// actually registered, so `Focus::end` never falls back to the top of the page.
pub(crate) fn apply_uninstall_focus(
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
    fn w28_move_cancel_reveals_adjacent_confirm_without_arming_it() {
        use super::super::focus::{Place, Scroller};
        use super::super::steam_skin_switch::ActiveSkin;
        use super::super::steam_ui::game_menus::general_reveal_margin;
        use egui::{Id, Rect, pos2, vec2};
        let app = 42u32;
        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            for (physical, dpi) in [((1280.0, 720.0), 1.0), ((1920.0, 1080.0), 1.5)] {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(physical.0/dpi, physical.1/dpi));
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.set_pixels_per_point(dpi);
                let mut bp = super::BigPicture::default();
                bp.skin.set_skin(skin);
                bp.sync_skin_with_ctx(&ctx);
                let s = 1.0;
                let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(screen.right(), screen.bottom()-56.0*s));
                let cancel = Id::unique(("move-cancel", app));
                let confirm = Id::unique(("move-confirm", app, "EG8Y7"));
                let row_h = 58.0*s;
                let step = row_h + 8.0*s;
                // The previous opener was on screen, but the newly expanded block is not.
                let row = Rect::from_min_size(pos2(12.0, view.bottom()-8.0*s), vec2(420.0, row_h));
                let next = row.translate(vec2(0.0, step));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, true);
                    super::enter_move_cancel(&mut bp, cancel);
                    assert!(bp.focus.moved && !bp.focus.by_pointer);
                    assert!(!bp.focus.take_press(), "an opener press must not cancel or confirm the review");
                    super::record_action_margin(&ctx, app, super::move_review_margin(step, s));
                    let a = bp.focus.item(ui, cancel, row, view, Place::Page);
                    let b = bp.focus.item(ui, confirm, next, view, Place::Page);
                    assert!(!a.activated && !b.activated);
                    bp.focus.end(&[cancel], confirm);
                    assert_eq!(bp.focus.current, Some(cancel));
                    assert_eq!(bp.focus.focused().unwrap().0, row);
                    let margin = general_reveal_margin(&ctx, &super::Page::GameManage(app)).unwrap();
                    assert_eq!(general_reveal_margin(&ctx, &super::Page::GameManage(app+1)), None);
                    let mut sc = Scroller::default();
                    let top = row.top() - view.top();
                    sc.reveal(top, top + row.height(), view.height(), margin);
                    sc.clamp(next.bottom()-view.top()+super::action_tail(s), view.height());
                    for r in [row, next] {
                        assert!(view.contains_rect(r.translate(vec2(0.0, -sc.target))));
                    }
                });
                textures.finish(&mut out);
                let mut out = ctx.run_ui(Default::default(), |_| {
                    assert_eq!(general_reveal_margin(&ctx, &super::Page::GameManage(app)), None);
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w28_installed_last_row_has_scroll_room_at_both_densities() {
        use super::super::focus::Scroller;
        for (physical_h, dpi) in [(720.0, 1.0), (1080.0, 1.5)] {
            for s in [0.8, 1.0, 1.5] {
                let tail = super::action_tail(s);
                assert!(tail >= 56.0*s);
                let view = physical_h / dpi - 112.0*s;
                for end in [view-8.0*s, view+8.0*s, view+380.0*s] {
                    let mut sc = Scroller::default();
                    sc.reveal(end-48.0*s, end, view, tail);
                    sc.clamp(end+tail, view);
                    assert!(end-sc.target <= view-tail+0.001);
                }
            }
        }
    }
    #[test]
    fn wave21b_review_footer_and_disclosure_fit_at_both_densities() {
        use egui::{Rect, pos2, vec2};
        for (w,h) in [(1280.0,720.0),(1920.0,1080.0),(420.0,600.0)] {
            for dpi in [1.0,1.5] {
                let view = Rect::from_min_size(pos2(5.0,45.0),vec2(w/dpi,h/dpi-80.0));
                let (card,body,[cancel,yes]) = super::aurora_review_layout(view,1.0,[150.0,250.0],4000.0);
                assert!(view.contains_rect(card) && card.contains_rect(body));
                assert!(card.contains_rect(cancel) && card.contains_rect(yes));
                assert!(body.height() > 0.0 && body.bottom() < cancel.top());
                assert!(!cancel.intersects(yes));
            }
        }
    }

    #[test]
    fn wave21b_cancel_discards_changed_draft_and_never_saves_an_unchanged_one() {
        let mut state = super::ManageState::default();
        let mut focus = super::Focus::default();
        let draft = super::LaunchEdit::new(42, 7, "original".into());
        assert!(draft.submitted(7, 42).is_none());
        let mut draft = super::LaunchEdit::new(42, 7, "original".into());
        draft.text.push_str(" discard me");
        state.launch = Some(draft);
        assert!(state.cancel_inline_confirm(&mut focus));
        assert!(state.launch.is_none());
        assert_eq!(focus.current, Some(egui::Id::unique(("bp-launch-options", 42u32))));
    }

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
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let mut out1 = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, fav_id, Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            focus.item(ui, uninst_id, Rect::from_min_size(pos2(0.0, 1400.0), vec2(260.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            // Activation schedules focus for next frame without clobbering focus.current yet.
            pending = Some(cancel_id);
            let assigned = focus.end(&[preferred.unwrap()], tab_id);
            assert!(!assigned, "must not reassign focus to top-of-page preferred item on activation frame");
            assert_eq!(focus.current, Some(uninst_id));
        });
        textures.finish(&mut out1);

        // Frame 2: inline uninstall confirmation renders cancel_id & go_id; deferred handoff focuses cancel_id.
        preferred = Some(fav_id);
        let mut out2 = ctx.run_ui(Default::default(), |ui| {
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
        textures.finish(&mut out2);

        // Frame 3 & 4: cancelling restores focus to uninst_id without jumping to fav_id.
        pending = Some(uninst_id);
        preferred = Some(fav_id);
        let mut out3 = ctx.run_ui(Default::default(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, fav_id, Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 50.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            super::apply_uninstall_focus(&mut pending, uninst_id, &mut preferred, &mut focus.current);
            focus.item(ui, uninst_id, Rect::from_min_size(pos2(0.0, 1400.0), vec2(260.0, 64.0)), Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), Place::Page);
            let assigned = focus.end(&[preferred.unwrap()], tab_id);
            assert!(assigned);
            assert_eq!(focus.current, Some(uninst_id));
        });
        textures.finish(&mut out3);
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
        for tab in super::GamePropertiesTab::ALL {
            assert!(!tab.label().trim().is_empty());
        }
        assert_eq!(super::GamePropertiesTab::ALL.len(), 11);
        assert!(!super::busy_message().trim().is_empty());
    }

    #[test]
    fn manage_state_defaults_to_general_tab_and_switches_to_installed_files_on_uninstall_cancel() {
        use super::super::focus::Focus;

        let mut focus = Focus::default();
        let mut state = super::ManageState {
            app_id: Some(70300),
            property_tab: super::GamePropertiesTab::Compatibility,
            confirm_uninstall: true,
            ..Default::default()
        };
        assert!(state.cancel_inline_confirm(&mut focus));
        assert_eq!(state.property_tab, super::GamePropertiesTab::InstalledFiles);
        assert!(!state.confirm_uninstall);
    }

    #[test]
    fn m29yn_betas_reopen_and_same_size_manifest_refresh_within_10s() {
        let dir = tempfile::tempdir().unwrap();
        let lib_a = dir.path().join("lib_a");
        let lib_b = dir.path().join("lib_b");
        let apps_a = lib_a.join("steamapps");
        let apps_b = lib_b.join("steamapps");
        let install_a = apps_a.join("common").join("SampleGame");
        let install_b = apps_b.join("common").join("SampleGame");
        std::fs::create_dir_all(&install_a).unwrap();
        std::fs::create_dir_all(&install_b).unwrap();

        let acf_a = apps_a.join("appmanifest_42.acf");
        let acf_b = apps_b.join("appmanifest_42.acf");
        let v1 = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"1001\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"alpha\"\n\t}\n}\n";
        let v2 = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"1002\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"bravo\"\n\t}\n}\n";
        let v3 = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"1003\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"\"\n\t}\n}\n";
        let vb = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"2001\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"nightly\"\n\t}\n}\n";
        assert_eq!(v1.len(), v2.len(), "regression requires identical manifest byte length");
        std::fs::write(&acf_a, v1).unwrap();
        std::fs::write(&acf_b, vb).unwrap();

        let make_copy = |library: &std::path::Path, install_dir: &std::path::Path| model::InstalledGame {
            app_id: 42,
            name: "SampleGame".into(),
            library: library.to_path_buf(),
            install_dir: install_dir.to_path_buf(),
            size_on_disk: 8192,
            last_updated: Some(1_700_000_000),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let copy_a = make_copy(&lib_a, &install_a);
        let copy_b = make_copy(&lib_b, &install_b);
        let libs = vec![lib_a.clone(), lib_b.clone()];

        let mut state = super::ManageState::default();
        state.refresh_if_needed(42, Some(&copy_a), &libs, false);
        state.refresh_betas_manifest_on_entry(42, Some(&copy_a), &libs, false, (100, 1), 10);
        assert_eq!(state.installed_build, (1001, "alpha".into()));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_a)), Some((1001, "alpha")));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_b)), None, "must not bind copy_a build to copy_b");

        // Overwrite manifest with same InstalledGame size_on_disk, same last_updated,
        // and identical manifest byte length well within the 10s cache window.
        std::fs::write(&acf_a, v2).unwrap();
        state.refresh_if_needed(42, Some(&copy_a), &libs, false);
        assert_eq!(state.installed_build, (1002, "bravo".into()));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_a)), Some((1002, "bravo")));

        // Exit Betas (tab switch / subpage return within 10s) and re-enter after manifest change.
        state.clear_betas_visit();
        std::fs::write(&acf_a, v3).unwrap();
        state.refresh_betas_manifest_on_entry(42, Some(&copy_a), &libs, false, (100, 2), 14);
        assert_eq!(state.installed_build, (1003, "public".into()));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_a)), Some((1003, "public")));

        // Switching to copy_b immediately invalidates copy_a's cached reading.
        state.refresh_betas_manifest_on_entry(42, Some(&copy_b), &libs, false, (100, 2), 15);
        assert_eq!(state.installed_build, (2001, "nightly".into()));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_b)), Some((2001, "nightly")));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_a)), None);

        // Removing the manifest fails closed within 10s instead of reusing stale build/branch.
        std::fs::remove_file(&acf_b).unwrap();
        state.refresh_if_needed(42, Some(&copy_b), &libs, false);
        assert_eq!(state.installed_build, (0, "public".into()));
        assert_eq!(state.installed_build_for_copy(42, Some(&copy_b)), None);
    }

    #[test]
    fn m29yd_download_finished_and_local_scan_rev_invalidate_installed_depots_without_10s_wait() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().to_path_buf();
        let steamapps = lib.join("steamapps");
        std::fs::create_dir_all(&steamapps).unwrap();
        let manifest_path = steamapps.join("appmanifest_4242.acf");
        let write_manifest = |depots: &[(u32, u64, u64, Option<u32>)]| {
            let mut body = String::from("\"AppState\"\n{\n\t\"appid\"\t\"4242\"\n\t\"buildid\"\t\"1001\"\n\t\"InstalledDepots\"\n\t{\n");
            for &(depot, manifest, size, dlc) in depots {
                body.push_str(&format!("\t\t\"{depot}\"\n\t\t{{\n\t\t\t\"manifest\"\t\"{manifest}\"\n\t\t\t\"size\"\t\"{size}\"\n"));
                if let Some(dlc_id) = dlc {
                    body.push_str(&format!("\t\t\t\"dlcappid\"\t\"{dlc_id}\"\n"));
                }
                body.push_str("\t\t}\n");
            }
            body.push_str("\t}\n}\n");
            std::fs::write(&manifest_path, body).unwrap();
        };
        let game = model::InstalledGame {
            app_id: 4242,
            name: "FixtureGame".into(),
            library: lib.clone(),
            install_dir: steamapps.join("common").join("FixtureGame"),
            size_on_disk: 9_216,
            last_updated: Some(1_700_000_000),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        write_manifest(&[(100, 11, 8_192, None), (101, 21, 1_024, Some(5001))]);

        let mut bp = super::super::BigPicture::default();
        let libraries = vec![lib.clone()];
        bp.manage.observe_local_scan_rev(1);
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 1);
        assert!(bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5001) && d.size == 1_024));
        assert!(!bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5002)));

        // Truly unchanged manifest and metadata still use the existing 10s cache.
        bp.manage.observe_local_scan_rev(1);
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 1, "steady frames stay cached inside 10s window");

        // Unrelated app DownloadFinished must not invalidate app 4242's cache.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut actions = Vec::new();
        bp.on_event(
            &client::Event::DownloadFinished { app_id: 9999, notice: None, result: Ok(String::new()) },
            &client,
            7,
            &mut actions,
        );
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 1);

        // DownloadFinished for app 4242 invalidates immediately without waiting 10s.
        write_manifest(&[
            (100, 11, 8_192, None),
            (101, 21, 1_024, Some(5001)),
            (102, 22, 4_096, Some(5002)),
        ]);
        bp.on_event(
            &client::Event::DownloadFinished { app_id: 4242, notice: None, result: Ok(String::new()) },
            &client,
            7,
            &mut actions,
        );
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 2);
        assert!(bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5002) && d.size == 4_096));

        // Local scan revision bump also invalidates immediately even with unchanged metadata.
        write_manifest(&[(100, 11, 8_192, None), (101, 21, 2_048, Some(5001))]);
        bp.manage.observe_local_scan_rev(2);
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 3);
        assert!(bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5001) && d.size == 2_048));
        assert!(!bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5002)));

        // Beta's byte fingerprint must also refresh DLC rows without an event.
        write_manifest(&[(100, 11, 8_192, None), (101, 21, 3_072, Some(5001))]);
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 4);
        assert!(bp.manage.installed_depots.iter().any(|d| d.dlc_app == Some(5001) && d.size == 3_072));
        // Same bytes, explicit completion for this app: invalidate and re-probe.
        bp.on_event(
            &client::Event::DownloadFinished { app_id: 4242, notice: None, result: Ok(String::new()) },
            &client, 7, &mut actions,
        );
        bp.manage.refresh_if_needed(4242, Some(&game), &libraries, false);
        assert_eq!(bp.manage.probe_count(), 5);
    }
}
